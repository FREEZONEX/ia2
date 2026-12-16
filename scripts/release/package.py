#!/usr/bin/env python3
"""Pack a clean checkout and three sets of tested release binaries. Python 3.11+."""
import argparse
import gzip
import hashlib
import io
import json
from pathlib import Path
import subprocess
import tarfile
import tomllib

ROOT = Path(__file__).resolve().parents[2]
TARGETS = ("darwin-arm64", "linux-arm64", "linux-x86_64")
PROGRAMS = ("server", "cs", "ia2-runtime", "lsp-launcher")


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT).decode().strip()


def digest(data):
    return hashlib.sha256(data).hexdigest()


def sums(files):
    return "".join(f"{sha}  {name}\n" for name, sha in sorted(files.items())).encode()


def check_binary(data, path, target):
    # Refuse a mix-up of target directories before generating checksums.
    if target == "darwin-arm64":
        valid = data[:8] == bytes.fromhex("cffaedfe0c000001")
    else:
        machine = 183 if target == "linux-arm64" else 62
        valid = data[:6] == b"\x7fELF\x02\x01" and int.from_bytes(data[18:20], "little") == machine
    if not valid:
        raise SystemExit(f"{path} is not a {target} executable")


def payload(web):
    files = {}
    names = git("ls-files", "-z", "--", "LICENSE", "library", "examples/native_*/*",
                "examples/sim_smoke", ".claude/skills/industrial-automation-skill",
                "scripts/install-skill.sh")
    for name in names.rstrip("\0").split("\0"):
        src = ROOT / name
        # The library contains unbound templates under library/devices/.
        # Only an example's own devices/ directory can bind a live project.
        has_devices = name.startswith("examples/") and "/devices/" in name
        if src.is_symlink() or has_devices or "\n" in name:
            raise SystemExit(f"Unexpected file in offline bundle: {name}")
        files[name] = src.read_bytes()
    for name in ("README.md", "start-local.sh"):
        files[name] = (ROOT / "scripts/release" / name).read_bytes()
    for path in web.rglob("*"):
        if path.is_symlink():
            raise SystemExit(f"Unexpected link in Web IDE: {path}")
        if path.is_file() and not path.name.startswith("."):
            files[f"web/{path.relative_to(web).as_posix()}"] = path.read_bytes()
    for name in ("web/index.html", "web/hmi.html", "examples/native_writes/project.toml",
                 "LICENSE", "scripts/install-skill.sh", "examples/native_faults/project.toml"):
        if not files.get(name):
            raise SystemExit(f"Missing {name}")
    return files


def pack(path, folder, files, timestamp):
    files["SHA256SUMS"] = sums({name: digest(data) for name, data in files.items()})
    with path.open("xb") as raw, gzip.GzipFile(
        filename="", fileobj=raw, mode="wb", mtime=0, compresslevel=9
    ) as stream, tarfile.open(fileobj=stream, mode="w|") as tar:
        for name, data in sorted(files.items()):
            item = tarfile.TarInfo(f"{folder}/{name}")
            item.size = len(data)
            item.mode = 0o755 if name.startswith("bin/") or name.endswith((".sh", ".command")) else 0o644
            item.mtime = timestamp
            tar.addfile(item, io.BytesIO(data))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("build", type=Path, help="contains <platform>/bin for each platform")
    parser.add_argument("out", type=Path, help="a new directory for the release assets")
    parser.add_argument("--web", type=Path, default=ROOT / "apps/web/dist")
    args = parser.parse_args()
    if git("status", "--porcelain", "--untracked-files=normal"):
        raise SystemExit("Package from a clean checkout.")
    version = tomllib.loads((ROOT / "Cargo.toml").read_text())["workspace"]["package"]["version"]
    commit = git("rev-parse", "HEAD")
    timestamp = int(git("show", "-s", "--format=%ct", "HEAD"))
    common = payload(args.web)
    archives = {}
    args.out.mkdir(parents=True)
    for target in TARGETS:
        files = common.copy()
        if target == "darwin-arm64":
            files["open-local.command"] = (ROOT / "scripts/release/open-local.command").read_bytes()
        for name in PROGRAMS:
            path = args.build / target / "bin" / name
            data = path.read_bytes()
            check_binary(data, path, target)
            files[f"bin/{name}"] = data
        if commit.encode() not in files["bin/ia2-runtime"]:
            raise SystemExit(f"{target} runtime does not contain the expected IA2_BUILD_COMMIT")
        identity = dict(name="IA2", version=version, target=target, commit=commit,
                        cargo_lock_sha256=digest((ROOT / "Cargo.lock").read_bytes()))
        files["BUILD.json"] = (json.dumps(identity, indent=2) + "\n").encode()
        folder = f"ia2-v{version}-{target}-web"
        path = args.out / f"{folder}.tar.gz"
        pack(path, folder, files, timestamp)
        archives[path.name] = digest(path.read_bytes())
        print(path.name, archives[path.name], flush=True)
    (args.out / "SHA256SUMS").write_bytes(sums(archives))


if __name__ == "__main__":
    main()

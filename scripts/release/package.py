#!/usr/bin/env python3
"""Pack a clean checkout and tested release binaries. Python 3.11+."""
import argparse
import gzip
import hashlib
import io
import json
from pathlib import Path
import subprocess
import tarfile
import time
import tomllib
import zipfile

ROOT = Path(__file__).resolve().parents[2]
UNIX_TARGETS = ("darwin-arm64", "linux-arm64", "linux-x86_64")
WINDOWS = "windows-x86_64"
PROGRAMS = ("server", "cs", "ia2-runtime", "lsp-launcher")


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT).decode().strip()


def digest(data):
    return hashlib.sha256(data).hexdigest()


def sums(files):
    return "".join(f"{sha}  {name}\n" for name, sha in sorted(files.items())).encode()


def check_binary(data, path, target):
    # Refuse a mix-up of target directories before generating checksums.
    if target == WINDOWS:
        pe = int.from_bytes(data[60:64], "little")
        valid = (data.startswith(b"MZ") and pe >= 64
                 and data[pe:pe + 6] == b"PE\0\0\x64\x86"
                 and data[pe + 24:pe + 26] == b"\x0b\x02")
    elif target == "darwin-arm64":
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
    files["start-local.sh"] = (ROOT / "scripts/release/start-local.sh").read_bytes()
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
    if path.suffix == ".zip":
        with zipfile.ZipFile(path, "x") as archive:
            for name, data in sorted(files.items()):
                item = zipfile.ZipInfo(f"{folder}/{name}", time.gmtime(timestamp)[:6])
                item.create_system = 0
                item.external_attr = 0x20
                archive.writestr(item, data, compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)
        return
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
    parser.add_argument("--target", choices=(*UNIX_TARGETS, WINDOWS), action="append",
                        help="package only this platform (repeatable, default: all Unix targets)")
    parser.add_argument("--revision", type=int, default=1,
                        help="separate corrected archives under the same release (e.g. 2 adds -r2)")
    args = parser.parse_args()
    if args.revision < 1:
        parser.error("--revision must be positive")
    revision = f"-r{args.revision}" if args.revision > 1 else ""
    if git("status", "--porcelain", "--untracked-files=normal"):
        raise SystemExit("Package from a clean checkout.")
    version = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
    commit = git("rev-parse", "HEAD")
    timestamp = int(git("show", "-s", "--format=%ct", "HEAD"))
    common = payload(args.web)
    archives = {}
    args.out.mkdir(parents=True)
    for target in dict.fromkeys(args.target or UNIX_TARGETS):
        files = common.copy()
        if target == "darwin-arm64":
            files["open-local.command"] = (ROOT / "scripts/release/open-local.command").read_bytes()
        suffix = ".exe" if target == WINDOWS else ""
        template = "windows.md" if target == WINDOWS else "README.md"
        guide = (ROOT / "scripts/release" / template).read_text(encoding="utf-8")
        guide = guide.replace("{commit}", commit).replace("{revision}", revision.replace("-", " "))
        if target == WINDOWS:
            for name in ("start-local.sh", "scripts/install-skill.sh"):
                del files[name]
            files["README.txt"] = guide.replace("\n", "\r\n").encode("utf-8-sig")
        else:
            files["README.md"] = guide.encode("utf-8")
        for name in PROGRAMS:
            path = args.build / target / "bin" / (name + suffix)
            data = path.read_bytes()
            check_binary(data, path, target)
            key = "IA2.exe" if target == WINDOWS and name == "server" else f"bin/{name}{suffix}"
            files[key] = data
        if commit.encode() not in files["bin/ia2-runtime" + suffix]:
            raise SystemExit(f"{target} runtime does not contain the expected IA2_BUILD_COMMIT")
        identity = dict(name="IA2", version=version, target=target, commit=commit,
                        cargo_lock_sha256=digest((ROOT / "Cargo.lock").read_bytes()))
        if revision:
            identity["archive_revision"] = args.revision
        files["BUILD.json"] = (json.dumps(identity, indent=2) + "\n").encode()
        folder = f"ia2-v{version}-{target}-web{revision}"
        extension = "zip" if target == WINDOWS else "tar.gz"
        path = args.out / f"{folder}.{extension}"
        pack(path, folder, files, timestamp)
        archives[path.name] = digest(path.read_bytes())
        print(path.name, archives[path.name], flush=True)
    (args.out / "SHA256SUMS").write_bytes(sums(archives))


if __name__ == "__main__":
    main()

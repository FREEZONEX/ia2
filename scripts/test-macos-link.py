"""Check release linking and real dSYM contents with offline Cargo dependencies."""

import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parent.parent
WRAPPER = ROOT / ".cargo/ia2-rustc.sh"
RELEASE_CONFIG = ".cargo/macos-release.toml"


def cargo_env(directory):
    env = dict(os.environ, TMPDIR=str(directory))
    for key in ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_BUILD_TARGET",
                "CARGO_BUILD_BUILD_DIR", "CARGO_PROFILE_RELEASE_DEBUG", "CARGO_PROFILE_RELEASE_STRIP",
                "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER", "CARGO_BUILD_RUSTC_WRAPPER",
                "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER"):
        env.pop(key, None)
    return env


class StandardCargo(unittest.TestCase):
    def test_default_config_needs_no_wrapper(self):
        target = ROOT / "target"
        target.mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(dir=target, prefix="cargo-config-") as directory:
            checkout = Path(directory)
            config = checkout / ".cargo"
            config.mkdir()
            # Keep only the default Cargo config, as on a host that cannot start the shell wrapper.
            (config / "config.toml").write_bytes((ROOT / ".cargo/config.toml").read_bytes())
            (checkout / "Cargo.toml").write_text(
                '[package]\nname = "cargo-config-probe"\nversion = "0.0.0"\n[workspace]\n',
                encoding="utf-8",
            )
            (checkout / "src").mkdir()
            (checkout / "src/main.rs").write_text("fn main() {}\n", encoding="utf-8")
            env = dict(cargo_env(checkout), CARGO_TARGET_DIR=str(checkout / "target"))
            subprocess.run(["cargo", "check", "--offline"], cwd=checkout, env=env, check=True)


@unittest.skipUnless(os.name == "posix", "requires the release shell wrapper")
class LinkOptions(unittest.TestCase):
    def test_forwarding(self):
        # Use printf as the compiler to observe argv, including embedded spaces.
        normal = ["-C", "strip=debuginfo", "-L", "path with spaces"]
        for eligible, binary, extra, link_arg in [
            ("1", "cs", [], "-Wl,-S"),
            ("1", "server", ["-Cdebuginfo=0"], "-Wl,-S"),
            ("1", "ia2-runtime", ["-g", "-C", "debuginfo=none"], "-Wl,-S"),
            ("1", "lsp-launcher", ["--test"], None),
            ("", "server", [], None),
            ("1", "", [], None),
            ("1", "cs", ["-Cdebuginfo=none", "-g"], None),
            ("1", "cs", ["-Og"], None),
            ("1", "cs", ["-vCdebuginfo=2"], None),
            ("1", "cs", ["-C", "debuginfo=2"], None),
            ("1", "cs", ["-Cdebuginfo=line-tables-only"], None),
            ("1", "cs", ["--codegen=debuginfo=full"], None),
            ("1", "cs", ["-Cstrip=none"], None),
            ("1", "cs", ["--codegen", "strip=symbols"], "-Wl,-S"),
            ("1", "cs", ["-Clinker=/path with spaces/ld"], "-S"),
            ("1", "cs", ["-Clinker=/usr/bin/ld", "-C", "linker-flavor=ld"], "-S"),
            ("1", "cs", ["--codegen=linker-flavor=ld64.lld"], "-S"),
            ("1", "cs", ["-Clinker=/tools/clang-17"], "-Wl,-S"),
            ("1", "cs", ["-Clinker=/tools/custom", "-Clinker-flavor=gcc"], "-Wl,-S"),
            ("1", "cs", ["-Clinker=/tools/custom"], None),
            ("1", "cs", ["@options"], None),
            ("1", "cs", ["--"], None),
        ]:
            with self.subTest(eligible=eligible, binary=binary, extra=extra):
                args = normal + extra
                env = dict(os.environ, IA2_MACOS_RELEASE=eligible, CARGO_BIN_NAME=binary)
                output = subprocess.check_output(
                    [WRAPPER, "printf", "%s\\n", *args], env=env, text=True
                )
                suffix = ["-C", f"link-arg={link_arg}"] if link_arg else []
                self.assertEqual(output.splitlines(), args + suffix)


@unittest.skipUnless(sys.platform == "darwin", "requires Apple ld and dsymutil")
class MachO(unittest.TestCase):
    def test_launcher(self):
        target = ROOT / "target"
        target.mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(dir=target, prefix="macos-link-") as directory:
            root = Path(directory)
            env = cargo_env(root)

            def build(folder, *flags, **overrides):
                dest = root / folder
                command = ["cargo", "rustc" if flags else "build", "--frozen",
                           "--release", "--config", RELEASE_CONFIG, "-p", "lsp-launcher"]
                if flags:
                    command.extend(["--", *flags])
                subprocess.run(command, cwd=ROOT, check=True,
                               env=dict(env, CARGO_TARGET_DIR=str(dest), **overrides))
                return dest / "release/lsp-launcher"

            direct_ld = ["-C", "linker=/usr/bin/ld", "-C", "linker-flavor=ld"]
            for name, args, options in [
                ("default", [], {}),
                ("strip-symbols", [], {"CARGO_PROFILE_RELEASE_STRIP": "symbols"}),
                ("direct-ld", direct_ld, {}),
            ]:
                with self.subTest(name=name):
                    # Equal-length paths can mask a regression in LC_UUID.
                    first = build("a", *args, **options)
                    other = build("longer-output", *args, **options)
                    self.assertTrue(first.read_bytes() == other.read_bytes(), "release binaries differ")
                    for executable in (first, other):
                        subprocess.run(["codesign", "--verify", "--strict", executable], check=True)
                    print(f"{name}: matching release binaries and valid signatures", flush=True)

            flags = "-C debuginfo=2 -C strip=none -C split-debuginfo=unpacked"
            for name, args, options in [
                ("cargo-rustc", flags.split(), {}),
                ("rustflags", [], {"RUSTFLAGS": flags}),
                ("profile", [], {"CARGO_PROFILE_RELEASE_DEBUG": "2",
                                 "CARGO_PROFILE_RELEASE_STRIP": "none"}),
                ("encoded-packed", [], {"CARGO_ENCODED_RUSTFLAGS":
                                         "-g\x1f-Cstrip=none\x1f-Csplit-debuginfo=packed"}),
            ]:
                with self.subTest(name=name):
                    exe = build("a", *args, **options)
                    if name == "encoded-packed":
                        symbols = exe.with_suffix(".dSYM")
                    else:
                        symbols = root / (name + ".dSYM")
                        subprocess.run(["dsymutil", exe, "-o", symbols], check=True)
                    exe_uuid = subprocess.check_output(["dwarfdump", "--uuid", exe], text=True).split()[1]
                    dsym_uuid = subprocess.check_output(["dwarfdump", "--uuid", symbols], text=True).split()[1]
                    self.assertEqual(exe_uuid, dsym_uuid)
                    info = subprocess.check_output(["dwarfdump", "--name=main", symbols], text=True)
                    self.assertIn("crates/lsp-launcher/src/main.rs", info)
                    print(f"{name}: found launcher main.rs in dSYM", flush=True)


if __name__ == "__main__":
    unittest.main(verbosity=2)

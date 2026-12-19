"""Run against a fresh IA2 Windows bundle. All projects and peers are local copies."""
import argparse
from contextlib import closing
import hashlib
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import time
from urllib.parse import quote

from acceptance_documents import assets, screens, verify as verify_documents
from acceptance_modbus import PROBE, Station, channel, mapping, project, running, until
from acceptance_shutdown import verify, verify_device_stop, verify_stop_during_connect
from acceptance_watchdog import verify as verify_watchdog
from ia2_local import private_home, requests, serving
from native_receipts import ownership_screen

ROOT = Path(__file__).resolve().parent.parent


def verify_files(root):
    if (root / "state").exists():
        raise RuntimeError("Extract a fresh ZIP. Do not test against a user's workspace.")
    entries = (root / "SHA256SUMS").read_text(encoding="utf-8").splitlines()
    for line in entries:
        digest, name = line.split("  ", 1)
        path = (root / name).resolve(strict=True)
        assert path.is_relative_to(root)
        assert hashlib.sha256(path.read_bytes()).hexdigest() == digest, name
    build = json.loads((root / "BUILD.json").read_bytes())
    assert build["target"] == "windows-x86_64"
    for name in ("IA2.exe", "bin/ia2-runtime.exe", "bin/cs.exe", "bin/lsp-launcher.exe"):
        version = subprocess.check_output([root / name, "--version"], timeout=10, text=True)
        assert build["version"] in version, version
        if name == "bin/ia2-runtime.exe":
            assert build["commit"] in version
    print(f"{len(entries)} file hashes and four versions passed at {build['commit']}")


def portable(bundle):
    with private_home() as (home, env):
        root = shutil.copytree(bundle, home / "IA2 中文 日本語 (PLC) & 1")
        server = root / "IA2.exe"
        env.update(IA2_NO_BROWSER="1", DEMO_MODBUS_ADDR="127.0.0.1:0")
        # Double-clicking an executable alone in a ZIP must not start a
        # second host or create a workspace next to an incomplete bundle.
        lone = Path(shutil.copy2(server, home))
        failed = subprocess.run([lone], cwd=root, env=env, capture_output=True, timeout=10)
        assert failed.returncode and b"web/index.html" in failed.stderr, failed
        assert not (home / "state").exists()
        sample = root / "examples/native_writes"
        result = json.loads(subprocess.check_output([
            root / "bin/cs.exe", "sim", "run", sample / "scenarios/pulse.toml", "--virtual",
            "--project-dir", sample, "--watch", "left.Running,right.Tick", "--json",
        ], cwd=root, env=env, timeout=20))
        assert result["ok"] and result["completed_steps"] == 6
        assert result["releases"] == 81 and result["invocations"] == 86
        target = root / "state/projects/native_writes"
        with (serving([server], env, portable=True) as (addr, _),
              closing(HTTPConnection(addr, timeout=8)) as client):
            call = requests(client)
            assert not call("/api/health")["demo_modbus_addr"]
            assert call("/api/library")
            assert {p["name"] for p in call("/api/projects")} == {"native_writes", "native_faults"}
            again = subprocess.check_output([server], cwd=home, env=env, text=True, timeout=20)
            assert again.strip() == f"http://{addr}/"
            for invalid in ("aux.txt", "LPT1", "bad|name", "folder."):
                call("/api/projects", {"name": invalid}, expect=400)
            for path in (r"~\projects\native_writes", target.as_posix(), f'  "{target}"  '):
                assert call("/api/fs/browse?path=" + quote(path, safe=""))["is_project"]
                info = call("/api/projects/open", {"path": path})
                assert Path(info["path"]) == target
                call("/api/projects/close", {})
            call("/api/projects/open", {"path": str(target)})
            marker = target / "edit.txt"
            marker.write_bytes(b"keep")
        with (serving([server], env, portable=True) as (addr, _),
              closing(HTTPConnection(addr, timeout=8)) as client):
            call = requests(client)
            assert call("/api/project")["name"] == "native_writes"
            assert not call("/api/runtime/status")["running"]
            assert marker.read_bytes() == b"keep"
            external = shutil.copytree(root / "examples/native_faults", home / "PLC 外部")
            call("/api/projects/open", {"path": str(external)})
            call("/api/projects/open", {"path": str(target)})
        # Leave the old directory in place. The new installation must
        # reopen its own internal copy while retaining the external path.
        upgraded = shutil.copytree(bundle, home / "IA2 更新")
        shutil.copytree(root / "state", upgraded / "state")
        moved = upgraded / "state/projects/native_writes"
        with (serving([upgraded / "IA2.exe"], env, portable=True) as (addr, _),
              closing(HTTPConnection(addr, timeout=8)) as client):
            call = requests(client)
            opened = call("/api/projects/open-list")
            roots = {item["name"]: Path(item["path"]) for item in opened["projects"]}
            assert opened["active"] == "native_writes"
            assert roots["native_writes"].samefile(moved)
            assert roots["native_faults"].samefile(external)
            last = [Path(p["path"]) for p in call("/api/projects") if p["is_last_opened"]]
            assert len(last) == 1 and last[0].samefile(moved)
            assert not call("/api/runtime/status")["running"]
    print("Portable startup, second launch, restart, workspace copy and virtual simulation passed")


def read_cadence(host):
    """Count requests at an idle station. Output traffic can hide a coarse timer."""
    body = "PROGRAM Main\nVAR sensor, sample : UINT; END_VAR\nsample := sensor;\nEND_PROGRAM\n"
    with Station() as peer, running(host, peer.transport, channel("sensor", 65535),
                                    body, mapping("sensor"), poll=5) as (call, status):
        until(lambda: peer.generation >= 12, "read-only warmup")
        start = time.monotonic()
        first = peer.generation
        time.sleep(1.5)
        elapsed = time.monotonic() - start
        hz = (peer.generation - first) / elapsed
        device = call(status)["device_health"][0]
        assert device["healthy"] and not peer.words and peer.connections == 1
        gap = device["modbus"]["max_poll_gap_ms"]
        assert gap > 0, device
        # A 15.6 ms wait gives about 64 Hz. Allow substantial headroom
        # below 200 Hz on a busy developer machine.
        assert 100 <= hz <= 220, (host, hz, device)
        print(f"Modbus {host.name} read-only at 5 ms: {hz:.1f} requests/s, longest poll gap {gap:.2f} ms")


def serial_configuration(ide):
    # A Linux-targeted project can be edited, but the Windows probe must
    # reject unsupported direction control before trying to open any port.
    with private_home() as (home, env):
        transport = 'kind="rtu"\nserial_device="IA2_NO_PORT"\nbaud_rate=9600\n[transport.rs485]\nrts_on_send=true'
        path = project(home, transport, channel("feed", 8), "PROGRAM Main END_PROGRAM\n")
        with (serving([ide], env) as (addr, _), closing(HTTPConnection(addr, timeout=8)) as client):
            call = requests(client)
            call("/api/projects/open", {"path": str(path)})
            result = call(PROBE, {})
            assert not result["ok"] and not result["channels"]
            assert "transport.rs485 requires Linux" in result["error"], result
    print("Linux direction control refused on Windows before opening a port")


def debug_examples(bundle, browser, evidence):
    """Open only device-free copies of the examples shipped in this ZIP."""
    for check, name in (("monitor", "native_writes"), ("faults", "native_faults"),
                        ("instances", "native_instances"), ("source", "native_writes")):
        with private_home() as (home, env):
            project = shutil.copytree(bundle / "examples" / name, home / name)
            assert not (project / "devices").exists()
            env.update(IA2_WINDOWS_BROWSER=browser, IA2_ACCEPTANCE_WEB="1",
                       PATH=os.pathsep.join((str(bundle / "bin"), env["PATH"])))
            if evidence:
                env["IA2_BROWSER_EVIDENCE_DIR"] = evidence
            if check == "source":
                station = project / "pous/station.st"
                source = station.read_text(encoding="utf-8-sig")
                station.write_bytes(("(* 液位 🧪 *)\r\n" + source.replace("\n", "\r\n")).encode("utf-8-sig"))
            if check == "instances":
                (project / "hmi").mkdir(exist_ok=True)
                (project / "hmi/ownership.hmi.json").write_text(
                    json.dumps(ownership_screen()), encoding="utf-8")
                command = [bundle / "bin/ia2-runtime.exe", "--project-dir", project,
                           "--state-dir", home / "state"]
            else:
                command = [bundle / "IA2.exe"]
            command.extend(["--static-dir", bundle / "web"])
            with (serving(command, env) as (addr, _),
                  closing(HTTPConnection(addr, timeout=10)) as client):
                call = requests(client)
                tests = ["node", f"apps/web/scripts/check-native-{check}.mjs"]
                if check == "instances":
                    call("/write", {"name": "MÜHLE_ΟΣ.value", "value": 7})
                    tests.append(addr)
                else:
                    env["SRV"] = "http://" + addr
                    call("/api/projects/open", {"path": str(project)})
                    if check == "monitor":
                        call("/api/run", {"kind": "project"})
                subprocess.run(tests, cwd=ROOT, env=env, timeout=120, check=True)


def main():
    if sys.platform != "win32" or not __debug__:
        raise RuntimeError("Use native Windows Python 3.11+ without -O")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--browser", choices=("msedge", "chrome"), action="append")
    args = parser.parse_args()
    root = args.directory.resolve(strict=True)
    verify_files(root)
    portable(root)
    ide, edge, web = root / "IA2.exe", root / "bin/ia2-runtime.exe", root / "web"
    serial_configuration(ide)
    verify_stop_during_connect(ide, edge)
    verify_documents(ide)
    screens(ide, edge)
    assets(ide, edge)
    for host in (ide, edge):
        read_cadence(host)
        verify_watchdog(host, edge=host == edge)
        for reply in ("ack", "reject", "silent"):
            verify_device_stop(host, edge=host == edge, reply=reply)
        for conflict in (False, True):
            verify(host, signal.CTRL_BREAK_EVENT, edge=host == edge, conflict=conflict)
    for browser in args.browser or ["msedge"]:
        env = dict(os.environ, IA2_WINDOWS_BROWSER=browser)
        if "IA2_BROWSER_EVIDENCE_DIR" in env:
            env["IA2_BROWSER_EVIDENCE_DIR"] = str(Path(env["IA2_BROWSER_EVIDENCE_DIR"]) / browser)
        debug_examples(root, browser, env.get("IA2_BROWSER_EVIDENCE_DIR"))
        subprocess.run([sys.executable, "-B", "-X", "utf8", "scripts/acceptance_modbus.py",
                        ide, edge, web], cwd=ROOT, env=env, timeout=240, check=True)
        for name, hosts in (("workbench", [ide]), ("operator-panel", [edge]), ("hmi-hosts", [ide, edge])):
            subprocess.run(["node", f"apps/web/scripts/check-{name}.mjs", web, *hosts],
                           cwd=ROOT, env=env, timeout=180, check=True)


if __name__ == "__main__":
    main()

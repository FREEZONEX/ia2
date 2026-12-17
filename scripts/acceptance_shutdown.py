"""Process-level checks for project selection, the first sample and final checkpoint."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager, ExitStack
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import shutil
import signal
import socket
import subprocess
import sys
import time

from acceptance_streams import Events
from ia2_local import announced_address, isolated, private_home, requests, serving


def first_alarm(request, prefix):
    deadline = time.monotonic() + 5
    while True:
        journal = request(prefix + "/alarms-journal")
        events = [entry["event"] for entry in journal if entry["id"] == "high0"]
        if events == ["returned", "raised"]:
            return
        if time.monotonic() >= deadline:
            raise RuntimeError(f"lost the first sample, journal shows {events}")
        time.sleep(0.025)


def verify_startup(server, edge):
    """Only the first scan raises an alarm. No later poll can recreate it."""
    with private_home() as (home, env):
        project = home / "first"
        (project / "pous").mkdir(parents=True)
        (project / "project.toml").write_text('name = "first"\nversion = "0.1"\n')
        tasks = """[[tasks]]
name = "cycle"
interval_ms = 10
priority = 1
[[programs]]
instance = "initial"
program = "Main"
task = "cycle"
"""
        (project / "tasks.toml").write_text(tasks)
        (project / "pous/main.st").write_text("""PROGRAM Main
VAR total : DINT := 2; END_VAR
total := total - 1;
END_PROGRAM
""")
        # A non-trivial alarm table widens the old race between creating
        # the scan thread and subscribing the monitor to its broadcasts.
        (project / "alarms.toml").write_text("".join(
            f'[[alarms]]\nid="high{i}"\nvariable="total"\ncondition="gt"\n'
            f'limit={0 if i == 0 else 50}\nmessage="high"\n' for i in range(4096)))
        duplicate = home / "copy"
        shutil.copytree(project, duplicate)
        (duplicate / "tasks.toml").write_text(tasks.replace("initial", "other"))
        alias = home / "link"
        alias.symlink_to(project, target_is_directory=True)

        @contextmanager
        def boot(*command):
            with serving(command, env) as (addr, _), closing(HTTPConnection(addr, timeout=5)) as client:
                yield requests(client)

        with boot(server) as request:
            request("/api/projects/open", {"path": str(alias)})
            alias.unlink()
            alias.symlink_to(duplicate, target_is_directory=True)
            if request("/api/runtime/status")["program_instances"] != ["initial"]:
                raise RuntimeError("changing a launcher link silently changed the active project")
            run = request("/api/run", {})["run_id"]
            request("/api/projects/open", {"path": str(duplicate)}, expect=409)
            status = request("/api/runtime/status")
            if status["run_id"] != run or not status["running"]:
                raise RuntimeError("conflicting open disturbed the running program")
            first_alarm(request, "/api/runtime")

        with boot(server) as request:
            projects = request("/api/projects/open-list")["projects"]
            if len(projects) != 1 or Path(projects[0]["path"]) != project.resolve():
                raise RuntimeError(f"wrong restored project {projects}")
            request("/api/projects/open", {"path": str(project)})
            request("/api/projects/close", {})

        with boot(server) as request:
            if request("/api/projects/open-list")["projects"]:
                raise RuntimeError("restart resurrected a closed project")

        with boot(edge, "--project-dir", project, "--state-dir", home / "edge") as request:
            first_alarm(request, "")
        print("IDE and edge caught the first scan. Project identity and three IDE starts passed.")


def verify(server, stop=signal.SIGTERM, *, edge=False, conflict=False):
    with private_home() as (home, env), socket.socket() as taken:
        taken.bind(("127.0.0.1", 0))
        taken.listen()
        env["DEMO_MODBUS_ADDR"] = "127.0.0.1:" + str(taken.getsockname()[1])
        project = home / "native_retain"
        shutil.copytree(Path(__file__).resolve().parents[1] / "examples/native_retain", project)
        manifest = project / "project.toml"
        manifest.write_text(manifest.read_text().replace("sample_interval_ms = 100", "sample_interval_ms = 60000"))
        state_dir = home / "state" if edge else project / "retain-state"
        checkpoint = state_dir / "retain.json"
        command = [server]
        if edge:
            command.extend(["--project-dir", project, "--state-dir", state_dir])
        expected = (74 if edge else 1) if conflict else 0
        with (serving(command, env, expected_exit=expected) as (addr, proc),
              closing(HTTPConnection(addr, timeout=5)) as client):
            request = requests(client)
            if not edge:
                if request("/health")["demo_modbus_addr"]:
                    raise RuntimeError("a foreign listener was advertised as the demo")
                request("/api/projects/open", {"path": str(project)})
                request("/api/run", {"kind": "project"})

            with ExitStack() as streams:
                def subscribe(path, compressed=False):
                    monitor = streams.enter_context(closing(HTTPConnection(addr, timeout=5)))
                    coding = "gzip, identity;q=0" if compressed else "identity"
                    monitor.request("GET", path, headers={"Accept-Encoding": coding})
                    stream = streams.enter_context(closing(monitor.getresponse()))
                    if stream.status != 200:
                        raise RuntimeError(f"{path} failed with {stream.status}")
                    return stream

                endpoint = "/events" if edge else "/api/events"
                plain = Events(subscribe(endpoint), False)
                compressed = Events(subscribe(endpoint, compressed=True), True)
                if not all(reader.readline().startswith(b"data:") for reader in (plain, compressed)):
                    raise RuntimeError("monitor SSE did not connect")
                if edge:
                    subscribe("/logs/stream")
                    request("/pause", {})
                    request("/write", {"name": "overridden", "value": 1})
                    request("/write", {"name": "momentary", "value": 1, "pulse_ms": 60000})
                    request("/force", {"name": "main.momentary", "value": 0})
                else:
                    request("/api/runtime/pause", {})
                    request("/api/runtime/variables/overridden", {"value": 1})
                    request("/api/runtime/variables/momentary", {"value": 1, "pulse_ms": 60000})
                    request("/api/runtime/forces/main.momentary", {"value": 0})
                if checkpoint.exists():
                    state = json.loads(checkpoint.read_bytes())
                    if int(state["vars"]["main.overridden"]["bits"]) == 1:
                        raise RuntimeError("periodic checkpoint would hide a lost final save")
                if conflict:
                    # A second owner created a new file since admission.
                    # Even a privileged process must leave those bytes alone.
                    with checkpoint.open("xb") as competing:
                        competing.write(b"external checkpoint")
                start = time.monotonic()
                reason = stop.name if stop else "POST /stop"
                if stop:
                    proc.send_signal(stop)
                elif not request("/stop", {})["ok"]:
                    raise RuntimeError("missing stop receipt")
                try:
                    code = proc.wait(timeout=4)
                except subprocess.TimeoutExpired:
                    raise RuntimeError(f"server still running four seconds after {reason} with SSE open") from None
                elapsed = time.monotonic() - start
                # Read through EOF to validate the final gzip trailer on both hosts.
                while compressed.readline():
                    pass
            if code != expected:
                raise RuntimeError(f"{server.name} exited with code {code}, expected {expected}")
            if conflict:
                if checkpoint.read_bytes() != b"external checkpoint":
                    raise RuntimeError("replaced an external checkpoint on shutdown")
                print(f"{server.name} {reason} reported final RETAIN conflict with exit {code}.")
                return
            state = json.loads(checkpoint.read_bytes())
            if int(state["vars"]["main.overridden"]["bits"]) != 1:
                raise RuntimeError("latest acknowledged write missing from final RETAIN")
            if int(state["vars"]["main.momentary"]["bits"]) != 0:
                raise RuntimeError("a force registered before the next scan revived an old pulse")
            if edge and "snapshot tap ended" in proc.stdout.read():
                raise RuntimeError("an orderly shutdown reported a monitor fault")
            print(f"{server.name} {reason} with connected SSE and final RETAIN passed in {elapsed:.3f}s.")


def modbus_device(project, name, port, *, timeout=30000, poll=50):
    devices = project / "devices"
    devices.mkdir(exist_ok=True)
    (devices / f"{name}.toml").write_text(f"""
name = "{name}"
protocol = "modbus"
slave_id = 1
poll_interval_ms = {poll}
timeout_ms = {timeout}
[transport]
kind = "tcp"
host = "127.0.0.1"
port = {port}
[[channels]]
name = "sample"
kind = "coil"
address = 0
access = "write"
""")


def verify_device_stop(binary, *, edge, reply):
    """One loopback slave. Observe the zero, its reply and actual socket closure."""
    with private_home() as (home, env), socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen()
        listener.settimeout(5)
        env["TOKIO_WORKER_THREADS"] = "2"
        project = shutil.copytree(Path(__file__).resolve().parents[1] / "examples/sim_smoke", home / "peer")
        # An in-flight poll must be allowed to finish when the peer responds.
        modbus_device(project, "a", listener.getsockname()[1], poll=5)
        command = [binary]
        if edge:
            command.extend(["--project-dir", project, "--state-dir", home / "state"])
        rejected = reply != "ack"
        expected = 74 if edge and rejected else 0
        with (serving(command, env, expected_exit=expected) as (addr, proc),
              closing(HTTPConnection(addr, timeout=7)) as client):
            request = requests(client)
            if not edge:
                request("/api/projects/open", {"path": str(project)})
                run = request("/api/run", {})["run_id"]
            with closing(listener.accept()[0]) as peer, peer.makefile("rb") as stream:
                peer.settimeout(7)
                reads = writes = 0
                while packet := stream.read(12):
                    if packet[7:] == b"\x01\x00\x00\x00\x01":
                        reads += 1
                        # Seed and poll replies always indicate a high coil.
                        peer.sendall(packet[:4] + b"\x00\x04" + packet[6:7] + b"\x01\x01\x01")
                        if reads == 3:
                            stop_at = time.monotonic()
                            request("/stop" if edge else "/api/stop", {})
                        elif reads > 100:
                            raise RuntimeError("polling continued after Stop")
                    elif packet[7:] == b"\x05\x00\x00\x00\x00" and reads >= 3:
                        writes += 1
                        if reply == "ack":
                            peer.sendall(packet)
                        elif reply == "reject":
                            peer.sendall(packet[:4] + b"\x00\x03" + packet[6:7] + b"\x85\x02")
                        elif reply == "silent" and not edge:
                            status = request("/api/runtime/status")
                            if status["running"] or not status["teardown"]["pending"]:
                                raise RuntimeError("lost the pending teardown")
                    else:
                        raise RuntimeError(("unexpected Modbus message", packet.hex()))
            if writes != 1:
                raise RuntimeError(("wrong number of safe-value requests", writes))
            # A second poller timeout after the final safe attempt used up
            # Windows' entire default console-close grace period.
            elapsed = time.monotonic() - stop_at
            if sys.platform == "win32" and reply == "silent" and elapsed >= 5:
                raise RuntimeError(f"Modbus socket still open at console deadline ({elapsed:.3f}s)")
            if edge:
                if proc.wait(timeout=3) != expected:
                    raise RuntimeError(("wrong shutdown result", reply, proc.returncode))
            else:
                deadline = time.monotonic() + 2
                while True:
                    status = request("/api/runtime/status")
                    receipt = status["teardown"]
                    if not receipt["pending"]:
                        break
                    if time.monotonic() > deadline:
                        raise RuntimeError("missing completed teardown")
                    time.sleep(0.02)
                report = receipt["failsafe_status"]
                if (status["running"] or status["run_id"] != run or report["pending"]
                        or receipt["project"] != "sim_smoke"):
                    raise RuntimeError(("wrong stopped owner", status))
                if rejected:
                    if (receipt["error"] != status["last_error"] or not receipt["error"]
                            or "unconfirmed for a (" not in receipt["error"]
                            or report["acknowledged"] or [e["device"] for e in report["unconfirmed"]] != ["a"]):
                        raise RuntimeError(("unreported device failure", status))
                elif status["last_error"] or report["unconfirmed"] or report["acknowledged"] != ["a"]:
                    raise RuntimeError(("lost acknowledgement", status))
                (project / "devices/a.toml").unlink()
                successor = request("/api/run", {})["run_id"]
                fresh = request("/api/runtime/status")
                if fresh["run_id"] != successor or fresh.get("teardown") or fresh["last_error"]:
                    raise RuntimeError(("stale receipt after replacement", fresh))
                request("/api/stop", {})
        print(f"{binary.name} Modbus stop {reply} matched the observed reply and released the connection in {elapsed:.3f}s.")


def verify_blocked_console(server, binary, *, edge):
    """Hold the console pipe full from before the watchdog until process exit."""
    with (isolated(server, demo=True) as (address, setup), private_home() as (home, env),
          closing(HTTPConnection(address, timeout=4)) as demo):
        demo.request("PUT", "/api/_demo/slave/coil/0", b'{"value":1}', {"Content-Type": "application/json"})
        with demo.getresponse() as response:
            if response.status != 200 or not json.loads(response.read())["ok"]:
                raise RuntimeError("coil initialization failed")
        project = shutil.copytree(Path(__file__).resolve().parents[1] / "examples/sim_smoke", home / "peer")
        modbus_device(project, "a", setup["IA2_DEMO_PORT"], timeout=1000)
        command = [binary, "--bind", "127.0.0.1:0"]
        if edge:
            command.extend(["--project-dir", project, "--state-dir", home / "state"])
        read, write = os.pipe()
        env.update(TOKIO_WORKER_THREADS="2", RUST_LOG="error,ia2_engine::runtime::scan::commands=warn")
        console = {"stdout": write} if edge else {"stdout": subprocess.PIPE, "stderr": write}
        with (os.fdopen(read) as reader, os.fdopen(write, "wb", buffering=0),
              subprocess.Popen(command, cwd=home, env=env, text=True, **console) as proc):
            try:
                addr = announced_address(reader if edge else proc.stdout)
                prefix = "" if edge else "/api/runtime"

                def fill_queue():
                    with closing(HTTPConnection(addr, timeout=4)) as writer:
                        for _ in range(24):
                            requests(writer)(prefix + "/inject-scan-stall", {"stall_ms": 0, "scans": 0})

                with closing(HTTPConnection(addr, timeout=4)) as client:
                    request = requests(client)
                    if not edge:
                        request("/api/projects/open", {"path": str(project)})
                        request("/api/run", {})
                    deadline = time.monotonic() + 5
                    while (request(prefix + "/status")["scan_count"] or 0) < 3:
                        if time.monotonic() > deadline:
                            raise RuntimeError("startup stalled")
                        time.sleep(0.02)
                    if not requests(demo)("/api/_demo/slave")["coils"][0]:
                        raise RuntimeError("coil must start high")
                    os.set_blocking(write, False)
                    try:
                        for length in (4096, 1):
                            try:
                                while True:
                                    os.write(write, b"z" * length)
                            except BlockingIOError:
                                pass
                    finally:
                        os.set_blocking(write, True)
                    # Force more events than the writer's queue can accept.
                    with ThreadPoolExecutor(max_workers=12) as pool:
                        jobs = [pool.submit(fill_queue) for _ in range(12)]
                        for job in jobs:
                            job.result()
                    if not request("/health")["console_dropped"]:
                        raise RuntimeError("expected a visible console overflow")
                    request(prefix + "/inject-scan-stall", {"stall_ms": 105, "scans": 6})
                    deadline = time.monotonic() + 3
                    while True:
                        status = request(prefix + "/status")
                        receipt = status.get("failsafe_status") or {}
                        if status["watchdog_tripped"] and receipt.get("acknowledged") == ["a"]:
                            break
                        if time.monotonic() > deadline:
                            raise RuntimeError(("blocked watchdog", receipt))
                        time.sleep(0.03)
                    timing = status["timer"]["watchdog"]
                    if len(timing["misses"]) != 5 or timing["period_ms"] != 50:
                        raise RuntimeError(("missing deadline samples", timing))
                    if edge and request("/health")["timer"]["watchdog"] != timing:
                        raise RuntimeError("health and status disagree on the first watchdog trip")
                    if requests(demo)("/api/_demo/slave")["coils"][0]:
                        raise RuntimeError("coil remained high with blocked console")
                    if edge and not any("scan watchdog" in s for s in request("/logs")["lines"]):
                        raise RuntimeError("console overflow also lost the edge's local log")
                    proc.terminate()
                    if proc.wait(3):
                        raise RuntimeError("blocked console broke shutdown")
            finally:
                if proc.poll() is None:
                    proc.kill()
        print(f"{binary.name} logged overflow and reset the loopback coil with the console blocked.")


def verify_stop_during_connect(server, edge):
    """A replies, B stalls on the seed read, C must never see a connection."""
    with (isolated(server, demo=True) as (address, env),
          closing(HTTPConnection(address, timeout=5)) as demo,
          socket.socket() as stalled, socket.socket() as later):
        for sock in (stalled, later):
            sock.bind(("127.0.0.1", 0))
            sock.listen()
            sock.settimeout(4)
        home = Path(env["HOME"])
        project = home / "starting"
        shutil.copytree(Path(__file__).resolve().parents[1] / "examples/sim_smoke", project)
        devices = project / "devices"
        devices.mkdir(exist_ok=True)
        if list(devices.iterdir()):
            raise RuntimeError("expected a device-free example")
        for name, port in zip("abc", (int(env["IA2_DEMO_PORT"]), stalled.getsockname()[1], later.getsockname()[1])):
            modbus_device(project, name, port)
        for signal_stop in (False, True):
            demo.request("PUT", "/api/_demo/slave/coil/0", b'{"value":1}', {"Content-Type": "application/json"})
            with demo.getresponse() as response:
                if response.status != 200 or not json.loads(response.read())["ok"]:
                    raise RuntimeError("demo initialization failed")
            command = [edge, "--project-dir", project, "--state-dir", home / "state"]
            with serving(command, env) as (addr, process), closing(stalled.accept()[0]) as peer:
                peer.settimeout(3)
                if not peer.recv(64) or not requests(demo)("/api/_demo/slave")["coils"][0]:
                    raise RuntimeError("expected a stalled seed read with the first device live")
                if signal_stop:
                    # terminate() on Windows kills the process immediately.
                    process.send_signal(signal.CTRL_BREAK_EVENT if os.name == "nt" else signal.SIGTERM)
                else:
                    with closing(HTTPConnection(addr, timeout=3)) as client:
                        if not requests(client)("/stop", {})["ok"]:
                            raise RuntimeError("missing stop receipt")
                if process.wait(timeout=3):
                    raise RuntimeError("stop during acquisition failed")
                if requests(demo)("/api/_demo/slave")["coils"][0]:
                    raise RuntimeError("the connected device did not receive its final zero")
                later.setblocking(False)
                try:
                    connection, _ = later.accept()
                except BlockingIOError:
                    continue
                connection.close()
                raise RuntimeError("started another connection after Stop")
        print("Stop during a pending seed read skipped remaining devices and reset the first loopback coil.")


if __name__ == "__main__":
    server = Path(sys.argv[1]).resolve(strict=True)
    edge = Path(sys.argv[2]).resolve(strict=True)
    verify_startup(server, edge)
    verify_stop_during_connect(server, edge)
    verify_blocked_console(server, edge, edge=True)
    verify_blocked_console(server, server, edge=False)
    for response in ("ack", "reject", "silent"):
        verify_device_stop(server, edge=False, reply=response)
        verify_device_stop(edge, edge=True, reply=response)
    verify(server, conflict=True)
    verify(edge, stop=None, edge=True, conflict=True)
    verify(server)
    for action in (None, signal.SIGINT):
        verify(edge, action, edge=True)

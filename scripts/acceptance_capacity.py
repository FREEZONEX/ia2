"""Linux only. Run as PID 1 in a disposable, disconnected 20-task container."""
import json
import os
import shutil
import socket
import sys
import threading
import time
from contextlib import closing, contextmanager
from http.client import HTTPConnection
from pathlib import Path

from acceptance_shutdown import modbus_device
from ia2_local import isolated, private_home, requests, serving

CGROUP = Path("/sys/fs/cgroup")
PROJECT = Path(__file__).resolve().parents[1] / "examples/native_retain"


@contextmanager
def reserve_all_but(spare):
    if not (sys.platform == "linux" and os.getpid() == 1 and Path("/.dockerenv").is_file()
            and (CGROUP / "pids.max").read_text().strip() == "20"
            and all(path.parent.name == "lo" or not int(path.read_text(), 16) & 1
                    for path in Path("/sys/class/net").glob("*/flags"))):
        raise RuntimeError("requires an isolated Docker container (--network none --pids-limit 20)")
    threads = []
    release = threading.Event()
    try:
        target = 20 - spare
        for _ in range(20):
            if int((CGROUP / "pids.current").read_text()) == target:
                break
            thread = threading.Thread(target=release.wait)
            thread.start()
            threads.append(thread)
        else:
            raise RuntimeError("unexpected task count in test container")
        yield
    finally:
        release.set()
        for thread in threads:
            thread.join()


def check_queue(addr, request, project):
    with reserve_all_but(0):
        with closing(HTTPConnection(addr, timeout=0.25)) as abandoned:
            try:
                requests(abandoned)("/api/projects/open", project)
            except TimeoutError:
                pass
            else:
                raise RuntimeError("expected a stalled project open with no worker")
        # This second request stays connected and must receive an explicit refusal.
        request("/api/projects/open", project, expect=503)

    # Start a blocking worker. It must not pick up either cancelled mutation.
    with closing(HTTPConnection(addr, timeout=4)) as client:
        client.request("POST", "/api/check", "PROGRAM t END_PROGRAM", {"Content-Type": "text/plain"})
        response = client.getresponse()
        if response.status != 200 or json.loads(response.read()) != []:
            raise RuntimeError("compiler did not recover")
    if request("/api/projects/open-list")["projects"]:
        raise RuntimeError("a later check resurrected a withdrawn project switch")


def wait_run(request, run, *, failure=None):
    deadline = time.monotonic() + 4
    while True:
        status = request("/api/runtime/status")
        if status["run_id"] != run:
            raise RuntimeError(("unexpected run", status))
        if failure and not status["running"] and failure in (status["last_error"] or ""):
            return
        if not failure and status["running"] and (status["scan_count"] or 0) >= 2:
            return
        if time.monotonic() > deadline:
            raise RuntimeError(("unexpected startup result", failure, status))
        time.sleep(0.015)


def verify(server, spare):
    with private_home() as (home, env):
        project = {"path": str(shutil.copytree(PROJECT, home / PROJECT.name))}
        with serving([server], env) as (addr, _), closing(HTTPConnection(addr, timeout=5)) as client:
            request = requests(client)
            if spare == 0:
                check_queue(addr, request, project)
            request("/api/projects/open", project)
            request("/api/project/validate", {})
            with reserve_all_but(spare):
                if spare == 0:
                    reason = request("/api/run", {}, expect=503)
                    if b"cannot start scan thread" not in reason or request("/api/runtime/status")["running"]:
                        raise RuntimeError(("failed registration exposed as running", reason))
                else:
                    failure = {1: "cannot start RETAIN writer", 2: "starting snapshot publisher"}.get(spare)
                    wait_run(request, request("/api/run", {})["run_id"], failure=failure)
            wait_run(request, request("/api/run", {})["run_id"])
            request("/api/stop", {})
        if not (home / PROJECT.name / "retain-state/retain.json").is_file():
            raise RuntimeError("a refused writer prevented subsequent persistence")
        print(f"spare threads {spare}: admission, recovery and final checkpoint passed")


def verify_device_admission(server):
    """Refuse the I/O owner before opening a socket if no thread is available."""
    with private_home() as (home, env), socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen()
        project = shutil.copytree(PROJECT.with_name("sim_smoke"), home / "io")
        modbus_device(project, "a", listener.getsockname()[1])
        with serving([server], env) as (addr, _), closing(HTTPConnection(addr, timeout=5)) as client:
            request = requests(client)
            request("/api/projects/open", {"path": str(project)})
            request("/api/project/validate", {})
            with reserve_all_but(1):
                start = request("/api/run", {})
                wait_run(request, start["run_id"], failure="cannot start device I/O thread")
                listener.setblocking(False)
                try:
                    attempt, _ = listener.accept()
                except BlockingIOError:
                    pass
                else:
                    attempt.close()
                    raise RuntimeError("a device was opened before I/O admission")
            (project / "devices/a.toml").unlink()
            wait_run(request, request("/api/run", {})["run_id"])
            request("/api/stop", {})
        print("no I/O worker available: startup refused before connecting, then recovered")


def verify_watchdog(server, edge):
    """No thread slot is available when the live watchdog needs an I/O task."""
    with isolated(server, demo=True) as (addr, env), closing(HTTPConnection(addr, timeout=4)) as demo:
        home = Path(env["HOME"])
        project = shutil.copytree(PROJECT.with_name("sim_smoke"), home / "io")
        devices = project / "devices"
        devices.mkdir(exist_ok=True)
        if list(devices.iterdir()):
            raise RuntimeError("expected a device-free example")
        modbus_device(project, "a", env["IA2_DEMO_PORT"], timeout=1000)
        demo.request("PUT", "/api/_demo/slave/coil/0", b'{"value":1}', {"Content-Type": "application/json"})
        with demo.getresponse() as response:
            if response.status != 200 or not json.loads(response.read())["ok"]:
                raise RuntimeError("coil initialization failed")
        command = [edge, "--project-dir", project, "--state-dir", home / "state"]
        with serving(command, env) as (bind, proc), closing(HTTPConnection(bind, timeout=4)) as client:
            req = requests(client)
            deadline = time.monotonic() + 5
            while (req("/health")["scan_count"] or 0) < 3:
                if time.monotonic() > deadline:
                    raise RuntimeError("startup stalled")
                time.sleep(0.02)
            if not requests(demo)("/api/_demo/slave")["coils"][0]:
                raise RuntimeError("coil must start high")
            with reserve_all_but(0):
                req("/inject-scan-stall", {"stall_ms": 105, "scans": 6})
                deadline = time.monotonic() + 3
                while True:
                    health = req("/health")
                    receipt = health.get("failsafe_status") or {}
                    if health["watchdog_tripped"] and receipt.get("acknowledged") == ["a"]:
                        break
                    if time.monotonic() > deadline:
                        raise RuntimeError(("missing live watchdog receipt", receipt))
                    time.sleep(0.03)
                if requests(demo)("/api/_demo/slave")["coils"][0]:
                    raise RuntimeError("watchdog acknowledged but the simulated coil remained high")
                req("/stop", {})
                if proc.wait(8):
                    raise RuntimeError("stop failed at the process limit")
        print("watchdog reset the simulated coil before exit with no available thread slots")


if __name__ == "__main__":
    os.environ["TOKIO_WORKER_THREADS"] = "2"
    server, edge = (Path(arg).resolve(strict=True) for arg in sys.argv[1:])
    for available in range(4):
        verify(server, available)
    verify_device_admission(server)
    verify_watchdog(server, edge)

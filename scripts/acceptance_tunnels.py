"""Hold the loopback SSH stand-in mid-start through edits and cancellation."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Barrier, Event, Thread
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time

from acceptance_documents import request
from ia2_local import isolated


def wait_for(predicate, message):
    limit = time.monotonic() + 2
    while not predicate():
        if time.monotonic() > limit:
            raise RuntimeError(message)
        time.sleep(0.01)


def exited(pid):
    try:
        os.kill(pid, 0)
        return False
    except ProcessLookupError:
        return True


def effective_options(home, port):
    # Use the installed client's config-only mode, no agent, remote or host config.
    if not (ssh := shutil.which("ssh")):
        return
    args = json.loads((home / "args.json").read_text())
    if args[-2:] != ["--", "fixture.invalid"]:
        raise RuntimeError("SSH options follow the destination")
    config = subprocess.check_output([ssh, "-G", "-F", os.devnull, *args],
                                     text=True, timeout=3)
    if "exitonforwardfailure yes" not in config or not any(
            line.startswith("localforward ") and f":{port} " in line
            for line in config.splitlines()):
        raise RuntimeError("OpenSSH did not parse the loopback forward")



def verify_proxy_capacity(address, home, path):
    """Hold every read on a private HTTP server. Use real curl for all exchanges."""
    stalled = Barrier(9)
    release = Event()
    valid = b' { "value": 1.2300000000000000123, "seq": 42 }\n'
    refusal = b"  busy\nretry later\n "

    class Endpoint(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def respond(self, status, body):
            self.send_response(status)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            if self.path == "/status?view=panel":
                stalled.wait(timeout=5)
                release.wait(timeout=5)
            if self.path.startswith("/logs?"):
                return self.respond(429, refusal)
            if self.path == "/audit":
                return self.respond(200, b'{"tag":"\xff"}')
            if self.path == "/system":
                return self.respond(200, b'{"bad":}')
            self.respond(200, valid)

        def do_POST(self):
            if self.path != "/pause" or self.rfile.read(int(self.headers["Content-Length"])) != b"{}":
                return self.respond(400, b"unexpected command")
            self.respond(202, valid)

    def check(route, status, data=None):
        command = route == "/runtime/pause"
        with closing(HTTPConnection(address, timeout=10)) as client:
            client.request("POST" if command else "GET", f"/api/{path}{route}",
                           b"{}" if command else None, {"Content-Type": "application/json"})
            resp = client.getresponse()
            actual = resp.read()
            if resp.status != status or (data is not None and data != actual):
                raise RuntimeError((route, resp.status, actual[:128]))

    with ThreadingHTTPServer(("127.0.0.1", 0), Endpoint, bind_and_activate=False) as stub:
        stub.request_queue_size = 16
        stub.server_bind()
        stub.server_activate()
        local = home / "fixture-address"
        local.write_text(f"127.0.0.1:{stub.server_port}")
        with closing(HTTPConnection(address, timeout=5)) as client:
            _, _, edge = request(client, "GET", path)
            request(client, "PUT", path, {**edge, "runtime_port": stub.server_port})
        thread = Thread(target=stub.serve_forever, args=(0.05,), daemon=True)
        thread.start()
        try:
            check("/logs", 429, refusal)
            check("/audit", 500)
            check("/system", 500)
            with ThreadPoolExecutor(max_workers=8) as pool:
                pending = [pool.submit(check, "/status?view=panel", 200, valid) for _ in range(8)]
                try:
                    stalled.wait(timeout=5)
                    check("/status", 429)
                    check("/runtime/pause", 202, valid)
                finally:
                    release.set()
                for job in pending:
                    job.result()
            check("/status", 200, valid)
        finally:
            stub.shutdown()
            thread.join()
            local.unlink()
    print("edge proxy status and original bytes, invalid responses, busy readers and command capacity")


def verify(address, home):
    root = shutil.copytree("examples/native_alarms", home / "project")
    path = "edges/test"
    opening, ready = home / "starting", home / "ready"

    def attach():
        with closing(HTTPConnection(address, timeout=6)) as child:
            return request(child, "POST", path + "/attach", {}, allowed=(200, 409))

    with (closing(HTTPConnection(address, timeout=6)) as client,
          ThreadPoolExecutor(max_workers=2) as tasks):
        def call(method, url, data=None):
            return request(client, method, url, data)[2]

        def start():
            opening.unlink(missing_ok=True)
            result = tasks.submit(attach)
            wait_for(lambda: opening.exists() and opening.stat().st_size, "missing forwarder")
            return result, int(opening.read_text())

        def check(expected=None):
            actual = call("GET", path + "/attachment")
            info = expected or {"attachment_id": None, "local_port": None}
            if actual != {"attached": expected is not None, **info}:
                raise RuntimeError((actual, expected))

        call("POST", "projects/open", {"path": str(root)})
        edge = call("POST", "edges", {"host": "fixture.invalid", "name": "test"})
        _, old_version, _ = request(client, "GET", path)
        edge["runtime_port"] = 13003
        call("PUT", path, edge)
        for operation in ("attach", "deploy"):
            request(client, "POST", f"{path}/{operation}", {}, old_version, allowed=(412,))
        if opening.exists():
            raise RuntimeError("a stale request started a listener")
        for mode in ("detach", "close", "change", "delete", "replace"):
            pending, pid = start()
            check()
            if mode == "detach":
                call("POST", path + "/detach", {})
            elif mode == "close":
                call("POST", "projects/close", {})
                call("POST", "projects/open", {"path": str(root)})
            elif mode == "change":
                edge["runtime_port"] = 13002
                call("PUT", path, edge)
            elif mode == "delete":
                call("DELETE", path)
                edge = call("POST", "edges", {"host": "fixture.invalid", "name": "test"})
            else:
                replacement, fresh_pid = start()
            # The cancelled caller and child must exit even before readiness.
            if pending.result(timeout=2)[0] != 409:
                raise RuntimeError(f"uncancelled attachment after {mode}")
            wait_for(lambda: exited(pid), f"orphaned forwarder after {mode}")
            check()
        ready.touch()
        status, _, info = replacement.result(timeout=4)
        if status != 200:
            raise RuntimeError("old request cancelled its replacement")
        check(info)
        effective_options(home, info["local_port"])
        call("PUT", path, {**edge, "notes": "edited"})
        check(info)
        obsolete = path + "/detach?attachment_id=" + info["attachment_id"]
        ready.unlink()
        pending, pid = start()
        request(client, "POST", obsolete, {}, allowed=(409,))
        wait_for(lambda: exited(fresh_pid), "replaced listener still alive")
        ready.touch()
        status, _, new = pending.result(timeout=4)
        if status != 200 or new["attachment_id"] == info["attachment_id"]:
            raise RuntimeError("replacement reused its predecessor's identity")
        request(client, "POST", obsolete, {}, allowed=(409,))
        check(new)
        call("POST", path + "/detach?attachment_id=" + new["attachment_id"], {})
        wait_for(lambda: exited(pid), "conditional detach did not stop listener")
        check()
        result, fresh_pid = start()
        check(result.result(timeout=4)[2])
        call("PUT", path, {**edge, "ssh_port": 2201})
        check()
        wait_for(lambda: exited(fresh_pid), "old endpoint still connected")
        call("POST", path + "/detach", {})
        if shutil.which("curl"):
            verify_proxy_capacity(address, home, path)
        else:
            print("Proxy capacity check skipped (curl unavailable).")
        print("edge target preconditions, pending and live cancellation, replacement, child exit, notes")


if __name__ == "__main__":
    with isolated(Path(sys.argv[1])) as (address, env):
        verify(address, Path(env["HOME"]))

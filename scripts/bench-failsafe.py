#!/usr/bin/env python3
"""Time real Modbus/TCP safe-value requests on disposable loopback connections.

One sample per process. With large sweeps space out the invocations to let
the OS recycle ephemeral ports. No host or project is accepted as input.
"""

import argparse
from contextlib import closing
import hashlib
from http.client import HTTPConnection
import json
from pathlib import Path
import selectors
import socket
import threading
import time

from acceptance_shutdown import modbus_device, requests
from ia2_local import private_home, serving


class Peer:
    """Each adapter opens a different connection to the same loopback slave."""

    def __init__(self):
        self.readers = set()
        self.writes = []
        self.error = None
        self.done = threading.Event()

    def serve(self, listener):
        with selectors.DefaultSelector() as sockets:
            sockets.register(listener, selectors.EVENT_READ)
            try:
                while not self.done.is_set():
                    for key, _ in sockets.select(0.1):
                        client = key.fileobj
                        if client is listener:
                            conn, _ = listener.accept()
                            conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                            sockets.register(conn, selectors.EVENT_READ, bytearray())
                            continue
                        data = client.recv(1024)
                        if not data:
                            if key.data:
                                raise RuntimeError("truncated request")
                            sockets.unregister(client)
                            client.close()
                            continue
                        key.data.extend(data)
                        while len(key.data) >= 12:
                            self.reply(client, bytes(key.data[:12]))
                            del key.data[:12]
            except Exception as error:
                self.error = error
            finally:
                for key in list(sockets.get_map().values()):
                    if key.fileobj is not listener:
                        key.fileobj.close()

    def reply(self, client, request):
        if request[2:7] != b"\0\0\0\x06\x01":
            raise RuntimeError("invalid Modbus header")
        if request[7:] == b"\x01\0\0\0\x01":
            self.readers.add(client)
            client.sendall(request[:4] + b"\0\x04" + request[6:7] + b"\x01\x01\x01")
        elif request[7:] == b"\x05\0\0\0\0":
            self.writes.append((time.perf_counter_ns(), client))
            client.sendall(request)
        else:
            raise RuntimeError("unexpected Modbus request " + request.hex())

    def wait(self, http, condition):
        deadline = time.monotonic() + 15
        while True:
            health = http("/health")
            if self.error:
                raise self.error
            if health.get("fault") or time.monotonic() > deadline:
                raise RuntimeError((health.get("fault"), len(self.readers), len(self.writes)))
            if condition(health):
                return health
            time.sleep(0.005)


def fixture(home, count, port):
    root = home / "many"
    (root / "pous").mkdir(parents=True)
    (root / "project.toml").write_text('name = "many"\nversion = "0.1"\n')
    (root / "tasks.toml").write_text("""[[tasks]]
name = "cycle"
interval_ms = 50
priority = 1

[[programs]]
instance = "main"
program = "Main"
task = "cycle"
""")
    (root / "pous/main.st").write_text("""PROGRAM Main
VAR scans : UDINT; END_VAR
scans := scans + 1;
END_PROGRAM
""")
    for i in range(count):
        modbus_device(root, f"d{i:04}", port, poll=30000)
    return root


def measure(binary, count):
    with private_home() as (home, env), socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen(256)
        project = fixture(home, count, listener.getsockname()[1])
        env.update(TOKIO_WORKER_THREADS="2", RUST_LOG="off")
        command = [binary, "--project-dir", project, "--state-dir", home / "state"]
        peer = Peer()
        thread = threading.Thread(target=peer.serve, args=(listener,))
        thread.start()
        try:
            with serving(command, env) as (address, proc), closing(HTTPConnection(address, timeout=10)) as client:
                request = requests(client)
                start = peer.wait(request, lambda h: h["scan_count"] >= 2)
                if len(peer.readers) != count or not start["fieldbus_healthy"] or peer.writes:
                    raise RuntimeError(("unexpected startup", len(peer.readers), len(peer.writes), count))
                request("/inject-scan-stall", {"stall_ms": 65, "scans": 6})
                peer.wait(request, lambda h: h["watchdog_tripped"] and
                          len((h.get("failsafe_status") or {}).get("acknowledged", [])) == count)
                time.sleep(0.18)
                status = request("/status?view=panel")
                if len(peer.writes) != count:
                    raise RuntimeError("missing or repeated watchdog write")
                stop = time.perf_counter_ns()
                request("/stop", {})
                if proc.wait(10):
                    raise RuntimeError("runtime did not exit cleanly")
        finally:
            peer.done.set()
            thread.join()
        if peer.error:
            raise peer.error
        live, final = peer.writes[:count], peer.writes[count:]
        for sweep in (live, final):
            if len(sweep) != count or {conn for _, conn in sweep} != peer.readers:
                raise RuntimeError("expected one zero per seeded connection in each sweep")
        return {
            "sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
            "devices": count,
            "verified_writes": len(peer.writes),
            "watchdog_span_ms": (live[-1][0] - live[0][0]) / 1e6,
            "stop_first_ms": (final[0][0] - stop) / 1e6,
            "stop_last_ms": (final[-1][0] - stop) / 1e6,
            "max_scan_us": status.get("max_scan_us"),
            "overruns_including_injection": status.get("scan_overruns"),
        }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--devices", default=64, type=int)
    args = parser.parse_args()
    if not 1 <= args.devices <= 4096:
        parser.error("use 1..4096 devices")
    print(json.dumps(measure(args.binary.resolve(strict=True), args.devices)))

#!/usr/bin/env python3
"""Replace only the SSH hop in an isolated test. Never open an SSH connection."""
import os
from pathlib import Path
import shlex
import sys
from urllib.parse import urlsplit

home = Path(os.environ["IA2_ACCEPTANCE_HOME"])
if home != Path.home() or not home.name.startswith("ia2-local-"):
    sys.exit("the SSH substitute needs a private home")
if "-L" in sys.argv:
    # Hold the listener until the test has acted on the pending request.
    import json
    import socket
    import time

    local, port, remote, target = sys.argv[sys.argv.index("-L") + 1].split(":")
    if (local != "127.0.0.1" or remote != local or sys.argv[-2:] != ["--", "fixture.invalid"]
            or "ExitOnForwardFailure=yes" not in sys.argv or "-N" not in sys.argv):
        sys.exit("unexpected forwarding arguments")
    address = home / "fixture-address"
    stream = address.exists() and address.read_text() == f"{remote}:{target}"
    deadline = time.monotonic() + (45 if stream else 15)
    (home / "args.json").write_text(json.dumps(sys.argv[1:]))
    (home / "starting").write_text(str(os.getpid()))
    while not (home / "ready").exists():
        if time.monotonic() > deadline:
            sys.exit("fixture port never released")
        time.sleep(0.005)
    with socket.socket() as listener:
        listener.bind((local, int(port)))
        listener.listen()
        listener.settimeout(0.1)
        while time.monotonic() < deadline:
            try:
                peer, _ = listener.accept()
                with peer:
                    if not stream:
                        continue
                    peer.settimeout(2)
                    request = bytearray()
                    while b"\r\n\r\n" not in request and len(request) < 16384:
                        part = peer.recv(16384)
                        if not part:
                            break
                        request.extend(part)
                    if not request:  # server readiness check
                        continue
                    if not request.startswith(b"GET /events?delta=true HTTP/1.1\r\n"):
                        sys.exit("unexpected remote read")
                    with socket.create_connection((remote, int(target)), timeout=3) as edge:
                        edge.sendall(request)
                        while time.monotonic() < deadline and (chunk := edge.recv(65536)):
                            peer.sendall(chunk)
            except (TimeoutError, ConnectionError):
                pass
    sys.exit(0)

command = shlex.split(sys.argv[-1])
url = urlsplit(command[-1])
if (sys.argv[-2] != "fixture.invalid" or command[0] != "curl"
        or url.scheme != "http" or url.netloc != (home / "fixture-address").read_text()
        or url.hostname != "127.0.0.1"
        or url.path not in {"/status", "/timing", "/history", "/history/previous", "/logs", "/audit", "/system", "/health", "/write", "/force", "/alarms/enabled/ack",
                            "/pause", "/resume", "/step", "/unforce"}):
    sys.exit("unexpected command in loopback proxy acceptance")
if url.path in {"/write", "/force"} and not any(
        arg.lower().startswith("x-ia2-run-id: ") for arg in command):
    sys.exit("proxy dropped the run precondition")
# The selected address is a fresh, private loopback runtime. Ignore user curlrc and proxies.
os.execvp("curl", ["curl", "-q", "--noproxy", "*", *command[1:]])

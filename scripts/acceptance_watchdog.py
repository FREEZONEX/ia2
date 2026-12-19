"""Compare the frozen watchdog window with actual writes to a loopback slave."""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from http.client import HTTPConnection
import json
from pathlib import Path
import socket
import struct
import sys
import time

from ia2_local import private_home, requests, serving


CHANNELS = 256


def fixture(home, port):
    root = home / "watch"
    (root / "pous").mkdir(parents=True)
    (root / "devices").mkdir()
    (root / "project.toml").write_text('name="watch"\nversion="0.1"\n')
    (root / "tasks.toml").write_text("""[[tasks]]
name = "cycle"
interval_ms = 50
priority = 1
[[programs]]
instance = "main"
program = "Main"
task = "cycle"
""")
    names = [f"out{i}" for i in range(CHANNELS)]
    # A nonzero word identifies its exact scan, even if the poller coalesces writes.
    (root / "pous/main.st").write_text(
        "PROGRAM Main\nVAR serial:UINT;\n" + "".join(f"{name}:UINT;\n" for name in names) +
        "END_VAR\nserial:=serial+1;\n" + "".join(f"{name}:=serial;\n" for name in names) +
        "END_PROGRAM\n")
    (root / "devices/peer.toml").write_text(f"""name = "peer"
protocol = "modbus"
slave_id = 1
poll_interval_ms = 30000
timeout_ms = 2000
[transport]
kind = "tcp"
host = "127.0.0.1"
port = {port}
""" + "".join(f'[[channels]]\nname="{name}"\nkind="holding_register"\naddress={i}\n'
              'data_type="u16"\naccess="write"\n' for i, name in enumerate(names)))
    (root / "iomap.toml").write_text("".join(
        f'[[mappings]]\napplication="main"\nvariable="{name}"\ndirection="output"\n'
        f'device="peer"\nchannel="{name}"\n' for name in names))
    return root


def record(listener):
    words = Counter()
    resets = Counter()
    with closing(listener.accept()[0]) as conn, conn.makefile("rb") as stream:
        conn.settimeout(8)
        conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        while header := stream.read(7):
            transaction, protocol, length, unit = struct.unpack(">HHHB", header)
            if protocol or unit != 1 or not 2 <= length <= 254:
                raise RuntimeError(header.hex())
            body = stream.read(length - 1)
            code, address, value = struct.unpack(">BHH", body[:5])
            if code == 3:  # initial read
                reply = bytes([code, 2 * value]) + bytes(2 * value)
            elif code in (6, 16):
                values = (value,) if code == 6 else struct.unpack(f">{value}H", body[6:])
                for index, word in enumerate(values, address):
                    if word:
                        if resets:
                            raise RuntimeError("ordinary write after a reset")
                        words[word] += 1
                    else:
                        resets[index] += 1
                reply = body[:5]
            else:
                raise RuntimeError(body.hex())
            conn.sendall(struct.pack(">HHHB", transaction, 0, len(reply) + 1, 1) + reply)
    return words, resets


def check_trace(path, pid, window, started):
    """Match the diagnostic writer to the same five scans seen over HTTP."""
    records = [json.loads(line) for line in path.read_bytes().splitlines()]
    header, end = records[0], records[-1]
    if header["kind"] != "start" or header["pid"] != pid or not header["tid"]:
        raise RuntimeError(("unexpected scan process or thread", header))
    rows = [r for r in records if r["kind"] == "miss"]
    if (end["kind"] != "end" or end["written"] != len(rows)
            or end["dropped"] or end["marker_errors"]):
        raise RuntimeError(("incomplete scan trace", end))
    if sys.platform == "win32":
        # CPython's Windows performance counter also uses QPC, in nanoseconds.
        if (header["clock"] != "QueryPerformanceCounter" or header["marker_enabled"]
                or not started <= end["mono_ns"] <= time.perf_counter_ns()):
            raise RuntimeError(("wrong Windows clock or epoch", header, end))
    actual = {}
    for total, row in enumerate(rows, 1):
        if (row["total"] != total or row["pid"] != pid or row["tid"] != header["tid"]
                or row["scan"] in actual or row["end_ns"] > end["mono_ns"]
                or row["deadline_ns"] != row["due_ns"] + 50_000_000
                or row["late_ns"] != row["end_ns"] - row["deadline_ns"]):
            raise RuntimeError(("inconsistent scan trace", row))
        actual[row["scan"]] = (row["start_delay_ns"], row["body_ns"])
    for miss in window:
        expected = (miss["start_delay_ns"], miss["duration_ns"])
        if actual.get(miss["scan_count"]) != expected:
            raise RuntimeError(("trace differs from watchdog", miss, actual))
    print(f'{header["clock"]} trace matched all five watchdog scans and closed without drops.')


def verify(binary, *, edge, trace=False):
    with private_home() as (home, env), socket.socket() as listener, ThreadPoolExecutor(1) as pool:
        listener.bind(("127.0.0.1", 0))
        listener.listen()
        listener.settimeout(8)
        project = fixture(home, listener.getsockname()[1])
        capture = home / "scan.jsonl"
        if trace:
            env["IA2_SCAN_TRACE_JSONL"] = str(capture)
        prefix = "" if edge else "/api/runtime"
        command = [binary]
        if edge:
            command.extend(["--project-dir", project, "--state-dir", home / "state"])
        started = time.perf_counter_ns()
        with (serving(command, env) as (addr, proc), closing(HTTPConnection(addr, timeout=6)) as conn):
            peer = pool.submit(record, listener)
            request = requests(conn)
            if not edge:
                request("/api/projects/open", {"path": str(project)})
                request("/api/run", {})

            def wait(until):
                end = time.monotonic() + 6
                while time.monotonic() < end:
                    status = request(prefix + "/status")
                    if until(status):
                        return status
                    if peer.done():
                        raise RuntimeError(("early disconnect", peer.result()))
                    time.sleep(.01)
                raise RuntimeError("no scan progress or missing watchdog acknowledgement")

            wait(lambda s: s["scan_count"] >= 3)
            request(prefix + "/inject-scan-stall", {"stall_ms": 80, "scans": 5})
            trip = wait(lambda s: s["watchdog_tripped"] and
                        s["failsafe_status"]["acknowledged"] == ["peer"])
            misses = trip["timer"]["watchdog"]["misses"]
            if len(misses) != 5 or misses[-1]["start_delay_ns"] < 50_000_000:
                raise RuntimeError(("expected an already late fifth scan", misses))
            fifth = misses[-1]["scan_count"]
            wait(lambda s: s["scan_count"] > fifth)
            request("/stop" if edge else "/api/stop", {})
            if edge and proc.wait(8):
                raise RuntimeError("failed to stop")
            words, resets = peer.result(timeout=8)
        if resets != {i: 2 for i in range(CHANNELS)}:
            raise RuntimeError(("expected one reset at latch and one at shutdown per channel", resets))
        if not words or max(words) != fifth - 1:
            raise RuntimeError(("unexpected last normal write", fifth, words))
        if trace:
            check_trace(capture, proc.pid, misses, started)
        print(f"{binary.name} published through scan {fifth - 1}, withheld scan {fifth}, "
              f"and reset all {CHANNELS} registers twice.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("runtime", type=Path)
    parser.add_argument("--trace", action="store_true", help="check a scan-trace runtime build")
    args = parser.parse_args()
    verify(args.server.resolve(), edge=False)
    verify(args.runtime.resolve(), edge=True, trace=args.trace)

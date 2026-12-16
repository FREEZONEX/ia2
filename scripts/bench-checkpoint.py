#!/usr/bin/env python3
"""Measure a large local checkpoint. Launch this script once per sample."""
import argparse
from contextlib import closing
import hashlib
from http.client import HTTPConnection
import json
from pathlib import Path
import resource
import sys
import time

from ia2_local import private_home, requests, serving


def project(root, size):
    (root / "pous").mkdir(parents=True)
    (root / "project.toml").write_text("""name="storage"
[retain]
project_id="checkpoint-load"
sample_interval_ms=100
""")
    (root / "tasks.toml").write_text("""[[tasks]]
name="cycle"
interval_ms=2
priority=1
""" + "".join(f'[[programs]]\ninstance="m{k}"\nprogram="Main"\ntask="cycle"\n' for k in range(2)))
    (root / "pous/main.st").write_text(f"""PROGRAM Main
VAR RETAIN
    bank : ARRAY[-1..{size-2}] OF DINT := [{size}(7)];
    count : DINT;
    trigger : BOOL;
END_VAR
count := count + 1;
bank[(count MOD {size}) - 1] := count;
END_PROGRAM
""")


def running(request):
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        status = request("/status?view=panel")
        if status["fault"]:
            raise RuntimeError(status["fault"])
        if status["scan_count"] > 0:
            return status
        time.sleep(.002)
    raise RuntimeError("no completed scan")


def verify(path, size, previous=0):
    state = json.loads(path.read_bytes())
    count = previous + state["scan_count"]
    table = state["vars"]
    if state["schema"] != 3 or len(table) != 2 * (size + 2) or count <= previous:
        raise RuntimeError("missing scans or retained words")
    for unit in ("m0.", "m1."):
        if int(table[unit + "count"]["bits"]) != count or table[unit + "trigger"]["bits"] != "0":
            raise RuntimeError(f"{unit} counter or pulse restoration mismatch")
        for index in range(size):
            last = count - (count - index) % size
            expected = last if last > 0 else 7
            key = f"{unit}bank[{index-1}]"
            if int(table[key]["bits"]) != expected:
                raise RuntimeError((key, table[key], expected))
    return count


def run(edge, size, duration, budget, timing):
    result = dict(sha256=hashlib.sha256(edge.read_bytes()).hexdigest(), slots=2 * (size + 2))
    with private_home() as (home, env):
        if budget:
            env["IA2_MACOS_SCAN_BUDGET_US"] = str(budget)
        root = home / "storage"
        project(root, size)
        path = home / "state" / "retain.json"
        command = [edge, "--project-dir", root, "--state-dir", path.parent]
        start = time.monotonic()
        with serving(command, env) as (addr, _), closing(HTTPConnection(addr, timeout=12)) as conn:
            request = requests(conn)
            first = running(request)
            result.update(start_ms=round(1000 * (time.monotonic() - start), 2),
                          budget_us=first["timer"].get("macos_budget_us"))
            if budget and result["budget_us"] != budget:
                raise RuntimeError("requested timer policy unavailable")
            request("/write", {"name": "m0.trigger", "value": 1, "pulse_ms": 60000})
            seen, changed = None, 0
            begin = time.monotonic()
            while time.monotonic() - begin < duration:
                try:
                    current = path.stat().st_ino
                    if current != seen:
                        seen = current
                        changed += 1
                except FileNotFoundError:
                    pass
                time.sleep(.01)
            last = running(request)
            result.update(seconds=round(time.monotonic() - begin, 3), replacements_seen=changed,
                          overruns=last["scan_overruns"], max_scan_us=last["max_scan_us"],
                          dropped=last["snapshot_dropped"])
            if timing:
                report = request("/timing")
                if report["run_id"] != last["run_id"]:
                    raise RuntimeError("run changed during checkpoint measurement")
                result.update(timer=last["timer"], instances=report["instances"])
            if not changed:
                raise RuntimeError("no periodic file observed")
            end = time.monotonic()
        usage = resource.getrusage(resource.RUSAGE_CHILDREN)
        result.update(stop_ms=round(1000 * (time.monotonic() - end), 2),
                      peak_bytes=usage.ru_maxrss * (1 if sys.platform == "darwin" else 1024),
                      cpu_seconds=round(usage.ru_utime + usage.ru_stime, 4),
                      file_bytes=path.stat().st_size, count=verify(path, size))
        start = time.monotonic()
        with serving(command, env) as (addr, _), closing(HTTPConnection(addr, timeout=12)) as conn:
            running(requests(conn))
            result.update(restart_ms=round(1000 * (time.monotonic() - start), 2))
        result["after_restart"] = verify(path, size, result["count"])
        print(json.dumps(result))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--size", type=int, default=60000, help="array length in each of two PROGRAMs")
    parser.add_argument("--seconds", type=int, default=5)
    parser.add_argument("--macos-budget-us", type=int)
    parser.add_argument("--timing", action="store_true",
                        help="also record per-instance timing on runtimes supporting /timing")
    options = parser.parse_args()
    if not (1 <= options.seconds <= 45 and 1 <= options.size <= 65000):
        parser.error("use 1..45 s and 1..65000 elements")
    if options.macos_budget_us and sys.platform != "darwin":
        parser.error("the optional scheduling policy requires macOS")
    run(options.binary.resolve(strict=True), options.size, options.seconds, options.macos_budget_us, options.timing)

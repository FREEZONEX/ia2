#!/usr/bin/env python3
"""Check a portable cyclic ST load against an integer model, without devices."""
import argparse
from contextlib import closing
import csv
import hashlib
from http.client import HTTPConnection
import json
from pathlib import Path
import shutil
import sys
import time

from ia2_local import loopback, private_home, requests


PROJECT = Path(__file__).resolve().parents[1] / "examples/native_process"
EPOCH = 127 * 8192
VECTORS = [1, 2, 3, 16, 64, 256, 257, 1024, 3392, 4096, 8192]


def reference(scans):
    """Derive input samples from scan numbers. All levels are in quarter units."""
    if not scans or min(scans) < 1 or max(scans) > EPOCH:
        raise ValueError(f"scanNo must be between 1 and {EPOCH}")
    high = [False] * 256
    phase_sum = sum(range(127))
    trace = first = mark = 0
    for n in range(1, max(scans) + 1):
        periods, phase = divmod(n, 127)
        offset = periods * phase_sum + phase * (phase + 1) // 2
        raw = [(offset + n * (37 * i + 19)) % 4096 for i in range(256)]
        high = [x >= 3328 or (x >= 3072 and was) for x, was in zip(raw, high)]
        frame = sum((x + flag) * k for k, (x, flag) in enumerate(zip(raw, high), 1)) % 1000003
        trace = (37 * trace + frame + sum(high)) % 1000003
        if n == 1:
            first = trace
        if n == 256:
            mark = trace
        if n in scans:
            yield dict(scanNo=n, phaseShift=phase, channel=256, highCount=sum(high),
                       total=(sum(raw) - 512 * 4 * 256) / 4, frameCode=frame,
                       traceCode=trace, firstCode=first, markCode=mark)


def interrupted(status, where):
    fields = ("fault", "watchdog_tripped", "timer", "scan_count", "scan_overruns",
              "max_scan_us", "snapshot_dropped")
    state = {key: status.get(key) for key in fields}
    raise RuntimeError(f"{where}: {json.dumps(state)}")


def read_window(get, run, previous, period):
    # Skip a full warmup window. Avoid polling the server on each scan.
    deadline = time.monotonic() + 15 + 2 * 1024 * period / 1000
    while time.monotonic() < deadline:
        report = get("/timing")
        row, = report["instances"]
        if (report["run_id"], report["window"], row["period_ms"]) != (run, 1024, period):
            raise RuntimeError("unexpected timing run, window or period")
        remaining = previous + 1024 - row["completed"]
        if remaining <= 0:
            for key in ("duration_ns", "start_delay_ns"):
                values = row[key]
                order = [values[field] for field in ("min", "p50", "p95", "p99", "max")]
                if values["count"] != 1024 or order != sorted(order):
                    raise RuntimeError(f"invalid distribution {values}")
            return row
        time.sleep(max(.001, remaining * period / 1000))
    interrupted(get("/status"), "no full timing window")


def observe(args):
    binary = args.binary.resolve(strict=True)
    data = dict(binary_sha256=hashlib.sha256(binary.read_bytes()).hexdigest(),
                st_sha256=hashlib.sha256((PROJECT / "pous/main.st").read_bytes()).hexdigest(),
                period_ms=args.period_ms, macos_budget_us=args.macos_budget_us)
    readings = {}
    with private_home() as (home, env):
        path = home / "process"
        (path / "pous").mkdir(parents=True)
        for leaf in ("project.toml", "pous/main.st"):
            shutil.copyfile(PROJECT / leaf, path / leaf)
        tasks = (PROJECT / "tasks.toml").read_text()
        (path / "tasks.toml").write_text(tasks.replace("interval_ms = 5", f"interval_ms = {args.period_ms}"))
        if args.linux_rt_priority is not None:
            env["IA2_SCAN_TIMER_RT_PRIORITY"] = str(args.linux_rt_priority)
            data["linux_rt_priority"] = args.linux_rt_priority
        if args.macos_precedence is not None:
            env["IA2_MACOS_SCAN_PRECEDENCE"] = str(args.macos_precedence)
            data["macos_precedence"] = args.macos_precedence
        if args.macos_budget_us:
            env["IA2_MACOS_SCAN_BUDGET_US"] = str(args.macos_budget_us)
        command = [binary, "--project-dir", path, "--state-dir", home / "state"]
        with loopback(command, env) as address, closing(HTTPConnection(address, timeout=10)) as client:
            get = requests(client)
            run = get("/status")["run_id"]
            start = time.monotonic()
            warmup = read_window(get, run, 0, args.period_ms)
            data["warmup_completed"] = previous = warmup["completed"]
            data["warmup_misses"] = misses = warmup["deadline_misses"]
            if args.jsonl:
                print(json.dumps(dict(event="start", windows=args.windows, **data)), flush=True)
            else:
                data["windows"] = []
            last_snapshot = 0
            for n in range(1, args.windows + 1):
                row = read_window(get, run, previous, args.period_ms)
                previous = row["completed"]
                status = get("/status")
                if status["fault"] or status["watchdog_tripped"] or status["run_id"] != run:
                    interrupted(status, f"unexpected runtime state at scan {previous}")
                if (args.macos_precedence is not None and
                        (status.get("timer") or {}).get("macos_precedence", 0) != args.macos_precedence):
                    raise RuntimeError("unexpected scan thread precedence")
                if (status.get("timer") or {}).get("linux_rt_priority") != args.linux_rt_priority:
                    raise RuntimeError("requested Linux scan scheduling unavailable")
                if (status.get("timer") or {}).get("macos_budget_us") != args.macos_budget_us:
                    raise RuntimeError("requested timer policy unavailable")
                snap = status["last_snapshot"]
                if not snap or snap["scan_count"] <= last_snapshot or row["deadline_misses"] < misses:
                    raise RuntimeError("no fresh snapshot or timing counters went backwards")
                last_snapshot, misses = snap["scan_count"], row["deadline_misses"]
                values = {v["name"]: v["numeric"] for v in snap["vars"] if v.get("numeric") is not None}
                cycle = (snap["scan_count"] - 1) % EPOCH + 1
                if snap["run_id"] != run or values["scanNo"] != cycle:
                    raise RuntimeError("snapshot and program cycles differ")
                if readings.setdefault(cycle, values) != values:
                    raise RuntimeError(f"cyclic values changed across epochs at {cycle}")
                window = dict(completed=previous, deadline_misses=misses, duration_ns=row["duration_ns"],
                              start_delay_ns=row["start_delay_ns"], snapshot_scan=last_snapshot, values=values)
                if args.jsonl:
                    print(json.dumps(dict(event="window", n=n, seconds=round(time.monotonic() - start, 3),
                                          timer=status.get("timer"), max_scan_us=status["max_scan_us"],
                                          dropped=status["snapshot_dropped"], **window)), flush=True)
                else:
                    data["windows"].append(window)
    # Do the reference computation after the timed process has exited.
    for target in reference(readings):
        values = readings[target["scanNo"]]
        if target != values:
            raise RuntimeError(f"unexpected ST outputs {values}, expected {target}")
    if args.jsonl:
        return dict(event="checked", snapshots=args.windows, distinct_scans=len(readings))
    return data


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--binary", type=Path, help="ia2-runtime executable")
    source.add_argument("--vectors", nargs="*", type=int, help="print expected rows as TSV without running IA2")
    parser.add_argument("--period-ms", type=int, default=5)
    parser.add_argument("--windows", type=int, default=5)
    scheduling = parser.add_mutually_exclusive_group()
    scheduling.add_argument("--macos-budget-us", type=int)
    scheduling.add_argument("--linux-rt-priority", type=int, choices=range(1, 21),
                            help="request verified SCHED_RR for the Linux scan thread")
    scheduling.add_argument("--macos-precedence", type=int, choices=range(17),
                            help="ordinary scan thread importance on macOS (0 inherits the launcher)")
    parser.add_argument("--jsonl", action="store_true",
                        help="stream windows for a long run. Only the final checked record confirms success")
    args = parser.parse_args()
    if args.vectors is not None:
        rows = reference(set(args.vectors or VECTORS))
        first = next(rows)
        writer = csv.DictWriter(sys.stdout, fieldnames=list(first), delimiter="\t", lineterminator="\n")
        writer.writeheader()
        writer.writerow(first)
        writer.writerows(rows)
        return
    if args.windows < 1 or args.period_ms < 1:
        parser.error("--windows and --period-ms must be positive")
    if args.linux_rt_priority is not None and sys.platform != "linux":
        parser.error("--linux-rt-priority requires Linux")
    if args.macos_precedence is not None and sys.platform != "darwin":
        parser.error("--macos-precedence requires macOS")
    if args.macos_budget_us is not None and (sys.platform != "darwin" or args.macos_budget_us < 1):
        parser.error("--macos-budget-us requires a positive budget on macOS")
    print(json.dumps(observe(args), indent=None if args.jsonl else 2))


if __name__ == "__main__":
    main()

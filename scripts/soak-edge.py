#!/usr/bin/env python3
"""Run a generated, device-free periodic application in a private edge process.

Use the same script and parameters to compare two binaries. The ST workload
has a closed-form result after any number of complete scans. Each polling
sample, exported checkpoint and final durable file is checked independently.
"""
import argparse
from contextlib import closing
import hashlib
from http.client import HTTPConnection
import json
from pathlib import Path
import sys
import time

from ia2_local import private_home, loopback


def require(ok, detail):
    if not ok:
        raise RuntimeError(detail)


def fixture(project, period):
    (project / "pous").mkdir(parents=True)
    (project / "project.toml").write_text("""name = "soak"
version = "0.1"
[retain]
project_id = "ia2-periodic-soak"
instance_id = "simulated"
sample_interval_ms = 1000
max_loss_ms = 8000
on_loss = "warn"
""")
    (project / "tasks.toml").write_text(f"""[[tasks]]
name = "main"
interval_ms = {period}
priority = 1
[[programs]]
instance = "main"
program = "Main"
task = "main"
""")
    (project / "alarms.toml").write_text("""[[alarms]]
id = "active"
variable = "active"
condition = "is_true"
severity = "info"
message = "Simulated request active"
""")
    (project / "pous/main.st").write_text("""PROGRAM Main
VAR RETAIN
    cycles, checksum : DINT;
END_VAR
VAR
    i, requested, applied : DINT;
    active : BOOL;
END_VAR
cycles := cycles + 1;
FOR i := 1 TO 64 DO
    checksum := (checksum + i) MOD 100003;
END_FOR;
applied := requested;
active := (applied MOD 2) = 1;
END_PROGRAM
""")


def check_calculation(scan, cycles, checksum):
    expected = (scan * (64 * 65 // 2)) % 100003
    require(scan == cycles and checksum == expected, (scan, cycles, checksum, expected))


def check_state(state):
    data = state["vars"]
    scan = state["scan_count"]
    check_calculation(scan, int(data["main.cycles"]["bits"]), int(data["main.checksum"]["bits"]))
    return scan


def observe(conn, period, target, budget, precedence, rt_priority=None, windows_priority=None):
    def request(path, payload=None):
        conn.request("GET" if payload is None else "POST", path,
                     None if payload is None else json.dumps(payload),
                     {"Content-Type": "application/json"})
        response = conn.getresponse()
        content = response.read()
        require(response.status == 200, (path, response.status, content[:250]))
        return json.loads(content)

    def check_live():
        status = request("/status")
        tap = status["snapshot_tap"]
        require(not status["fault"] and not status["watchdog_tripped"] and
                not status["devices"] and status["scan_period_ms"] == period, status)
        if rt_priority is not None and status["scan_count"]:
            timer = status["timer"]
            require(timer.get("linux_rt_priority") == rt_priority, timer)
        if budget is not None and status["scan_count"]:
            require(status["timer"]["macos_budget_us"] == budget, status["timer"])
        if windows_priority is not None and status["scan_count"]:
            timer = status["timer"]
            require(timer.get("windows_priority", 0) == windows_priority, timer)
        if precedence is not None and status["scan_count"]:
            timer = status["timer"]
            require(timer.get("macos_precedence", 0) == precedence and "macos_budget_us" not in timer, timer)
        require(not tap["faults"] and tap["running"], tap)
        require(not status["retain"]["attention"], status["retain"])
        return status

    start = time.monotonic()
    progress = start
    reported = 0
    sampled = 0
    checked = 0
    command = 0
    recent = 0
    sent_at = start
    last_saved = 0
    while True:
        status = check_live()
        now = time.monotonic()
        require(now - progress < 15, "scan progress stalled")
        snap = status["last_snapshot"]
        if not snap or status["scan_count"] == sampled:
            time.sleep(.04)
            continue
        scan = status["scan_count"]
        require(scan > sampled and scan == snap["scan_count"], (sampled, scan))
        sampled, progress = scan, now
        values = {v["name"]: int(v["bits"]) for v in snap["vars"]}
        check_calculation(scan, values["cycles"], values["checksum"])
        require(values["active"] == values["applied"] % 2, values)
        checked += 1

        if values["applied"] == command:
            alarms = {a["id"]: a for a in request("/alarms")}
            if alarms["active"]["active"] == bool(command % 2):
                recent = command
        require(recent == command or now - sent_at < 5, ("command not observed", command))
        if recent == command and now - sent_at >= 3 and scan < target:
            command += 1
            request("/write", {"name": "requested", "value": command})
            sent_at = now

        receipt = status["retain"]["persistence"]["last_durable"]
        if receipt and receipt["scan_count"] > last_saved:
            export = request("/retain/checkpoint")
            raw = export["checkpoint_json"].encode()
            require(hashlib.sha256(raw).hexdigest() == export["receipt"]["sha256"], "digest")
            require(json.loads(raw) == export["state"], "checkpoint JSON disagrees with state")
            saved = check_state(export["state"])
            require(saved > last_saved and saved == export["receipt"]["scan_count"], export["receipt"])
            last_saved = saved

        done = scan >= target and recent == command and last_saved != 0
        if done or scan - reported >= 50000:
            series = request("/history?vars=cycles&step_ms=10000")["series"][0]["points"]
            require(series and all(p["min"] <= p["max"] == p["v"] for p in series), "history")
            row = dict(timer=status.get("timer"), seconds=round(now - start, 3), scan=scan, samples=checked, period_ms=period,
                       alarms=recent, durable=last_saved, overruns=status["scan_overruns"],
                       max_scan_us=status.get("max_scan_us"), dropped=status.get("snapshot_dropped"),
                       disk_drops=status.get("history_persist_dropped"), buckets=len(series))
            print(json.dumps(row), flush=True)
            reported = scan
        if done:
            return sampled, status["scan_overruns"]
        require(now - start < 45 + 2 * target * period / 1000, "scans too slow")
        time.sleep(.075)


def check_trace(path, observed_misses):
    misses = late = 0
    peak_delay = peak_body = 0
    with path.open() as records:
        first = json.loads(next(records))
        require(first["kind"] == "start", first)
        entry = first
        for line in records:
            entry = json.loads(line)
            if entry["kind"] == "miss":
                misses += 1
                require(misses == entry["total"], entry)
                late += int(entry["start_delay_ns"] >= entry["interval_ns"])
                peak_delay = max(peak_delay, entry["start_delay_ns"])
                peak_body = max(peak_body, entry["body_ns"])
            else:
                require(entry["dropped"] == entry["marker_errors"] == 0, entry)
        require(entry["kind"] == "end" and entry["written"] == misses >= observed_misses, entry)
    print(json.dumps(dict(misses=misses, late_starts=late, clock=first["clock"],
                          max_miss_start_ns=peak_delay, max_miss_body_ns=peak_body)))


def run(binary, period, target, trace, budget, precedence=None, rt_priority=None, windows_priority=None):
    with private_home() as (root, env):
        project = root / "soak"
        state = root / "state"
        fixture(project, period)
        if trace:
            require(not trace.exists(), "trace requires a new path")
            env["IA2_SCAN_TRACE_JSONL"] = str(trace.resolve())
        if rt_priority is not None:
            env["IA2_SCAN_TIMER_RT_PRIORITY"] = str(rt_priority)
        if windows_priority is not None:
            env["IA2_WINDOWS_SCAN_PRIORITY"] = str(windows_priority)
        if budget is not None:
            env["IA2_MACOS_SCAN_BUDGET_US"] = str(budget)
        if precedence is not None:
            env["IA2_MACOS_SCAN_PRECEDENCE"] = str(precedence)
        command = [binary, "--project-dir", project, "--state-dir", state]
        print(json.dumps(dict(binary=binary.name, sha256=hashlib.sha256(binary.read_bytes()).hexdigest(),
                              target=target, period_ms=period, macos_budget_us=budget,
                              macos_precedence=precedence, linux_rt_priority=rt_priority,
                              windows_priority=windows_priority)), flush=True)
        with loopback(command, env) as address:
            with closing(HTTPConnection(address, timeout=8)) as conn:
                observed, misses = observe(conn, period, target, budget, precedence, rt_priority, windows_priority)
        final = check_state(json.loads((state / "retain.json").read_bytes()))
        require(final >= observed, (observed, final))
        if trace:
            check_trace(trace, misses)
        print(json.dumps(dict(final_scan=final, checked=True)), flush=True)


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--binary", type=Path, default=Path("target/release/ia2-runtime"))
    cli.add_argument("--period-ms", type=int, default=2)
    cli.add_argument("--scans", type=int, default=10000)
    cli.add_argument("--trace", type=Path, help="fresh JSONL path (requires a scan-trace build)")
    scheduling = cli.add_mutually_exclusive_group()
    scheduling.add_argument("--linux-rt-priority", type=int, choices=range(1, 21),
                            help="request verified SCHED_RR for the Linux scan thread")
    scheduling.add_argument("--windows-priority", type=int, choices=(0, 1, 2),
                            help="relative priority on the Windows scan thread (0 inherits the launcher)")
    scheduling.add_argument("--macos-precedence", type=int, choices=range(17),
                            help="ordinary scan thread importance on macOS (0 inherits the launcher)")
    scheduling.add_argument("--macos-budget-us", type=int, help="request a Mach computation budget on this worker")
    params = cli.parse_args()
    if params.linux_rt_priority is not None and sys.platform != "linux":
        cli.error("--linux-rt-priority requires Linux")
    if params.windows_priority is not None and sys.platform != "win32":
        cli.error("--windows-priority requires Windows")
    if params.macos_precedence is not None or params.macos_budget_us is not None:
        if sys.platform != "darwin":
            cli.error("Mach scheduling options require macOS")
    if not (1 <= params.period_ms <= 100 and 1 <= params.scans <= 2_000_000_000):
        cli.error("choose a 1–100 ms period and 1–2 billion scans")
    run(params.binary.resolve(strict=True), params.period_ms, params.scans, params.trace,
        params.macos_budget_us, params.macos_precedence, params.linux_rt_priority, params.windows_priority)

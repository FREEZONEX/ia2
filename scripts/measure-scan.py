#!/usr/bin/env python3
"""Measure a local ia2-runtime with device-free sim_smoke. Prints one JSON row per period."""

import argparse
from contextlib import closing
from http.client import HTTPConnection, HTTPException
import json
import math
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import time

EXAMPLE = Path(__file__).resolve().parents[1] / "examples" / "sim_smoke"


def wait_port(proc, log):
    deadline = time.monotonic() + 15
    while proc.poll() is None and time.monotonic() < deadline:
        match = re.search(r"^IA2_LISTEN_ADDR=127\.0\.0\.1:(\d+)$", log.read_text(errors="replace"), re.M)
        if match:
            return int(match[1])
        time.sleep(0.05)
    reason = "timeout" if proc.poll() is None else f"exit {proc.returncode}"
    raise RuntimeError(f"No loopback port ({reason}). {log.read_text(errors='replace')[-1000:]}")


def sample(port, period, seconds):
    def request(path="/status", body=None):
        # A direct connection never uses HTTP proxies or follows redirects.
        with closing(HTTPConnection("127.0.0.1", port, timeout=3)) as conn:
            payload = None if body is None else json.dumps(body)
            conn.request("GET" if body is None else "POST", path, payload, {"Content-Type": "application/json"})
            response = conn.getresponse()
            if response.status != 200:
                raise RuntimeError(f"{path} returned {response.status} {response.read()[:300]!r}")
            return json.load(response)

    def status(mode):
        s = request()
        if (s["project"] != "sim_smoke" or s["devices"] or s["scan_period_ms"] != period
                or s.get("fault") or s["mode"]["kind"] != mode or not s["last_snapshot"]):
            raise RuntimeError(f"Unexpected /status for {period} ms in {mode} mode: {s}")
        return s

    # The runtime publishes snapshots about every 100 ms. Use two actual
    # snapshot timestamps so publication latency does not bias achieved Hz.
    time.sleep(0.4)
    start = status("running")
    time.sleep(seconds)
    end = status("running")
    elapsed = (end["last_snapshot"]["timestamp_us"] - start["last_snapshot"]["timestamp_us"]) / 1e6
    scans = end["scan_count"] - start["scan_count"]
    if elapsed <= 0 or scans <= 0:
        raise RuntimeError("No scan progress between snapshots")

    request("/pause", {})
    time.sleep(0.25)
    paused = status("paused")["scan_count"]
    time.sleep(0.25)
    if status("paused")["scan_count"] != paused:
        raise RuntimeError("Scans advanced during pause")
    request("/step", {"cycles": 1})
    time.sleep(0.25)
    if status("paused")["scan_count"] != paused + 1:
        raise RuntimeError("Single step did not advance exactly one scan")
    request("/resume", {})
    time.sleep(max(0.25, 2 * period / 1000))
    if status("running")["scan_count"] <= paused + 1:
        raise RuntimeError("Resume did not advance scan count")
    request("/stop", {})
    return dict(version=end["version"], build=end.get("build_commit"), period_ms=period,
                seconds=elapsed, scans=scans, hz=round(scans / elapsed, 2),
                overruns=end["scan_overruns"] - start["scan_overruns"],
                watchdog=end["watchdog_tripped"], pause_step_resume=True)


def measure(binary, period, seconds):
    with tempfile.TemporaryDirectory(prefix="ia2-scan-") as tmp:
        project = Path(tmp) / "sim_smoke"
        (project / "pous").mkdir(parents=True)
        # Never copy device files, northbound.toml or any other local additions.
        for name in ("project.toml", "tasks.toml", "pous/main.st", "alarms.toml", "iomap.toml"):
            shutil.copyfile(EXAMPLE / name, project / name)
        tasks = project / "tasks.toml"
        tasks.write_text(tasks.read_text().replace("interval_ms = 50", f"interval_ms = {period}"))
        command = [binary, "--project-dir", project, "--state-dir", Path(tmp) / "state", "--bind", "127.0.0.1:0"]
        env = {k: v for k, v in os.environ.items() if not k.startswith("IA2_")}
        env.update(HOME=tmp, IA2_PRINT_LISTEN_ADDR="1", RUST_LOG="warn")
        log = Path(tmp) / "runtime.log"
        with log.open("wb") as output, subprocess.Popen(
            command, cwd=tmp, env=env, stdout=output, stderr=subprocess.STDOUT
        ) as proc:
            try:
                row = sample(wait_port(proc, log), period, seconds)
                if proc.wait(timeout=5) != 0:
                    raise RuntimeError(f"Runtime exited with {proc.returncode}")
                return row
            finally:
                if proc.poll() is None:
                    proc.kill()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True, help="Path to ia2-runtime")
    parser.add_argument("--seconds", type=float, default=5)
    parser.add_argument("--period-ms", type=int, nargs="+", default=[1, 2, 5])
    args = parser.parse_args()
    if not math.isfinite(args.seconds) or args.seconds <= 0 or min(args.period_ms) <= 0:
        parser.error("Seconds and periods must be positive and finite")
    for period in args.period_ms:
        try:
            print(json.dumps(measure(args.binary.resolve(), period, args.seconds)), flush=True)
        except (OSError, HTTPException, subprocess.SubprocessError, RuntimeError, KeyError, ValueError) as error:
            parser.exit(1, f"{args.binary} at {period} ms: {error}\n")

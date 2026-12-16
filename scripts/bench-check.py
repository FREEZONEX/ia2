#!/usr/bin/env python3
"""Measure successful IDE checks and optional edge writes on private loopback hosts."""
from contextlib import closing
import http.client
import json
from pathlib import Path
from ia2_local import isolated, loopback, private_home
import sys
import time


def measure(conn, source, variant):
    samples = []
    for i in range(111):
        # Change only a comment. Each edit must miss a byte-content cache.
        body = source if variant == "identical" else source + f"\n(* revision {i:03d} *)".encode()
        start = time.perf_counter_ns()
        conn.request("POST", "/api/check", body, {"Content-Type": "text/plain"})
        response = conn.getresponse()
        payload = response.read()
        elapsed = time.perf_counter_ns() - start
        if response.status != 200 or json.loads(payload) != []:
            raise RuntimeError((response.status, payload[:800]))
        if i >= 10:
            samples.append(elapsed / 1000)
    samples.sort()
    return (f"{samples[i]:.1f}" for i in (50, 95, 99))


def edge_writes(binary, period):
    with private_home() as (home, env):
        project = home / "control"
        (project / "pous").mkdir(parents=True)
        (project / "project.toml").write_text('name="control"\nversion="0.1"\n')
        (project / "tasks.toml").write_text(f"""[[tasks]]
name = "cycle"
interval_ms = {period}
priority = 1
[[programs]]
instance = "main"
program = "Main"
task = "cycle"
""")
        (project / "pous/main.st").write_text("""PROGRAM Main
VAR request, echo, ticks : DINT; END_VAR
ticks := ticks + 1;
echo := request;
END_PROGRAM
""")
        command = [binary.resolve(), "--project-dir", project, "--state-dir", home / "data"]
        with loopback(command, env) as addr, closing(http.client.HTTPConnection(addr, timeout=5)) as conn:
            def send(path, data=None):
                start = time.perf_counter_ns()
                conn.request("GET" if data is None else "POST", path, data,
                             {"Content-Type": "application/json", "X-IA2-Origin": "cs"})
                response = conn.getresponse()
                payload = response.read()
                elapsed = time.perf_counter_ns() - start
                if response.status != 200:
                    raise RuntimeError((path, response.status, payload[:250]))
                return json.loads(payload), elapsed

            def observe(expected):
                deadline = time.monotonic() + 3
                while True:
                    status, _ = send("/status")
                    if status["fault"] or status["watchdog_tripped"]:
                        raise RuntimeError(status)
                    frame = status["last_snapshot"]
                    if frame:
                        cells = {v["name"]: v["bits"] for v in frame["vars"]}
                        if cells["request"] == expected and cells["ticks"] > 0:
                            if period == 60000 and (cells["ticks"] != 1 or cells["echo"] != 0):
                                raise RuntimeError(("unexpected early execution", cells))
                            return
                    if time.monotonic() >= deadline:
                        raise RuntimeError(("no matching snapshot", expected, frame))
                    time.sleep(.01)

            observe(0)
            modes = ["running", "paused"] if period == 60000 else ["running"]
            for phase, mode in enumerate(modes):
                if mode == "paused":
                    # This is a bodyless command. Keep the timed write connection
                    # open even on old builds that reply before draining "{}".
                    send("/pause", b"")
                    deadline = time.monotonic() + 3
                    while send("/status")[0]["mode"]["kind"] != "paused":
                        if time.monotonic() >= deadline:
                            raise RuntimeError("pause was not observed")
                        time.sleep(.01)
                samples = []
                for i in range(111):
                    value = 1 + phase * 111 + i
                    data = json.dumps({"name": "request", "value": value}).encode()
                    result, duration = send("/write", data)
                    if not result["ok"] or result["value"] != value or result["undelivered_device"]:
                        raise RuntimeError(result)
                    if i >= 10:
                        samples.append(duration / 1000)
                observe(value)
                samples.sort()
                print(f"write/{period}ms/{mode}", *(f"{samples[i]:.1f}" for i in (50, 95, 99)), sep="\t")


def bench(server):
    with isolated(server) as (addr, _):
        conn = http.client.HTTPConnection(addr, timeout=10)
        print("workload\tmedian_us\tp95_us\tp99_us")
        for name, path in [("mixer", "examples/loop_overview/pous/mixer.st"),
                           ("gear", "examples/eg_gear_incycle/pous/main.st"),
                           ("library", "library/process-control/pous")]:
            src = Path(path)
            body = (src.read_bytes() if src.is_file() else
                    b"\n".join(f.read_bytes() for f in sorted(src.glob("*.st"))))
            for variant in ("identical", "edited"):
                print(f"{variant}/{name}", *measure(conn, body, variant), sep="\t")
        conn.close()


if __name__ == "__main__":
    bench(Path(sys.argv[1] if len(sys.argv) > 1 else "target/release/server"))
    if len(sys.argv) > 2:
        for interval in (10, 60000):
            edge_writes(Path(sys.argv[2]), interval)

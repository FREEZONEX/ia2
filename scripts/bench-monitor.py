#!/usr/bin/env python3
"""Measure CPU and time to first byte for coexisting edge readers on loopback."""
import argparse
import gzip
from concurrent.futures import ProcessPoolExecutor, ThreadPoolExecutor
from contextlib import closing
from http.client import HTTPConnection
import json
import math
import multiprocessing
from threading import Barrier
from pathlib import Path
import re
import resource
from statistics import median
import time

from ia2_local import private_home, loopback
from acceptance_streams import Events, unpack


def process_cpu():
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    return usage.ru_utime + usage.ru_stime


def get(conn, path, compressed=False):
    conn.request("GET", path, headers={"Accept-Encoding": "gzip" if compressed else "identity"})
    r = conn.getresponse()
    if r.status != 200:
        raise RuntimeError((path, r.status, r.read(256)))
    return r


def fetch(args):
    addr, sse, frames, tags, start, delta, panel, compressed, changing = args
    image = None
    deltas = 0
    wire = size = gaps = previous = 0
    sequenced = None
    waits = []
    completed = []
    with closing(HTTPConnection(addr, timeout=10)) as c:
        c.connect()
        time.sleep(max(0, start - time.monotonic()))
        lag = (time.monotonic() - start) * 1_000_000
        if sse:
            events = Events(get(c, "/events?delta=true" if delta else "/events", compressed), compressed)
        for n in range(frames):
            if sse:
                line = events.readline()
                if not line.startswith(b"data:") or events.readline() != b"\n":
                    raise RuntimeError(("SSE framing", line[:100]))
                data = line[5:].strip()
            else:
                time.sleep(max(0, start + n * .1 - time.monotonic()))
                t = time.perf_counter_ns()
                status = get(c, "/status?view=panel" if panel else "/status", compressed)
                waits.append((time.perf_counter_ns() - t) / 1000)
                data = status.read()
                wire += len(data)
                if status.getheader("Content-Encoding") == "gzip":
                    data = gzip.decompress(data)
                completed.append((time.perf_counter_ns() - t) / 1000)
            size += len(data)
            if panel and not sse:
                status = json.loads(data)
                if ("last_snapshot" in status or "forces" in status or
                        set(status["retain"]) != {"attention"} or not status["run_id"]
                        or status["fault"] or not status["snapshot_tap"]["running"]
                        or status["scan_count"] < previous or status["watchdog_tripped"]):
                    raise RuntimeError("incorrect panel status")
                previous = status["scan_count"]
                continue
            if sse and delta:
                packet = json.loads(data)
                image = unpack(image, packet)
                deltas += int("changes" in packet)
                seq = image["sequence"]
                if image["vars"][0]["bits"] != image["scan_count"]:
                    raise RuntimeError(("bad delta", seq))
                sequenced = True
            else:
                # Earlier runtimes expose scan count but no capture sequence.
                # Order can still be checked. A sequence gap is unknowable.
                if sequenced is None:
                    sequenced = b'"sequence":' in data
                pattern = rb'"sequence":(\d+)' if sequenced else rb'"scan_count":(\d+)'
                seq = int(re.search(pattern, data)[1])
            if seq < previous or sse and seq == previous:
                raise RuntimeError(("sequence", seq, previous))
            if sse and previous and sequenced:
                gaps += seq - previous - 1
            previous = seq
            if n in (0, frames - 1):
                body = image if image is not None else json.loads(data)
                snap = body if sse else body["last_snapshot"]
                if not sse and (body["scan_count"] != snap["scan_count"] or
                                (sequenced and body["run_id"] != snap["run_id"])):
                    raise RuntimeError("status metadata does not match snapshot")
                offset = snap["scan_count"] if changing else 0
                if (len(snap["vars"]) != tags or
                        snap["vars"][0]["bits"] != snap["scan_count"] or
                        snap["vars"][-1]["bits"] != tags - 1 + offset):
                    raise RuntimeError("inconsistent input image")
                if changing and any(v["bits"] != i + offset or v["value"] != str(i + offset)
                                    for i, v in enumerate(snap["vars"])):
                    raise RuntimeError("torn or stale image")
    return size, gaps if sequenced else None, waits, completed, lag, deltas, sse, events.wire if sse else wire


def ready(gate):
    gate.wait(timeout=30)


def pool_for(mode, workers):
    # Prepare workers *before* the edge starts. Keep them alive across
    # all runs so getrusage(CHILDREN) only sees the terminated runtime.
    if mode == "threads":
        return ThreadPoolExecutor(workers, initializer=ready, initargs=(Barrier(workers),))
    ctx = multiprocessing.get_context("spawn")
    return ProcessPoolExecutor(workers, mp_context=ctx, initializer=ready,
                               initargs=(ctx.Barrier(workers),))


def measure(binary, tags, readers, frames, mode, pool, retain, delta, streams_only, panel,
            samples=False, compressed=False, changing=False):
    with private_home() as (home, env):
        root = home / "load"
        (root / "pous").mkdir(parents=True)
        (root / "tasks.toml").write_bytes(Path("examples/native_data/tasks.toml").read_bytes())
        manifest = 'name = "load"\nversion = "0.1"\n'
        if retain:
            manifest += ('[retain]\nproject_id = "private-load"\ninstance_id = "one"\n'
                         'sample_interval_ms = 1000\nmax_loss_ms = 10000\n')
        (root / "project.toml").write_text(manifest)
        declarations = "".join(f"line{i} : DINT := {i};\n" for i in range(1, tags))
        updates = "".join(f"line{i} := line{i} + 1;\n" for i in range(1, tags)) if changing else ""
        (root / "pous/main.st").write_text(
            "PROGRAM Main VAR ticks : DINT;\n" + ("END_VAR VAR RETAIN\n" if retain else "") +
            declarations +
            "END_VAR\nticks := ticks + 1;\n" + updates + "END_PROGRAM\n"
        )
        args = [binary, "--project-dir", root, "--state-dir", home / "state"]
        cpu_start = process_cpu()
        with loopback(args, env) as addr:
            with closing(HTTPConnection(addr, timeout=10)) as monitor:
                def health():
                    return json.loads(get(monitor, "/health").read())

                deadline = time.monotonic() + 10
                while not health()["scan_count"]:
                    if time.monotonic() >= deadline:
                        raise RuntimeError("no completed scan")
                    time.sleep(.03)
                start = time.monotonic() + .15
                clients = [(addr, streams_only or i % 2 == 0, frames, tags, start, delta, panel, compressed, changing)
                           for i in range(readers if streams_only else 2 * readers)]
                results = list(pool.map(fetch, clients))
                elapsed = time.monotonic() - start
                last = json.loads(get(monitor, "/status").read())
                if last["fault"] or last["watchdog_tripped"] or last["devices"]:
                    raise RuntimeError((last["fault"], last["latch_reason"], last["devices"]))
        cpu = process_cpu() - cpu_start
        ttfb = sorted(t for row in results for t in row[2])
        full = sorted(t for row in results for t in row[3])
        p99 = math.ceil(len(ttfb) * .99) - 1
        gaps = [row[1] for row in results if row[6]]
        result = dict(binary=str(binary), tags=tags, clients_per_protocol=readers,
                    messages=len(results) * frames, bytes=sum(row[0] for row in results),
                    gzip=compressed, changing=changing,
                    event_wire_bytes=sum(row[7] for row in results if row[6]),
                    status_wire_bytes=sum(row[7] for row in results if not row[6]),
                    event_bytes=sum(row[0] for row in results if row[6]),
                    panel=panel, status_bytes=sum(row[0] for row in results if not row[6]),
                    streams_only=streams_only, delta=delta, deltas=sum(row[5] for row in results),
                    elapsed_s=round(elapsed, 4), cpu_s=round(cpu, 4),
                    status_p50_us=round(median(ttfb), 1) if ttfb else None,
                    status_p99_us=round(ttfb[p99], 1) if ttfb else None,
                    full_p50_us=round(median(full), 1) if ttfb else None, full_p99_us=round(full[p99], 1) if ttfb else None,
                    client_mode=mode, max_start_lag_us=round(max(row[4] for row in results), 1),
                    retain=retain,
                    subscriber_gaps=sum(gaps) if None not in gaps else None,
                    max_scan_us=last.get("max_scan_us"), overruns=last["scan_overruns"], publisher_drops=last.get("snapshot_dropped"),
                    tap_faults=last["snapshot_tap"]["faults"])
        if samples:
            # Keep both timestamps from each request together. Subtracting
            # two independent percentiles would give the wrong body time.
            result["samples_us"] = [[int(h), int(t)] for row in results
                                    for h, t in zip(row[2], row[3])]
        return result


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("binary", type=Path, nargs="+")
    cli.add_argument("--pairs", type=int, default=1)
    cli.add_argument("--tags", type=int, default=8192)
    cli.add_argument("--changing", action="store_true", help="increment and verify every tag")
    cli.add_argument("--readers", type=int, default=8, help="clients each for /events and /status")
    cli.add_argument("--frames", type=int, default=60)
    cli.add_argument("--client-mode", choices=["processes", "threads"], default="processes")
    cli.add_argument("--retain", action="store_true", help="retain the constant DINT declarations")
    cli.add_argument("--gzip", action="store_true", help="negotiate gzip and measure HTTP body bytes before decoding")
    cli.add_argument("--delta", action="store_true", help="request incremental SSE and reconstruct each image")
    cli.add_argument("--streams-only", action="store_true", help="skip parallel status requests")
    cli.add_argument("--panel", action="store_true", help="use the panel status projection")
    cli.add_argument("--samples", action="store_true",
                     help="include [response headers, complete body] times per status request in µs")
    opt = cli.parse_args()
    if opt.panel and opt.streams_only:
        cli.error("--panel requires status requests")
    if not (2 <= opt.tags <= 32768 and 1 <= opt.readers <= 32 and opt.frames > 1 and opt.pairs > 0):
        cli.error("require 2..32768 tags, 1..32 readers, 2 or more frames and at least one pair")
    count = opt.readers if opt.streams_only else 2 * opt.readers
    with pool_for(opt.client_mode, count) as workers:
        list(workers.map(abs, range(count)))
        for i in range(opt.pairs):
            for path in opt.binary[::(-1 if i % 2 else 1)]:
                result = measure(path.resolve(strict=True), opt.tags, opt.readers, opt.frames,
                                 opt.client_mode, workers, opt.retain, opt.delta, opt.streams_only,
                                 opt.panel, opt.samples, opt.gzip, opt.changing)
                print(json.dumps(result), flush=True)

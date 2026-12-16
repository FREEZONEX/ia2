#!/usr/bin/env python3
"""Time verified virtual requests over a private HTTP connection. No field devices."""
import argparse
from contextlib import closing
import csv
from http.client import HTTPConnection
from pathlib import Path
import shutil
import statistics
import time

from ia2_local import isolated, requests

ROOT = Path(__file__).resolve().parents[1]


def fixture(path, periods, horizon):
    # Assign fewer than 256 priorities and interleave them in file order.
    tasks = []
    programs = []
    for index, period in enumerate(periods):
        tasks.append(f'[[tasks]]\nname = "t{index}"\ninterval_ms = {period}\npriority = {index % 7}\n')
        programs.append(f'[[programs]]\ninstance = "p{index}"\nprogram = "Counter"\ntask = "t{index}"\n')
    (path / "tasks.toml").write_text(''.join(tasks + programs))
    (path / "pous").mkdir()
    (path / "pous/main.st").write_text(
        'PROGRAM Counter VAR value : DINT; END_VAR value := value + 1; END_PROGRAM\n')
    steps = [f"[[steps]]\nwait_ms = {horizon}\n"]
    counts = [horizon // ms + 1 for ms in periods]
    for index in sorted({0, len(periods) // 2, len(periods) - 1}):
        steps.append('[[steps]]\nexpect = { var = "p%d.value", op = "eq", value = %d }\n'
                     % (index, counts[index]))
    return ''.join(steps), sum(counts)


def library(path):
    root = ROOT / "library" / "process-control"
    shutil.copytree(root / "pous", path / "pous")
    tasks = (ROOT / "examples/native_st/tasks.toml").read_text()
    (path / "tasks.toml").write_text(tasks.replace('"Main"', '"demo_main"'))
    # The final watchdog assertion only applies to the live clock.
    scenario = (root / "scenarios/demo-level.toml").read_text()
    return scenario.partition("[[steps]]\nexpect_watchdog")[0], None


def measure(server, repeats, cases):
    with isolated(server) as (addr, env), closing(HTTPConnection(addr, timeout=15)) as conn:
        http = requests(conn)
        for name, spec in cases.items():
            folder = Path(env["HOME"]) / name
            folder.mkdir()
            (folder / "project.toml").write_text(f'name = "{name}"\nversion = "0.1"\n')
            scenario, invocations = library(folder) if spec is None else fixture(folder, *spec)
            http("/api/projects/open", {"path": str(folder)})
            source = folder / "pous/demo_main.st"
            if name == "edit":
                original = source.read_text()
            times = []
            for index in range(repeats + 1):
                if name == "edit":
                    source.write_text(f"(* revision {index:04d} *)\n" + original)
                start = time.perf_counter_ns()
                report = http("/api/sim/run", {"scenario": scenario})
                times.append((time.perf_counter_ns() - start) / 1000)
                if invocations is None:
                    invocations = report["invocations"]
                if not report["ok"] or report["failures"] or report["invocations"] != invocations:
                    raise RuntimeError((name, invocations, report))
                if spec and report["simulated_us"] != spec[1] * 1000:
                    raise RuntimeError((name, report))
            yield name, invocations, times
            http("/api/projects/close", {})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("server", type=Path)
    parser.add_argument("--repeats", type=int, default=11)
    parser.add_argument("--samples", type=Path)
    args = parser.parse_args()
    cases = {
        "library": None,
        "edit": None,
        "short": ([1], 9),
        "one": ([1], 99999),
        "two": ([1, 20], 99999),
        "bank": ([1] * 256, 399),
        "mixed": ([1] + [1000] * 255, 99999),
        "staggered": ([1] + list(range(750, 1005)), 99999),
    }
    print("case\tinvocations\tfirst_us\tmedian_us\tmax_us")
    samples = []
    for name, count, times in measure(args.server, args.repeats, cases):
        print(name, count, times[0], statistics.median(times[1:]), max(times[1:]), sep="\t", flush=True)
        samples.extend((name, i, count, us) for i, us in enumerate(times))
    if args.samples:
        with args.samples.open("x", newline="") as out:
            tsv = csv.writer(out, delimiter="\t", lineterminator="\n")
            tsv.writerow(("case", "request", "invocations", "us"))
            tsv.writerows(samples)


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Compare two release builds, alternating their order and checking final VM cells."""
import argparse
import csv
import hashlib
import io
import json
import math
from pathlib import Path
from statistics import median
import subprocess
import sys


def execute(cmd, path):
    with path.open("x") as stdout, path.with_suffix(".log").open("x") as stderr:
        subprocess.run(cmd, stdout=stdout, stderr=stderr, timeout=300, check=True)
    with path.open() as f:
        return list(csv.DictReader(f, delimiter="\t"))


def values(path):
    cells = {}
    for line in path.read_text().splitlines():
        case, scans, pairs = line.split()
        for pair in pairs.split(","):
            name, bits = pair.split("=")
            key = case, int(scans), name
            if key in cells:
                raise ValueError(f"duplicate {key}")
            cells[key] = int(bits)
    if not cells:
        raise ValueError(f"{path} has no VM observations")
    return cells


def measure(engine, server, *edge, directory):
    directory.mkdir()
    direct = execute([engine], directory / "engine.tsv")
    http = execute([sys.executable, "-B", "scripts/bench-check.py", server, *edge], directory / "http.tsv")
    result = {}
    for group, unit, prefix in ((direct, "ns", ""), (http, "us", "http/")):
        for row in group:
            label = prefix + row["workload"]
            if label in result:
                raise ValueError(f"duplicate workload {label}")
            batch = int(row.get("batch", 1))
            samples = [float(row[f"{p}_{unit}"]) for p in ("median", "p95", "p99")]
            if batch < 1 or not 0 < samples[0] <= samples[1] <= samples[2] < math.inf:
                raise ValueError(f"invalid timings for {label}: batch={batch}, values={samples}")
            result[label] = (unit, batch, *samples)
    return result, values(directory / "engine.log")


# d00966f reports data-segment offsets in the slots for whole FB and array
# declarations. These addresses have no equivalent in a register image.
# Keep an exact set so a missing scalar cannot disappear from the comparison.
LEGACY_HANDLES = {("gear", "sm")} | {
    ("library", name) for name in """
        alm_level avgt_temp casc_temp comp_gas deriv_temp dly_obj dose_lime
        duty_pumps fill_ctl gsch_temp hold_temp ilk_tower integ_dev lim_temp
        mid_temp mov_fill mrev_agit msta_temp pid3s_temp pid_fc_steam pid_level
        pid_milk pid_tc pidp_temp pulser_hammer ratio_milk rs_temp rt_pump_a
        rt_pump_b scale_lt split_milk stats_temp
    """.split()
} | {(case, name) for case in ("transfer", "rotating", "burst", "sweep", "calibration")
     for name in ("src", "dst")} | {("process", name) for name in ("raw", "scaled", "high")}


def verify_cells(base, native):
    missing = base.keys() - native.keys()
    cases = {case for case, _, _ in base}
    handles = {key for key in LEGACY_HANDLES if key[0] in cases}
    if missing and (len(missing) != len(handles) or
                    {(case, name) for case, _, name in missing} != handles):
        raise ValueError(f"unexpected missing cells {sorted(missing)}")
    for key, bits in native.items():
        if base.get(key) != bits:
            raise ValueError(f"divergence at {key}: {base.get(key)} vs {bits}")
    print("checked", len(native), "scalar cells, baseline slots", len(base), file=sys.stderr)


def paired_ratios(directory, by_build):
    # Preserve the pairing. Under changing machine load, a ratio of two
    # independent medians can differ from every individual comparison.
    with (directory / "paired.tsv").open("x", newline="") as output:
        out = csv.writer(output, delimiter="\t", lineterminator="\n")
        out.writerow(["workload", "statistic", "pairs", "min_ratio", "median_ratio", "max_ratio",
                      "native_faster"])
        if len(by_build["base"]) != len(by_build["native"]):
            raise ValueError("unpaired measurements")
        pairs = list(zip(by_build["base"], by_build["native"]))
        for label in by_build["base"][0]:
            for i, key in enumerate(("median", "p95", "p99"), start=2):
                ratios = [a[label][i] / b[label][i] for a, b in pairs]
                out.writerow([label, key, len(pairs), *(f"{v:.4f}" for v in
                              (min(ratios), median(ratios), max(ratios))), sum(r > 1 for r in ratios)])


def compare(builds, directory, pairs):
    directory.mkdir(parents=True)
    hashes = {name: {str(p): hashlib.sha256(p.read_bytes()).hexdigest() for p in paths}
              for name, paths in builds.items()}
    (directory / "binaries.json").write_text(json.dumps(hashes, indent=2) + "\n")
    by_build = {key: [] for key in builds}
    observed = {}
    buffer = io.StringIO()
    raw = csv.writer(buffer, delimiter="\t", lineterminator="\n")
    raw.writerow(["pair", "order", "build", "workload", "unit", "batch", "median", "p95", "p99"])
    for i in range(pairs):
        for order, name in enumerate(list(builds)[::(-1 if i % 2 else 1)], start=1):
            print(f"pair {i+1}/{pairs}  {name}", file=sys.stderr, flush=True)
            data, final = measure(*builds[name], directory=directory / f"{i+1}-{name}")
            if observed.setdefault(name, final) != final:
                raise ValueError(f"nondeterministic results for {name}")
            by_build[name].append(data)
            for label, row in data.items():
                raw.writerow([i+1, order, name, label, *row])
    verify_cells(observed["base"], observed["native"])
    first = by_build["base"][0]
    if not first or any(rows.keys() != first.keys() for runs in by_build.values() for rows in runs):
        raise ValueError("inconsistent workload sets")
    summary = csv.writer(sys.stdout, delimiter="\t", lineterminator="\n")
    summary.writerow(["workload", "unit", "batch", "base", "native", "ratio", "base_p99", "native_p99"])
    for label, (unit, batch, *_) in first.items():
        for runs in by_build.values():
            if any(data[label][:2] != (unit, batch) for data in runs):
                raise ValueError(f"inconsistent units or batch size for {label}")
        mid = [median(run[label][2] for run in runs) for runs in by_build.values()]
        tail = [median(run[label][4] for run in runs) for runs in by_build.values()]
        summary.writerow([label, unit, batch, *mid, f"{mid[0]/mid[1]:.2f}", *tail])
    (directory / "samples.tsv").write_text(buffer.getvalue())
    paired_ratios(directory, by_build)


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--base-engine", type=Path, required=True)
    cli.add_argument("--base-server", type=Path, required=True)
    cli.add_argument("--base-edge", type=Path, help="also compare acknowledged edge writes")
    cli.add_argument("--edge", type=Path, default=Path("target/release/ia2-runtime"))
    cli.add_argument("--engine", type=Path, default=Path("target/release/examples/engine_bench"))
    cli.add_argument("--server", type=Path, default=Path("target/release/server"))
    cli.add_argument("--out", type=Path, required=True, help="new folder for per-run data")
    cli.add_argument("--pairs", type=int, default=5)
    args = cli.parse_args()
    if args.pairs < 1:
        cli.error("--pairs must be positive")
    builds = {"base": [args.base_engine, args.base_server], "native": [args.engine, args.server]}
    if args.base_edge:
        builds["base"].append(args.base_edge)
        builds["native"].append(args.edge)
    compare(builds, args.out, args.pairs)

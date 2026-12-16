"""Trace the same failed ST calculation through both clocks and the edge host."""
from contextlib import closing
from hashlib import sha256
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import shutil
import subprocess
import time

from ia2_local import loopback, requests


def check(ok, detail):
    if not ok:
        raise RuntimeError(detail)


def cs(*args):
    command = ["cs", "--server", os.environ["SRV"], "--project", "native_faults", "--json"]
    return json.loads(subprocess.check_output([*command, *args], timeout=12))


def validate(trace, scenario, directory):
    bounds = scenario == "bounds"
    chart = scenario in ("action", "diagrams")
    check(trace["kind"] == ("ArrayBounds" if bounds else "DivideByZero"), trace)
    expected_range = {"value": "4", "low": "1", "high": "3"} if bounds else None
    check(trace.get("range") == expected_range, trace)
    operation = None if bounds else f"DINT#{120 if chart else 18} / DINT#0"
    check(trace.get("operation") == operation, trace)
    check(trace["instance"] == {"action": "report", "diagrams": "inspection"}.get(scenario, "line"), trace)
    check(trace["task"] == ("reporting" if chart else "sampling"), trace)
    frames = trace["frames"]
    expected = [] if bounds else [("ratio", "Ratio", 3, "/ width")]
    if scenario == "diagrams":
        expected.extend([
            ("gate", "MetricGate", "sfc", {"kind": "action", "step": "Calculate", "action_index": 0}),
            ("quality", "QualityCheck", "fbd", {"kind": "block", "block_id": "threshold"}),
            ("inspection", "Inspection", "ld", {"kind": "fb_call", "rung_id": "evaluate", "instance": "checkWindow"}),
        ])
    elif chart:
        expected.append(("summary", "Summary", "sfc", {"kind": "action", "step": "Publish", "action_index": 0}))
    else:
        expected.extend([
            ("channel", "SampleChannel", 5, "position" if bounds else "Ratio"),
            ("main", "Acquisition", 9, "channels"),
        ])
    check(len(frames) == len(expected), trace)
    for frame, (slug, pou, line, token) in zip(frames, expected):
        check((frame["path"], frame["pou"]) == (slug, pou), trace)
        lang = line if isinstance(line, str) else "st"
        source = directory / "pous" / (slug + (f".{lang}.json" if lang != "st" else ".st"))
        digest = sha256(b"\x01" + source.read_bytes()).hexdigest()
        check(frame["version"] == f'"{digest}"' and frame["language"] == lang, frame)
        if lang != "st":
            check(frame[f"{lang}_location"] == token, frame)
        else:
            text = source.read_text().splitlines()[line - 1]
            column = 1 + len(text[:text.index(token)].encode("utf-16-le")) // 2
            check((frame["line"], frame["column"]) == (line, column), (frame, line, column))


def exercise(directory):
    for name in ("bounds", "action", "diagrams", "ratio"):
        scenario = directory / "scenarios" / (name + ".toml")
        before = cs("runtime", "status")
        virtual = cs("sim", "run", "--virtual", "--watch", "reading,average", scenario)
        logical = virtual["fault_trace"]
        check(virtual["ok"] and logical["invocation"] == 2, virtual)
        check(logical["timestamp_us"] == (50000 if name in ("action", "diagrams") else 20000), virtual)
        validate(logical, name, directory)
        rows = virtual["trace"]["rows"]
        check(rows[0]["values"] == [16, 24] and len(rows) == virtual["releases"], rows)
        check(rows[-1]["timestamp_us"] < logical["timestamp_us"], rows)
        unchanged = cs("runtime", "status")
        for field in ("run_id", "last_error", "fault_trace"):
            check(before.get(field) == unchanged.get(field), unchanged)
        real = cs("sim", "run", scenario)
        actual = real["fault_trace"]
        check(real["ok"] and actual["invocation"] >= 2, real)
        check(actual["frames"] == logical["frames"], actual)
        validate(actual, name, directory)
        after = cs("runtime", "status")
        check(not after["running"] and not after["forces"] and after["fault_trace"] == actual, after)
        check(after["run_id"] != before.get("run_id"), after)
    cs("run")
    clean = cs("runtime", "status")
    check(clean["running"] and not clean.get("fault_trace") and not clean.get("last_error"), clean)
    cs("stop")


def revisions(directory):
    # Reuse one open project. Preserve the mtime and byte count on source
    # and schedule edits so a metadata-only cache would return stale code.
    def rewrite(path, text):
        stat = path.stat()
        path.write_text(text)
        os.utime(path, ns=(stat.st_atime_ns, stat.st_mtime_ns))

    tasks = directory / "tasks.toml"
    source = directory / "pous/channel.st"
    callee = directory / "pous/ratio.st"
    manifest = directory / "project.toml"
    alarms = directory / "alarms.toml"
    check(not alarms.exists(), alarms)
    originals = {p: p.read_text() for p in (tasks, source, callee, manifest)}
    scenario = (directory / "scenarios/ratio.toml").read_text()
    with closing(HTTPConnection(os.environ["IA2_ACCEPTANCE_SERVER"], timeout=5)) as client:
        request = requests(client)

        def run():
            return request("/api/sim/run", {"scenario": scenario})

        try:
            first = run()
            check(first["ok"] and first["fault_trace"]["timestamp_us"] == 20000, first)
            rewrite(tasks, originals[tasks].replace("interval_ms = 20", "interval_ms = 30"))
            changed = run()
            check(changed["ok"] and changed["fault_trace"]["timestamp_us"] == 30000, changed)
            # Move the expression without changing the length or mtime.
            rewrite(callee, originals[callee].replace(" raw /", "\nraw /"))
            moved = run()["fault_trace"]["frames"]
            prior = changed["fault_trace"]["frames"]
            check((moved[0]["line"], moved[0]["column"]) == (4, 5), moved)
            check(moved[0]["version"] != prior[0]["version"] and moved[1:] == prior[1:], moved)
            rewrite(callee, originals[callee])
            rewrite(source, originals[source].replace("10 + Ratio", "11 + Ratio"))
            edited = run()
            check(not edited["ok"] and "17" in edited["failures"][0], edited)
            rewrite(source, originals[source])
            check(run()["ok"], "restoring source did not restore behavior")
            rewrite(manifest, originals[manifest] + '\n[governance]\nwrite_mode = "allowlist"\n')
            denied = run()
            check(not denied["ok"] and "allowlist" in denied["failures"][0], denied)
            rewrite(manifest, originals[manifest])
            alarms.write_text('[[alarms]]\nid = "high"\nvariable = "reading"\n'
                              'condition = "gt"\nlimit = 15\nseverity = "warn"\nmessage = "High"\n')
            alarm = request("/api/sim/run", {
                "scenario": '[[steps]]\nexpect_alarm = { id = "high", active = true }\n'
            })
            check(alarm["ok"], alarm)
        finally:
            alarms.unlink(missing_ok=True)
            for path, original in originals.items():
                rewrite(path, original)
        check(run() == first, "the restored project must reproduce the complete virtual report")


def trace_files(directory):
    command = ["cs", "--server", os.environ["SRV"], "--project", "native_faults", "sim", "run"]
    scenario = directory / "scenarios/ratio.toml"
    source = scenario.read_bytes()
    trace = directory.parent / "retry.jsonl"
    os.link(scenario, trace)
    for options in ([], ["--virtual", "--watch", "reading"]):
        result = subprocess.run([*command, scenario, "--trace", trace, *options],
                                timeout=10, capture_output=True)
        check(result.returncode == 2 and b"overwrite the scenario" in result.stderr, result)
        check(scenario.read_bytes() == trace.read_bytes() == source, "a trace damaged the input")
    trace.unlink()
    if hasattr(os, "mkfifo"):
        os.mkfifo(trace)
        for options in ([], ["--virtual", "--watch", "reading"]):
            result = subprocess.run([*command, scenario, "--trace", trace, *options],
                                    timeout=5, capture_output=True)
            check(result.returncode == 2 and b"regular file" in result.stderr, result)
            check(trace.is_fifo(), "trace replaced a FIFO")
        trace.unlink()
    previous = b"previous run\n" * 1024
    trace.write_bytes(previous)
    rejected = subprocess.run([*command, scenario, "--trace", trace, "--program", "MissingProgram"],
                              timeout=10, capture_output=True)
    check(rejected.returncode != 0 and trace.read_bytes() == previous, rejected)
    alias = trace.with_suffix(".link")
    alias.symlink_to(trace.name)
    cs("sim", "run", scenario, "--trace", alias)
    check(alias.is_symlink(), "trace replaced a symlink")
    samples = [json.loads(row) for row in trace.read_bytes().splitlines()]
    check(samples and any("status" in s for s in samples), samples)
    cs("sim", "run", scenario, "--virtual", "--watch", "reading", "--trace", alias)
    check(alias.is_symlink() and json.loads(trace.read_bytes().splitlines()[0])["clock"] == "virtual",
          "virtual trace lost its target")


def loop_steps(home):
    # Scalar, closed-form sum, linear sweep and multi-operation sweep.
    for project, name, operand in [
        ("native_selection", "traversal", "BY SINT#0"),
        ("native_selection", "ramp_step", "BY DINT#0"),
        ("native_bulk", "zero_step", "BY DINT#0"),
        ("native_bulk", "interleave", "BY DINT#0"),
    ]:
        path = home / project
        scenario = path / "scenarios" / f"{name}.toml"
        result = json.loads(subprocess.check_output([
            "cs", "sim", "run", scenario, "--virtual", "--project-dir", path, "--json",
        ], timeout=10))
        fault = result["fault_trace"]
        check(result["ok"] and fault["kind"] == "ZeroStep" and fault.get("operation") == operand,
              (scenario, fault))


def first_scan(directory):
    # Keep the open IDE project intact. Only the private edge copy faults on scan one.
    copy = shutil.copytree(directory, directory.with_name("edge_faults"))
    main = copy / "pous/main.st"
    original = main.read_text()
    check(original.count("divisor : DINT := 3") == 1, main)
    main.write_text(original.replace("divisor : DINT := 3", "divisor : DINT := 0"))
    check(not (copy / "devices").exists(), copy)
    command = ["ia2-runtime", "--project-dir", copy, "--state-dir", copy.parent / "fault-state"]
    with loopback(command, dict(os.environ)) as addr, closing(HTTPConnection(addr, timeout=5)) as client:
        request = requests(client)
        deadline = time.monotonic() + 5
        while not (data := request("/status")).get("fault") and time.monotonic() < deadline:
            time.sleep(.01)
        trace = data["fault_trace"]
        validate(trace, "ratio", copy)
        check(trace["invocation"] == 1 and data["last_snapshot"] is None, data)
        check(request("/health")["fault"] == data["fault"], data)
        check(request("/status")["fault_trace"] == trace, data)


if __name__ == "__main__":
    home = Path.home()
    check(home.name.startswith("ia2-local-") and home == Path(os.environ["IA2_ACCEPTANCE_HOME"]), home)
    check(os.environ["SRV"].startswith("http://127.0.0.1:") and os.environ["IA2_AGENT_SESSION"], home)
    exercise(home / "native_faults")
    revisions(home / "native_faults")
    trace_files(home / "native_faults")
    loop_steps(home)
    first_scan(home / "native_faults")
    print("Fault stacks matched ST tokens, diagram actions and source versions on both clocks and the edge.")

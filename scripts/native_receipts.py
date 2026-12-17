"""Exercise real IDE and edge write routes on the private native_writes project."""

from contextlib import closing, contextmanager
from http.client import HTTPConnection
from urllib.parse import quote
import hashlib
import sys
import json
import os
import select
import shutil
import signal
import subprocess
from pathlib import Path
import time

from ia2_local import loopback, requests
from acceptance_streams import compare_streams


def check(condition, detail):
    if not condition:
        raise RuntimeError(detail)


def receipts(addr, edge, project="native_writes"):
    conn = HTTPConnection(addr, timeout=8)
    headers = {"Content-Type": "application/json", "X-IA2-Origin": "cs"}
    if not edge:
        headers["X-IA2-Project"] = project

    def request(method, path, data=None, status=200, *, run_id=None):
        body = data if isinstance(data, bytes) else json.dumps(data) if data is not None else None
        meta = {**headers, "Content-Type": "text/plain"} if isinstance(data, bytes) else headers
        if run_id is not None:
            meta = {**meta, "X-IA2-Run-Id": run_id}
        conn.request(method, path, body, meta)
        response = conn.getresponse()
        body = response.read()
        check(response.status == status, (addr, method, path, status, response.status, body[:512]))
        if status >= 400:
            return body.decode()
        return json.loads(body)

    def split_action(path, target, expected=200, body=b"{}", *, chunked=False, media="application/json"):
        # Send headers first to exercise middleware refusals as well as
        # actions that consume an optional empty object before committing.
        conn.putrequest("POST", path)
        framing = {"Transfer-Encoding": "chunked"} if chunked else {"Content-Length": str(len(body))}
        meta = {**headers, "X-IA2-Run-Id": target, "Content-Type": media, **framing}
        for key, value in meta.items():
            conn.putheader(key, value)
        conn.endheaders()
        socket = conn.sock
        check(not select.select([socket], [], [], .05)[0], f"{path} replied before request body")
        if chunked:
            body = f"{len(body):x}\r\n".encode() + body + b"\r\n0\r\n\r\n"
        conn.send(body)
        reply = conn.getresponse()
        data = reply.read()
        check(reply.status == expected, (path, reply.status, data[:150]))
        check(state()["run_id"] == current and conn.sock is socket, f"{path} lost keep-alive")

    def send(op, name, value=None, status=200):
        payload = {} if value is None else {"value": value}
        if edge:
            return request("POST", "/" + op, {"name": name, **payload}, status)
        path = "/api/runtime/" + ("variables/" if op == "write" else "forces/") + quote(name, safe="")
        if op == "unforce":
            return request("DELETE", path, None, status)
        return request("POST", path, payload, status)

    def state():
        return request("GET", "/status" if edge else "/api/runtime/status")

    def wait_for(expected):
        deadline = time.monotonic() + 4
        while True:
            status = state()
            snap = status.get("last_snapshot") if edge else request("GET", "/api/runtime/snapshot")
            if snap:
                values = {v["name"]: v["value"] for v in snap["vars"]}
                if all(values[k] == v for k, v in expected.items()):
                    return {v["name"]: v for v in snap["vars"]}
            check(time.monotonic() < deadline, (expected, snap))
            time.sleep(0.025)

    try:
        if project == "native_writes" and not edge and (Path.home() / "fixture-address").exists():
            return verify_proxy(request)
        if sys.argv[1:2] == ["--scenarios"]:
            return verify_scenarios(request, project)
        if project == "native_alarms":
            return alarm_precision(request, edge)
        if project == "native_instances":
            return verify_instances(request, send, state, wait_for, edge)
        if project == "native_tasks":
            return verify_shared_task(request, state, edge)
        if project == "native_math":
            return verify_math(request, wait_for, edge)
        if project == "native_channels":
            wait_for({"first": "2", "last": "1", "view": "2", "events": "0"})
            recovery = state()["retain"]["recovery"]
            check(recovery["admitted"] and len(recovery["restored"]) == 6
                  and len(recovery["initialized"]) == 6, recovery)
            return
        if project == "native_retain":
            return paused_checkpoint(request)
        current = state()["run_id"]
        endpoint = "/status" if edge else "/api/runtime/status"
        check(request("GET", endpoint, run_id=current)["run_id"] == current, "run changed")
        controls = "/" if edge else "/api/runtime/"
        split_action(controls + "pause", current)
        split_action(controls + "resume", current)
        request("GET", endpoint, status=400, run_id="invalid/id")
        request("GET", endpoint, status=409, run_id="previous")
        request("GET", controls + "timing", status=409, run_id="previous")
        check(request("GET", controls + "timing", run_id=current)["run_id"] == current,
              "timing belongs to another run")
        write = "/write" if edge else "/api/runtime/variables/left.Enabled"
        payload = b'{"name":"left.Enabled","value":1}' if edge else b'{"value":1}'
        split_action("/stop" if edge else "/api/stop", "previous", 409)
        split_action(write, "previous", 409, payload)
        split_action(write, "invalid/id", 400, payload, chunked=True)
        split_action(write, current, 415, payload, media="text/plain")
        print(("Edge" if edge else "IDE") + " kept one connection across split actions and refusals.")
        if edge:
            headers["X-IA2-Run-Id"] = current
        for op in ["write", "force", "unforce"]:
            error = send(op, "Narrow", None if op == "unforce" else 10, 422)
            check("instance.variable" in error, error)
        for op in ["write", "force"]:
            send(op, "left.UNKNOWN", 1, 404)
            send(op, "left.Narrow", -32769, 422)
            send(op, "left.Narrow", 65536, 422)
            send(op, "left.Enabled", 2, 422)
            send(op, "left.Fixed", 1, 422)
            send(op, "right.Gain", 0x7FC00000, 422)  # IEEE 754 NaN
        send("write", "right.Running", 1, 403)
        check(not state()["forces"], "a rejected force changed the force table")
        send("write", "LEFT.COUNT", -1)
        ack = send("write", "right.Capped", -1)
        check(ack["value"] == 3_000_000_000 - 2**32, ack)
        send("force", "left.narrow", 1)
        send("force", "LEFT.Narrow", 7)
        send("force", "LEFT.Narrow", 70000, 422)
        if edge:
            verify_panel(request, "/status")
        forces = state()["forces"]
        check(len(forces) == 1 and forces[0]["name"] == "left.Narrow", forces)
        values = wait_for({"left.Narrow": "7", "right.Narrow": "0", "left.Fixed": "5",
                  "left.Echo": "4294967295", "right.Capped": "3000000000",
                  "left.Enabled": "FALSE", "right.Gain": "0"})
        for name, display, number in [
            ("MaxExact", "9007199254740991", 9007199254740991),
            ("Outside", "9007199254740993", None),
            ("Low", "-9007199254740993", None),
            ("Flags", "16#FE0012AB", 0xFE0012AB),
            ("Sample", "-0.15625", -0.15625),
            ("Delay", "LT#1250000ns", 1250000),
            ("DayMark", "D#2024-02-29", None),
            ("LabelText", '"$52A0$6599$T"', None),
            ("Enabled", "FALSE", 0),
        ]:
            entry = values["left." + name]
            check((entry["value"], entry["numeric"]) == (display, number), entry)
        for key, access in [("Fixed", "read_only"), ("Narrow", "write"),
                            ("Running", "force_only"), ("LabelText", "read_only")]:
            check(values["left." + key]["access"] == access, (key, access, values))
        send("unforce", "Left.NARROW")
        send("unforce", "left.Narrow")
        check(not state()["forces"], "unforce left an alias behind")
        observed = state()
        frame = observed["last_snapshot"] if edge else request("GET", "/api/runtime/snapshot")
        check(frame["run_id"] == current, "snapshot identity differs from status")
        check("snapshot_dropped" in observed and observed["snapshot_dropped"] >= 0, observed)
        check(observed["max_scan_us"] >= observed["last_scan_us"] >= 0, observed)
        if edge:
            check("snapshot_dropped" in request("GET", "/health"), "missing publisher counter")
            audit = request("GET", "/audit")
            check(len(audit) == 23, ("unexpected number of audit entries", audit))
            check(all("applied" not in e for e in audit[:16]), audit[:16])
            check(audit[17]["result"] == "clamped" and audit[17]["applied"] == ack["value"],
                  audit[17])
            check("applied" not in audit[20], audit[20])
            verify_persistence(request, send, wait_for)
        else:
            verify_type_errors(request)
            # A same-size dependency edit with an unchanged mtime must
            # invalidate a cached clean result and identify the broken file.
            endpoint = "/api/check?path=probe"
            source = b"PROGRAM Probe VAR outputValue:INT; END_VAR outputValue := ReadX(2); END_PROGRAM"
            valid = b"FUNCTION ReadX:INT VAR_INPUT x:INT; END_VAR ReadX:=x; END_FUNCTION"
            dependency = Path.home() / "native_writes" / "pous" / "dep.st"
            with dependency.open("xb") as f:
                f.write(valid)
            try:
                when = dependency.stat().st_mtime_ns
                # Through an ordinary HTTP compiler worker, including the
                # transition back to a valid buffer after depth rejection.
                for depth in (55, 4096, 62):
                    nested = source.replace(b"ReadX(2)", b"ReadX(" * depth + b"2" + b")" * depth)
                    errors = request("POST", endpoint, nested)
                    if depth == 4096:
                        check(errors and errors[0]["code"] == "P9001", errors)
                    else:
                        check(not errors, errors)
                for _ in range(2):
                    check(request("POST", endpoint, source) == [], "expected a clean buffer")
                dependency.write_bytes(valid.replace(b":=x", b":=z"))
                os.utime(dependency, ns=(when, when))
                diag = request("POST", endpoint, source)
                check(diag and diag[0]["code"] == "P4007" and "dep" in diag[0]["message"], diag)
                dependency.write_bytes(valid)
                check(request("POST", endpoint, source) == [], "expected a repaired dependency")
            finally:
                dependency.unlink()
            # Preflight must not kill an already running, validated project.
            invalid = Path.home() / "native_writes" / "iomap.toml"
            with invalid.open("x") as f:
                f.write('[[mappings]]\napplication = "missing"\nvariable = "Count"\n'
                        'direction = "input"\ndevice = "absent"\nchannel = "none"\n')
            try:
                diag = request("POST", "/api/project/validate")
                check(any(d["code"] == "iomap-validate" and "missing.Count" in d["message"]
                          for d in diag), diag)
                reason = request("POST", "/api/run", {"kind": "project"}, 400)
                check("missing.Count" in reason, reason)
                check(state()["running"], "invalid replacement stopped the old run")
                wait_for({"left.Echo": "4294967295"})
            finally:
                invalid.unlink()

            # A definition in a FUNCTION does not create a scheduled tag.
            # Shared names have no bare spelling on the snapshot stream.
            alarms = invalid.with_name("alarms.toml")
            definition = ('[[alarms]]\nid="trip"\ncondition="is_true"\n'
                          'severity="info"\nmessage="trip"\nvariable="{}"\n')
            with dependency.open("xb") as f:
                f.write(valid)
            try:
                with alarms.open("x") as f:
                    f.write(definition.format("left.Running"))
                check(request("POST", "/api/project/validate") == [], "valid alarm refused")
                for name in ["Running", "right.running", "x", "left.x"]:
                    alarms.write_text(definition.format(name))
                    diag = request("POST", "/api/project/validate")
                    check(len(diag) == 1 and diag[0]["code"] == "alarms-validate", diag)
                    reason = request("POST", "/api/run", {"kind": "project"}, 400)
                    check(diag[0]["message"] in reason, (reason, diag))
                    check(state()["running"], "unobservable alarm stopped existing scan")
                    wait_for({"left.Echo": "4294967295"})
            finally:
                dependency.unlink()
                alarms.unlink()
            print("Scheduled alarms, mappings and unchanged-mtime cache invalidation passed.")
        history = "/history?vars=" if edge else "/api/runtime/history?vars="
        duplicate = request("GET", history + "left.Enabled,left.Enabled")
        check(duplicate["run_id"] == current and len(duplicate["series"]) == 1, duplicate)
        request("GET", history + "left.Enabled&run=previous", status=400)
        excess = ",".join(f"v{i}" for i in range(257))
        check("256" in request("GET", history + excess, status=400), "silent filter truncation")
        compare_streams(addr, edge, current, send)
        verify_wide_values(request, send, state, wait_for, edge)
        verify_steps(request, state, edge)
        if edge:
            request("GET", "/history/previous", status=404)
        else:
            request("POST", "/api/stop", {}, run_id=current)
            request("GET", history + "left.Enabled", status=409, run_id=current)
            prior = request("GET", history + "left.Enabled")
            check(prior["run_id"] == current and prior["series"][0]["points"], prior)
            successor = request("POST", "/api/run", {})["run_id"]
            request("GET", "/api/runtime/history/previous", status=409, run_id=current)
            present = request("GET", history + "left.Enabled", run_id=successor)
            check(present["previous_run_id"] == current and present["run_id"] == successor, present)
            archive = previous_history("runtime")
            points = prior["series"][0]["points"]
            check(archive["run_id"] == current and archive["series"][0]["points"][:len(points)] == points, archive)
        print(f"{'Edge' if edge else 'IDE'} write, force, unforce and snapshots passed.")
    finally:
        conn.close()


def ownership_screen():
    # The last two references are deliberately invalid. Keep this
    # negative screen in the private copy only.
    tags = {"source": "mühle_ος.VALUE", "spare": "mühle_οσ.value", "copy": "MÜHLE_ΟΣ.MIRRORED",
            "absent": "mühle_οσ.mirrored", "ambiguous": "value"}
    nodes = [dict(id=key, type="value", x=20, y=20 + i * 50, w=270, h=40, bind={"value": tag})
             for i, (key, tag) in enumerate(tags.items())]
    return dict(version=1, title="Instance ownership", level=2, grid=dict(w=320, h=300, snap=4),
                root=dict(id="root", type="group", children=nodes))


def verify_binding_checks(request):
    request("PUT", "/api/hmi/ownership", ownership_screen())
    issues = request("GET", "/api/hmi/ownership/check")
    check({i["node_id"] for i in issues} == {"absent", "ambiguous"}, issues)


def verify_math(request, wait_for, edge):
    """Check VM words hidden by decimal rendering and JSON nulls on both hosts."""
    if not edge:
        request("POST", "/api/run", {"kind": "project"})
    values = wait_for({"invalid": "TRUE"})
    for name, word in {
        "root": 0x7FF8000000000000, "rawRoot": 0x7FC00000,
        "peak": 0, "trough": 1 << 63, "selected": 0,
        "wave": 0xBFE837B9DDDC1EAE,
        "folded": 0x3D5E3CC3, "corrected": 0x3D5E3CC3,
    }.items():
        check(values[name]["bits"] == word, (name, hex(word), values[name]))
    for name in ("root", "rawRoot"):
        check(values[name]["numeric"] is None, values[name])
    if not edge:
        request("POST", "/api/stop", {})


def verify_shared_task(request, state, edge):
    """Compare both counters within each image, independently of HTTP poll timing."""
    base = "/" if edge else "/api/runtime/"
    if not edge:
        request("POST", "/api/run", {"kind": "project"})
    request("POST", base + "inject-scan-stall", {"stall_ms": 17, "scans": 1})
    frames, saves = set(), set()
    deadline = time.monotonic() + 5
    while len(frames) < 6 or len(saves) < 10:
        status = state()
        check(time.monotonic() < deadline and not status["watchdog_tripped"], status)
        if status["scan_overruns"] >= 2:
            snap = status.get("last_snapshot") if edge else request("GET", base + "snapshot")
            if snap:
                values = {v["name"]: v["bits"] for v in snap["vars"]}
                check(values["source.frames"] == values["encoder.frames"], snap)
                frames.add(snap["scan_count"])
            if status["retain"]["persistence"]["last_durable"]:
                saved = request("GET", base + "retain/checkpoint")["state"]
                words = saved["vars"]
                check(words["source.frames"]["bits"] == words["encoder.frames"]["bits"], saved)
                saves.add(saved["scan_count"])
        time.sleep(.01)
    if not edge:
        request("POST", "/api/stop", {})
    print(f"Same-task counters agree in {len(frames)} snapshots and {len(saves)} checkpoints after a stall.")


def verify_instances(request, send, state, wait_for, edge):
    first, second = "MÜHLE_ΟΣ.value", "mühle_οσ.Value"
    if not edge:
        # A qualified expectation may not fall back to another unit's
        # uniquely named variable, even with a matching value.
        trial = Path.home() / "wrong-owner.toml"
        trial.write_text('[[steps]]\nexpect = { var = "mühle_οσ.mirrored", op = "eq", value = 11 }\n')
        cmd = ["cs", "--server", os.environ["SRV"], "--project", "native_instances", "sim", "run", trial]
        result = subprocess.run(cmd, capture_output=True, text=True, timeout=12)
        check(result.returncode == 1 and "missing from snapshot" in result.stderr, result)
        doc = request("POST", "/api/hmi/instances/generate", {})
        bindings = {v for node in doc["root"]["children"] for v in node.get("bind", {}).values()
                    if isinstance(v, str)}
        check({first, second, "Mirrored"} <= bindings and not {"Value", "value"} & bindings, bindings)
        check(not request("GET", "/api/hmi/instances/check"), "generated bindings disagree with check")
        verify_binding_checks(request)
        request("POST", "/api/run", {"kind": "project"})
    send("write", "MÜHLE_ΟΣ.VALUE", 120)
    tags = wait_for({first: "17", second: "0", "Mirrored": "17"})
    check([tags[k]["access"] for k in [first, second]] == ["write", "force_only"], tags)
    snap = state()["last_snapshot"] if edge else request("GET", "/api/runtime/snapshot")
    check(snap["instances"] == [{"instance": "MÜHLE_ΟΣ", "count": 2},
                                {"instance": "mühle_οσ", "count": 2}], snap)
    send("write", "mühle_ος.value", 11)
    send("write", second, 9, 403)
    send("write", "value", 5, 422)
    wait_for({first: "11", second: "0", "Mirrored": "11"})
    send("force", "MÜHLE_ΟΣ.Value", 7)
    wait_for({first: "7", second: "0", "Mirrored": "7"})
    check(state()["forces"] == [{"name": first, "value": 7}], state()["forces"])
    send("unforce", "mühle_ος.value")
    check(not state()["forces"], state()["forces"])
    deadline = time.monotonic() + 4
    while True:
        p = state()["retain"]["persistence"]
        if p["last_durable"]:
            saved = request("GET", "/retain/checkpoint" if edge else "/api/runtime/retain/checkpoint")
            values = {k: v["bits"] for k, v in saved["state"]["vars"].items()}
            if values == {"mühle_ος.value": "7", "mühle_οσ.value": "0"}:
                check(hashlib.sha256(saved["checkpoint_json"].encode()).hexdigest()
                      == saved["receipt"]["sha256"], saved)
                break
        check(time.monotonic() < deadline, p)
        time.sleep(.025)
    if not edge:
        request("POST", "/api/stop", {})
    print(f"{'Edge' if edge else 'IDE'} distinct instances, rule, force, and checkpoint keys passed.")


def alarm_precision(request, edge):
    prefix = "" if edge else "/api/runtime"
    if not edge:
        config = request("GET", "/api/alarms")
        limits = {d["id"]: d["limit"] for d in config["alarms"]}
        check(limits["rollover"] == "18446744073709551615", limits)
        check(limits["high_inclusive"] == "9007199254740993", limits)
        # This threshold used to shift by one binary64 unit when parsed
        # through the IDE. Restore the original definitions before edge use.
        edited = {**config, "alarms": [{**config["alarms"][0], "limit": -1.1496961866089125e-5}]}
        request("PUT", "/api/alarms", edited)
        check(request("GET", "/api/alarms") == edited, "real threshold changed on round trip")
        request("PUT", "/api/alarms", config)
        check(request("GET", "/api/alarms") == config, "integer threshold changed on round trip")

    def states():
        return {v["id"]: v for v in request("GET", prefix + "/alarms")}

    deadline = time.monotonic() + 4
    while True:
        latest = states()
        if all(latest.get(k, {}).get("count", 0) > 0
               for k in ("high", "low", "rollover", "high_inclusive")):
            break
        check(time.monotonic() < deadline, ("missed adjacent threshold", latest))
        time.sleep(.03)
    events = request("GET", prefix + "/alarms-journal")
    for name, value in [("high", "9007199254740993"), ("low", "-9007199254740993"),
                        ("rollover", "18446744073709551615")]:
        check(latest[name]["value_at_raise"] == value, latest[name])
        check(any(e["id"] == name and e["event"] == "raised" and e["value"] == value
                  for e in events), events)
    if not edge:
        check(any(e["id"] == "rollover" and e["event"] == "returned"
                  and e["value"] == "18446744073709551614" for e in events), events)
    for name in ("empty", "high"):
        for _ in range(2):
            acknowledged = request("POST", f"{prefix}/alarms/{name}/ack", {})
            check(acknowledged["acked"], acknowledged)
    events = request("GET", prefix + "/alarms-journal")
    acked = [e["id"] for e in events if e["event"] == "acked"]
    check(acked == ["high"], ("unexpected acknowledgement events", events))
    print(("Edge" if edge else "IDE") + " exact thresholds, acknowledgements and journal passed.")


def verify_wide_values(request, send, state, wait_for, edge):
    full = "ULINT#18446744073709551615"
    neg = "LINT#-9223372036854775808"
    forced = "ULINT#9007199254740993"
    for var, invalid in [
        ("Outside", "ULINT#18446744073709551616"), ("Outside", "ULINT#-1"),
        ("Outside", 9007199254740993), ("Outside", "9007199254740993"),
        ("Outside", "LWORD#1"), ("Low", "LINT#-9223372036854775809"),
        ("Sample", "LREAL#1e309"), ("Sample", "LREAL#NaN"), ("Sample", "REAL#2.5"),
        ("Sample", "LREAL#1.0+1.0"), ("DayMark", "DATE#2023-02-29"),
        ("DayTime", "TOD#23:59:1ms"), ("Delay", "LT#0.1ns"),
        ("Low", "LINT#16#-7"), ("WideFlags", "LWORD#16#+7"),
        ("Low", "LINT#1_6#10"), ("Sample", "LREAL#.5"),
        ("Sample", "LREAL#1."), ("Sample", "LREAL#-1.e-3"),
    ]:
        send("write", "right." + var, invalid, 422)
    send("force", "right.Low", "LINT#8#-0", 422)
    send("force", "right.Outside", "ULINT#2#+1", 422)
    send("force", "right.Outside", neg, 422)
    send("write", "right.NoFloat", "LREAL#1", 403)
    for bits in (0x7f800000, -0x800000, 0x7fc00000):
        send("write", "right.RealLimit", bits, 403)
    check(not state()["forces"], "invalid literal changed force state")
    wait_for({"right.Outside": "9007199254740993", "right.Low": "-9007199254740993",
              "right.Sample": "-0.15625", "right.Delay": "LT#1250000ns"})
    expected = {}
    for name, literal, applied, display in [
        ("Outside", full, full, "18446744073709551615"),
        ("Low", neg, neg, "-9223372036854775808"),
        ("Sample", "LREAL#1.0000000000000002", "LREAL#1.0000000000000002", "1.0000000000000002"),
        ("WideFlags", "LWORD#16#8000_0000_0000_0001", "LWORD#16#8000000000000001", "16#8000000000000001"),
        ("DayMark", "DATE#2200-12-31", "D#2200-12-31", "D#2200-12-31"),
        ("ClockMark", "DT#1969-12-31-23:59:59.999", "DT#1969-12-31-23:59:59.999", "DT#1969-12-31-23:59:59.999"),
        ("DayTime", "TOD#23:59:59.9", "TOD#23:59:59.900", "TOD#23:59:59.900"),
        ("Delay", "LTIME#-9223372036854775808ns", "LT#-9223372036854775808ns", "LT#-9223372036854775808ns"),
        ("SignedPoint", neg, "LINT#-9007199254740995", "-9007199254740995"),
        ("ExactCeiling", full, "ULINT#9007199254740995", "9007199254740995"),
        ("LotId", full, "ULINT#18446744073709551614", "18446744073709551614"),
        ("FloatLimit", "LREAL#1", "LREAL#9007199254740994.0", "9007199254740994"),
        ("Guarded", forced, "ULINT#9007199254740992", "9007199254740992"),
    ]:
        ack = send("write", "right." + name, literal)
        check(ack["value"] == applied, (literal, ack))
        expected["right." + name] = display
    values = wait_for(expected)
    check(values["right.Outside"]["bits"] == 2**64 - 1, "lost a ULINT bit")
    check(values["right.Sample"]["bits"] == 0x3FF0000000000001, "rounded a LREAL through REAL")
    check(send("force", "right.Outside", forced)["value"] == forced, "force echo")
    check(state()["forces"] == [{"name": "right.Outside", "value": forced}], state()["forces"])
    wait_for({"right.Outside": "9007199254740993"})
    send("unforce", "right.Outside")
    if edge:
        history = request("GET", "/audit")
        hit = history[-3]
        check(hit["result"] == "clamped" and hit["requested"] == forced and
              hit["applied"] == "ULINT#9007199254740992", hit)
        check(history[-2]["applied"] == forced and history[-2]["result"] == "ok", history[-2])
    print("Exact typed literals, precision limits, calendar, governance, force and readback passed.")


def verify_type_errors(request):
    """Reject invalid input via the IDE's buffer check, including specialized calls."""
    def reject(source, code):
        errors = request("POST", "/api/check?path=probe", source.encode())
        check(any(d["code"] == code for d in errors), (code, errors, source))

    # Comparing an external declaration used to enter the function whose
    # own signature was still being checked and abort the entire IDE.
    declaration = ("VAR_GLOBAL grid:ARRAY[1..5] OF DINT; END_VAR "
                   "FUNCTION Width:DINT VAR_EXTERNAL grid:ARRAY[1..Width()] OF DINT; END_VAR "
                   "Width:=5; END_FUNCTION PROGRAM Probe VAR n:DINT; END_VAR n:=Width(); END_PROGRAM")
    reject(declaration, "P4102")
    corrected = declaration.replace("1..Width()", "1..(2+3)")
    check(not request("POST", "/api/check?path=probe", corrected.encode()), "failed to recover after invalid bound")

    # An external binding occupies a name in each block's scope, even
    # though all instances refer to the same underlying global cells.
    names = ", ".join(f"sensor{i}" for i in range(128))
    bank = (f"VAR_GLOBAL {names}:BOOL; END_VAR "
            f"FUNCTION_BLOCK Link VAR_EXTERNAL {names}:BOOL; END_VAR END_FUNCTION_BLOCK "
            "PROGRAM Probe VAR links:ARRAY[1..4096] OF Link; END_VAR END_PROGRAM")
    reject(bank, "P9001")
    check(not request("POST", "/api/check?path=probe", bank.replace("4096", "16").encode()),
          "failed to recover after excessive field expansion")

    # Repeated scalar literals fit beside a large table. A larger table
    # must still hit the physical image limit even with shared constants.
    assignments = "".join(f"data[{i % 1024 + 1}] := 42;\n" for i in range(2500))
    table = ("PROGRAM Probe VAR data:ARRAY[1..64000] OF DINT; result:DINT; END_VAR "
             + assignments + "result:=data[8]; END_PROGRAM")
    check(not request("POST", "/api/check?path=probe", table.encode()),
          "repeated literals consumed the remaining cells")
    reject(table.replace("64000", "65535"), "P9001")

    for declaration, body, actual, code in [
        ("CONSTANT", "inputVal := 3;", "INT(0..20)", "P4103"),
        ("", "", "INT(0..21)", "P4101"),
    ]:
        reject(f"FUNCTION UpdateVal:INT VAR_IN_OUT {declaration} inputVal:INT(0..20); "
               f"END_VAR {body} UpdateVal:=inputVal; END_FUNCTION "
               f"PROGRAM Probe VAR localVal:{actual}; result:INT; END_VAR "
               "result:=UpdateVal(localVal); END_PROGRAM", code)

    for bounds, elem, actual, code in [
        ("*", "INT", "ARRAY[1..3] OF DINT", "P4101"),
        ("*,*", "INT", "ARRAY[1..3] OF INT", "P4101"),
        ("*,0..1", "INT", "ARRAY[1..2,0..1] OF INT", "P0002"),
        ("1..2", "INT", "ARRAY[0..1] OF INT", "P4101"),
    ]:
        reject(f"FUNCTION Inspect:DINT VAR_IN_OUT items:ARRAY[{bounds}] OF {elem}; "
               "END_VAR Inspect:=LOWER_BOUND(items,1); END_FUNCTION "
               f"PROGRAM Probe VAR values:{actual}; result:DINT; END_VAR "
               "result:=Inspect(values); END_PROGRAM", code)

    for decl, expr, body, code in [
        ("INT", "items[i]", "v:=5;", "P4103"),
        ("INT", "items[i] + 1", "", "P4103"),
        ("DINT", "items[i]", "", "P4101"),
        ("INT", "items[i]", "LoopRef:=LoopRef(items[i]);", "P4104"),
    ]:
        reject(f"VAR_GLOBAL items:ARRAY[0..1] OF INT; i:INT; END_VAR "
               f"FUNCTION LoopRef:INT VAR_IN_OUT CONSTANT v:{decl}; END_VAR "
               f"{body} LoopRef:=1; END_FUNCTION "
               f"PROGRAM Probe VAR result:INT; END_VAR result:=LoopRef({expr}); END_PROGRAM", code)
    reject("FUNCTION Mark:INT VAR_IN_OUT v:WSTRING[8]; END_VAR Mark:=LEN(v); END_FUNCTION "
           "PROGRAM Probe VAR idx:INT; a:ARRAY[0..1] OF WSTRING[5]; x:INT; END_VAR "
           "x:=Mark(a[idx]); END_PROGRAM", "P4101")
    reject("FUNCTION Mark:INT VAR_IN_OUT v:INT; END_VAR Mark:=v; END_FUNCTION "
           "PROGRAM Probe VAR idx:INT; a:ARRAY[0..1] OF CTU; x:INT; END_VAR "
           "x:=Mark(a[idx].CV); END_PROGRAM", "P4103")
    typedef = "TYPE Pair:STRUCT n:INT; END_STRUCT; Alt:STRUCT n:INT; END_STRUCT; END_TYPE "
    reject(typedef + "FUNCTION Edit:INT VAR_IN_OUT CONSTANT a:ARRAY[*] OF Pair; END_VAR "
           "a[LOWER_BOUND(a,1)].n:=9; Edit:=1; END_FUNCTION "
           "PROGRAM Probe VAR v:ARRAY[1..2] OF Pair; x:INT; END_VAR x:=Edit(v); END_PROGRAM",
           "P4103")
    reject(typedef + "PROGRAM Probe VAR a:Pair; b:Alt; END_VAR a:=b; END_PROGRAM", "P4100")
    reject("TYPE Labelled:STRUCT label:WSTRING[5]; END_STRUCT; END_TYPE "
           'PROGRAM Probe VAR_TEMP scratch:Labelled := (label:="123456"); END_VAR END_PROGRAM',
           "P4102")
    reject("FUNCTION Edit:INT VAR_IN_OUT rows:ARRAY[*] OF STRING[5]; END_VAR "
           "Edit:=LEN(rows[LOWER_BOUND(rows,1)]); END_FUNCTION "
           "PROGRAM Probe VAR v:ARRAY[1..2] OF STRING[4]; x:INT; END_VAR x:=Edit(v); END_PROGRAM",
           "P4101")
    for declaration, body, code in [
        ("a:ARRAY[*] OF DINT;", "", "P4100"),
        ("a:ARRAY[1..2] OF TON;", "a[3](IN:=TRUE);", "P4102"),
        ("a:ARRAY[1..2] OF TON; i:INT;", "a[i].Q:=TRUE;", "P4103"),
        ("a:ARRAY[1..2] OF TON;", "a[1]:=a[2];", "P4100"),
        ("a:ARRAY[1..2] OF TON;", "a[2](Q:=TRUE);", "P4101"),
        ("a:ARRAY[1..2] OF TON:=[(IN:=FALSE)];", "", "P9999"),
        ("a:ARRAY[1..2] OF STRING[2]:=[2('long')];", "", "P4102"),
        ("a:ARRAY[1..2] OF STRING[2]; b:ARRAY[1..2] OF STRING[4];", "a:=b;", "P4100"),
        ("a:ARRAY[1..2] OF STRING[2]; b:ARRAY[1..2] OF WSTRING[2];", "a:=b;", "P4100"),
        ("a:ARRAY[1..64] OF STRING[65535];", "", "P9001"),
        ("a:ARRAY[1..2] OF DINT:=[3(4)];", "", "P4102"),
        ("a:ARRAY[1..2] OF DINT;", "a[3]:=1;", "P4102"),
        ("a:ARRAY[1..2] OF DINT;", "a[1]:=UPPER_BOUND(a,2);", "P4100"),
    ]:
        reject(f"PROGRAM Probe VAR {declaration} END_VAR {body} END_PROGRAM", code)
    for arms in ["-3..1: v:=1; 0: v:=2;", "1..-1: v:=3;", "2..5: v:=1; -5..2: v:=3;"]:
        reject(f"PROGRAM Probe VAR v:DINT; END_VAR CASE v OF {arms} END_CASE; END_PROGRAM",
               "P4051")
    print("Rejected invalid references, shapes, CASE labels and writes to read-only fields.")


def verify_steps(request, state, edge):
    base = "/" if edge else "/api/runtime/"

    def timing(ticks):
        status = state()
        report = request("GET", base + "timing", run_id=status["run_id"])
        units = report["instances"]
        check(report["window"] == 1024 and report["run_id"] == status["run_id"], report)
        check([(u["instance"], u["task"], u["period_ms"], u["priority"]) for u in units] ==
              [("left", "cycle", 10, 1), ("right", "slow", 200, 2)], report)
        check(tuple(u["completed"] for u in units) == ticks, (report, ticks))
        check(sum(u["deadline_misses"] for u in units) == status["scan_overruns"], report)
        for u in units:
            for field in ("duration_ns", "start_delay_ns"):
                values = u[field]
                check(values["count"] == min(u["completed"], report["window"]), u)
                check(0 <= values["min"] <= values["p50"] <= values["p95"] <=
                      values["p99"] <= values["max"], u)
                check(values["min"] <= values["last"] <= values["max"], u)
        return report

    def observed(after, enabled=None):
        deadline = time.monotonic() + 5
        while True:
            s = state()
            snap = s.get("last_snapshot") if edge else request("GET", base + "snapshot")
            if s["mode"]["kind"] == "paused" and snap and snap["timestamp_us"] > after:
                ticks = {v["name"]: v["bits"] for v in snap["vars"]}
                if enabled is None or ticks["left.Enabled"] == enabled:
                    return snap["timestamp_us"], (ticks["left.Tick"], ticks["right.Tick"])
            check(time.monotonic() < deadline, (after, s))
            time.sleep(.02)

    request("POST", base + "pause", {})
    first, _ = observed(0)
    stamp, ticks = observed(first)
    # Commands and pulse deadlines must still run without consuming a step.
    pulse = {"value": 1, "pulse_ms": 600}
    if edge:
        pulse["name"] = "left.Enabled"
    request("POST", base + ("write" if edge else "variables/left.Enabled"), pulse)
    for enabled in (1, 0):
        stamp, current = observed(stamp, enabled)
        check(current == ticks, ("pulse advanced a paused program", current, ticks))
    paused = timing(ticks)
    if not edge:
        cli = ["cs", "--server", os.environ["SRV"], "--project", "native_writes",
               "get", "runtime/timing"]
        check(json.loads(subprocess.check_output(cli, timeout=5)) == paused,
              "paused timing differs between HTTP and CLI")
    for count in (5, 1, 3):
        request("POST", base + "step", {"cycles": count})
        # Allow completion of an older in-flight frame before sampling.
        stamp, _ = observed(stamp)
        stamp, advanced = observed(stamp)
        check(advanced == tuple(v + count for v in ticks), (count, ticks, advanced))
        timing(advanced)
        ticks = advanced
    request("POST", base + "resume", {})
    print("10 ms and 200 ms program counters and timing windows agree after 5, 1 and 3 debug steps.")


def resized_channels(home):
    # Insert a row and column before every saved station. Raw offsets
    # now select different cells. Coordinates must keep their identities.
    project = home / "native_channels"
    checkpoint = project / "retain-state" / "retain.json"
    expected = {f"main.stations[{r},{c}].pieces": 0 for r in (-1, 0) for c in (2, 3, 4)}
    expected.update({"main.stations[-1,2].pieces": 2, "main.stations[0,4].pieces": 1})

    def values(path):
        return {k: int(v["bits"]) for k, v in json.loads(path.read_bytes())["vars"].items()}

    check(values(checkpoint) == expected, values(checkpoint))
    enlarged = home / "enlarged"
    directory = home / "resized-state"
    directory.mkdir()
    shutil.copytree(project, enlarged, ignore=shutil.ignore_patterns("retain-state"))
    shutil.copyfile(checkpoint, directory / "retain.json")
    src = enlarged / "pous" / "main.st"
    original = src.read_text()
    check(original.count("[-1..0, 2..4]") == 1, "review changed station layout")
    src.write_text(original.replace("[-1..0, 2..4]", "[-2..0, 1..4]"))
    with (enlarged / "project.toml").open("a") as f:
        f.write('required = ["main.stations[-1,2].pieces", "main.stations[0,4].pieces"]\n')
    with loopback(["ia2-runtime", "--project-dir", enlarged, "--state-dir", directory],
                  dict(os.environ, IA2_PRINT_LISTEN_ADDR="1")) as edge:
        receipts(edge, True, "native_channels")
    for row in (-2, -1, 0):
        for col in range(1, 5):
            expected.setdefault(f"main.stations[{row},{col}].pieces", 0)
    actual = values(directory / "retain.json")
    check(actual == expected, actual)
    print("Edge restored six IDE station coordinates and initialized six new stations.")


def paused_checkpoint(request):
    # A paused VM can publish several checkpoints with identical generations.
    # Replace only the isolated fixture. The final save must notice the
    # external change even if a previous write of that generation succeeded.
    path = Path.home() / "native_retain" / "retain-state" / "retain.json"
    endpoint = "/api/runtime/retain"

    def until(predicate):
        deadline = time.monotonic() + 5
        while True:
            state = request("GET", endpoint)["persistence"]
            if predicate(state):
                return state
            check(time.monotonic() < deadline, state)
            time.sleep(0.025)

    request("POST", "/api/run", {"kind": "project"})
    request("POST", "/api/runtime/pause", {})
    before = until(lambda p: p["last_durable"] is not None
                   and p["last_durable"]["data_generation"] == p["data_generation"])
    saved = request("GET", endpoint + "/checkpoint")
    digest = hashlib.sha256(saved["checkpoint_json"].encode()).hexdigest()
    check(digest == saved["receipt"]["sha256"], saved)
    check(json.loads(saved["checkpoint_json"]) == saved["state"], saved)
    check(path.is_file() and not path.is_symlink(), path)
    replacement = path.with_name("replacement.json")
    with replacement.open("xb") as f:
        f.write(b"external change")
    os.replace(replacement, path)
    until(lambda p: p["last_error"] and "changed outside" in p["last_error"])
    request("POST", "/api/stop", {})
    final = until(lambda p: p["final_save"] not in ("pending", "not_requested"))
    check(final["data_generation"] == before["data_generation"], (before, final))
    check(final["final_save"] == "failed" and "changed outside" in final["last_error"], final)
    deadline = time.monotonic() + 5
    while True:
        status = request("GET", "/api/runtime/status")
        teardown = status["teardown"]
        if not teardown["pending"]:
            break
        check(time.monotonic() < deadline, status)
        time.sleep(0.025)
    check(teardown["error"] == status["last_error"] and "Final RETAIN checkpoint failed" in teardown["error"]
          and final["last_error"] in teardown["error"], status)
    check(path.read_bytes() == b"external change", "overwrote a foreign checkpoint")
    print("Paused checkpoint, receipt digest and a rejected final save passed.")
    verify_recovery_refusals(saved["state"])


def verify_recovery_refusals(state):
    home = Path.home()
    selected = "main.left.parts.count"
    layout = state["vars"][selected]["layout"]
    key = json.dumps(selected) + ":"
    current = json.dumps(state).replace(key, key + json.dumps(state["vars"][selected]) + ", " + key, 1)
    legacy = '{"schema":2,"vars":{"counter":9,"counter":10}}'
    for version, raw, kind, source in [
        (3, current.encode(), "corrupt", selected),
        (2, legacy.encode(), "legacy_unverified", "counter"),
    ]:
        directory = home / f"recovery-{version}"
        directory.mkdir()
        path = directory / "retain.json"
        path.write_bytes(raw)
        cmd = ["ia2-runtime", "--project-dir", home / "native_retain", "--state-dir", directory]
        with loopback(cmd, os.environ) as addr:
            conn = HTTPConnection(addr, timeout=6)
            try:
                deadline = time.monotonic() + 6
                while True:
                    conn.request("GET", "/status")
                    response = conn.getresponse()
                    observed = json.loads(response.read())
                    check(response.status == 200 and observed["scan_count"] == 0, observed)
                    rec = observed["retain"]["recovery"]
                    if rec["kind"] != "pending" and observed.get("fault"):
                        break
                    check(time.monotonic() < deadline, observed)
                    time.sleep(0.025)
                check(rec["kind"] == kind and not rec["admitted"] and not rec["writes_enabled"], rec)
                check(not rec["restored"] and not observed["last_snapshot"], observed)
                check(Path(rec["archive_path"]).read_bytes() == raw, rec)
                sha = hashlib.sha256(raw).hexdigest()
                request = {
                    "action": "migrate", "expected_source_sha256": sha,
                    "attested_source_identity": state["identity"],
                    "rules": [{"from": source, "to": selected,
                               "source_layout": layout, "conversion": "exact"}],
                }
                conn.request("POST", "/retain/resolve", json.dumps(request),
                             {"Content-Type": "application/json", "X-IA2-Origin": "cs"})
                response = conn.getresponse()
                body = response.read().decode()
                check(response.status == 409 and "duplicate RETAIN" in body, (response.status, body))
            finally:
                conn.close()
        check(path.read_bytes() == raw, path)
    print("Duplicate checkpoint keys refused on recovery and explicit migration. Originals intact.")


def verify_sample_window(command, path, request, *, expire):
    """Pause only our scenario client. The private server keeps publishing."""
    trace = path.with_suffix(".expired.jsonl" if expire else ".buffered.jsonl")
    trace.unlink(missing_ok=True)
    latest = "/api/runtime/snapshot"
    path.write_text("""[[steps]]
expect_never = { var = "left.Enabled", op = "is_true", during_ms = 1300 }
""")
    with subprocess.Popen([*command, "--trace", trace], stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE, text=True) as observer:
        try:
            deadline = time.monotonic() + 4
            while not (trace.exists() and b"\n" in trace.read_bytes()):
                check(observer.poll() is None and time.monotonic() < deadline, "no trace sample")
                time.sleep(0.01)
            observer.send_signal(signal.SIGSTOP)
            try:
                sample = json.loads(trace.read_bytes().split(b"\n")[-2])["snapshot"]
                run_id, start = sample["run_id"], sample["sequence"]
                # One more reply may already be in the client's socket.
                target = start + (11 if expire else 3)
                frame = request("GET", latest + f"?after={target-1}&wait_ms=3000", run_id=run_id)
                check(frame and frame["sequence"] >= target, "no sample progress")
                route = latest + f"?after={start}"
                newest = request("GET", route, run_id=run_id)
                following = request("GET", route + "&next=true", run_id=run_id)
                check(newest["sequence"] >= target, newest["sequence"])
                seq = following["sequence"]
                check(seq > start + 2 if expire else seq == start + 1, (start, seq))
            finally:
                observer.send_signal(signal.SIGCONT)
            _, error = observer.communicate(timeout=5)
            if expire:
                check(observer.returncode == 1 and "missing sample" in error, error)
            else:
                check(observer.returncode == 0, error)
                frames = [json.loads(line)["snapshot"] for line in trace.read_bytes().splitlines()]
                check(following in frames, "replayed sample differs from trace")
                check(all(a["sequence"] + 1 == b["sequence"] for a, b in zip(frames, frames[1:])),
                      "incomplete sample window")
            check(not request("GET", "/api/runtime/status")["running"], "observer leaked run")
            print("Paused observer rejected a gap." if expire else "Paused observer caught up in order.")
        finally:
            if observer.poll() is None:
                observer.kill()


def replace_with_pending_read(request, project, previous):
    """A read waiting for the impossible must wake at handover, before timeout."""
    latest = "/api/runtime/snapshot"
    request("GET", latest + "?after=1", status=400)
    request("GET", latest + "?next=true", status=400, run_id=previous)
    request("GET", latest + "?after=1&next=true", status=400)
    request("GET", latest + "?wait_ms=1", status=400, run_id=previous)
    request("GET", latest + "?after=1&wait_ms=5001", status=400, run_id=previous)
    first = request("GET", latest + "?after=0&wait_ms=1000", run_id=previous)
    second = request("GET", latest + f'?after={first["sequence"]}&wait_ms=2000', run_id=previous)
    check(second["sequence"] > first["sequence"], (first["sequence"], second["sequence"]))
    future = latest + "?after=18446744073709551615"
    check(request("GET", future + "&wait_ms=15", run_id=previous) is None, "returned old frame")
    poll = HTTPConnection(os.environ["IA2_ACCEPTANCE_SERVER"], timeout=3)
    try:
        poll.request("GET", future + "&wait_ms=5000&next=true",
                     headers={"X-IA2-Project": project, "X-IA2-Run-Id": previous,
                              "X-IA2-Origin": "cs"})
        successor = request("POST", "/api/run", {})["run_id"]
        request("GET", "/api/runtime/timing", status=409, run_id=previous)
        timing = request("GET", "/api/runtime/timing", run_id=successor)
        check(timing["run_id"] == successor, timing)
        response = poll.getresponse()
        detail = response.read()
        check(response.status == 409, (response.status, detail[:200]))
        return successor
    finally:
        poll.close()


def verify_layout(request, project, run_id):
    """External edits must neither rewrite a live plan nor hide behind mtimes."""
    path = Path.home() / project / "tasks.toml"
    original = path.read_bytes()

    def layout(source, names):
        status = request("GET", "/api/runtime/status", run_id=run_id)
        check(status.get("configuration_source") == source, status)
        check(status["program_instances"] == names, status)
        check(bool(status.get("configuration_error")) == (source == "unavailable"), status)

    try:
        check(original.count(b'instance = "left"') == 1, original)
        path.write_bytes(original.replace(b'instance = "left"', b'instance = "next"'))
        layout("running", ["left", "right"])
        request("POST", "/api/stop", {}, run_id=run_id)
        layout("project", ["next", "right"])
        before = path.stat()
        path.write_bytes(original)
        os.utime(path, ns=(before.st_atime_ns, before.st_mtime_ns))
        layout("project", ["left", "right"])
        path.write_bytes(b"bad = [[[")
        layout("unavailable", [])
    finally:
        path.write_bytes(original)
    layout("project", ["left", "right"])
    print("Verified live plan, stopped configuration, preserved mtime and recovery.")


def verify_scenarios(request, project):
    """A replaced test run must never write to, observe, or stop its successor."""
    path = Path.home() / (project + "-negative.toml")
    command = ["cs", "--server", os.environ["SRV"], "--project", project, "sim", "run", path]

    def refute(source, expected):
        path.write_text(source)
        result = subprocess.run(command, capture_output=True, text=True, timeout=8)
        print(project, result.returncode, result.stderr.strip()[-240:])
        check(result.returncode != 0 and expected in result.stderr, result)
        check(not request("GET", "/api/runtime/status")["running"], "scenario leaked a run")

    if project == "native_st":
        refute("""[[steps]]
expect = { var = "reading", op = "eq", value = 3 }
[[steps]]
set = { var = "index", value = 2 }
[[steps]]
wait_ms = 350
[[steps]]
expect_never = { var = "reading", op = "lt", value = 0, during_ms = 200 }
""", "ArrayBounds")
        refute("""[[steps]]
inject = { scan_stall_ms = 25 }
[[steps]]
wait_ms = 500
[[steps]]
set = { var = "index", value = 2 }
[[steps]]
expect_fault = { contains = "ArrayBounds", within_ms = 2000 }
""", "unexpected output inhibition: scan watchdog")
        return

    wide = Path.home() / project / "scenarios" / "wide.toml"
    adjustments = []
    for invocation in (
            [*command[:-1], wide],
            [*command[:-1], wide, "--virtual"],
            ["cs", "sim", "run", wide, "--virtual", "--project-dir", wide.parent.parent]):
        run = subprocess.run([*invocation, "--json"], capture_output=True, text=True, timeout=12)
        check(run.returncode == 0, run)
        adjustments.append(json.loads(run.stdout)["clamps"])
    changes, remote, local = adjustments
    check(changes == remote == local and len(changes) == 9, adjustments)
    check(changes[4] == {"step": 22, "variable": "left.LotId",
                         "requested": "18446744073709551615",
                         "applied": "ULINT#18446744073709551614"}, changes)
    check(changes[1]["applied"] == "LREAL#-2.0"
          and changes[5]["applied"] == "LINT#-9007199254740995", changes)
    print("Live, server and offline simulation agree on nine exact write clamps.")
    refute("""[[steps]]
set = { var = "right.Low", value = "LINT#16#-7" }
""", "P4102")
    refute("""[[steps]]
expect = { var = "left.Outside", op = "eq", value = 9007199254740992, within_ms = 400 }
""", "9007199254740993")
    refute("""[[steps]]
expect = { var = "left.Tick", op = "gt", within_ms = 400 }
""", "value")
    refute("""[[steps]]
expect = { var = "left.Tick", op = "gt", value = 1 }
[[steps]]
set = { var = "left.Enabled", value = true }
[[steps]]
expect = { var = "left.Enabled", op = "is_false", within_ms = 350 }
""", "last observed 1")
    verify_sample_window(command, path, request, expire=False)
    verify_sample_window(command, path, request, expire=True)
    # Variables still update after output inhibition. A valid value alone
    # must not turn an unrequested watchdog trip into a passing scenario.
    refute("""[[steps]]
inject = { scan_stall_ms = 25 }
[[steps]]
wait_ms = 500
[[steps]]
expect_never = { var = "left.Enabled", op = "is_true", during_ms = 300 }
""", "unexpected output inhibition: scan watchdog")
    retired = request("GET", "/api/runtime/status")["teardown"]
    check(not retired["pending"] and retired["watchdog_tripped"]
          and retired["latch_reason"].startswith("scan watchdog") and not retired["error"], retired)
    window = retired["timer"]["watchdog"]
    misses = window["misses"]
    check(window["period_ms"] == 10 and window["instance"] == "left"
          and len(misses) == 5 and all(m["start_delay_ns"] + m["duration_ns"] >= 10_000_000
                                       for m in misses), window)
    check(all(a["scan_count"] + 1 == b["scan_count"] for a, b in zip(misses, misses[1:])), window)
    path.write_text("""[[steps]]
expect = { var = "left.Tick", op = "gt", value = 1 }
[[steps]]
wait_ms = 2500
[[steps]]
set = { var = "left.Enabled", value = true }
[[steps]]
expect = { var = "left.Enabled", op = "is_true" }
""")
    with subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          text=True) as simulation:
        try:
            # Replace only after the first assertion. This exercises a
            # mid-scenario handover even if publication starts late.
            deadline = time.monotonic() + 4
            while True:
                left = max(0, deadline - time.monotonic())
                ready, _, _ = select.select([simulation.stderr], [], [], left)
                check(ready, "scenario did not reach the handover step")
                line = simulation.stderr.readline()
                check(line, "scenario exited before handover")
                if "✓ step 1:" in line:
                    break
            before = request("GET", "/api/runtime/status")
            check(before["running"] and before["scan_count"] > 1, before)
            previous = before["run_id"]
            successor = replace_with_pending_read(request, project, previous)
            check(previous and successor and successor != previous, (previous, successor))
            _, error = simulation.communicate(timeout=8)
            for method, url, body in [
                ("GET", "/api/runtime/status", None),
                ("GET", "/api/runtime/snapshot", None),
                ("GET", "/api/runtime/history", None),
                ("GET", "/api/runtime/alarms", None),
                ("POST", "/api/runtime/variables/left.Enabled", {"value": 1}),
                ("POST", "/api/runtime/forces/left.Enabled", {"value": 1}),
                ("POST", "/api/runtime/pause", {}),
                ("POST", "/api/runtime/inject-scan-stall", {"stall_ms": 20, "scans": 1}),
                ("POST", "/api/stop", {}),
            ]:
                request(method, url, body, 409, run_id=previous)
            deadline = time.monotonic() + 3
            while True:
                snap = request("GET", "/api/runtime/snapshot", run_id=successor)
                if snap and snap["sequence"] >= 2:
                    break
                check(time.monotonic() < deadline, snap)
                time.sleep(0.02)
            # The virtual run must finish the pulse on its own clock without
            # replacing, stopping or writing to the live successor.
            pulse = Path.home() / project / "scenarios" / "pulse.toml"
            tags = "left.Enabled,left.Running,right.Tick,left.Outside,left.FullWidth,left.LabelText"
            trial = subprocess.run([*command[:-1], pulse, "--virtual", "--watch", tags, "--json"],
                                   capture_output=True, text=True, timeout=8)
            check(trial.returncode == 0, trial)
            result = json.loads(trial.stdout)
            check(result["ok"] and result["clock"] == "virtual" and "clamps" not in result
                  and result["simulated_us"] == 800_000 and result["releases"] == 81
                  and result["invocations"] == 86 and result["completed_steps"] == 6, result)
            # Repeat offline against the same bytes, with no reachable server.
            # JSONL and HTTP must agree on every cell, including missed releases.
            output = Path.home() / "pulse.jsonl"
            local = subprocess.run(["cs", "sim", "run", pulse, "--virtual", "--json",
                                    "--project-dir", Path.home() / project, "--watch", tags,
                                    "--trace", output], env=dict(os.environ, IA2_SERVER="http://127.0.0.1:0"),
                                   capture_output=True, text=True, timeout=8)
            check(local.returncode == 0 and json.loads(local.stdout)["trace_rows"] == 81, local)
            header, *rows = map(json.loads, output.read_text().splitlines())
            check(header == {"clock": "virtual", "columns": result["trace"]["columns"]}, header)
            check(rows == result["trace"]["rows"] and len(rows) == 81, "different virtual clocks")
            for i, row in enumerate(rows):
                check(row["timestamp_us"] == i * 10000 and row["values"] == [
                    i < 80, i < 80, None if i % 20 else i // 20 + 1,
                    "ULINT#9007199254740993", "ULINT#18446744073709551615", '"$52A0$6599$T"',
                ], row)
            for watch in [["Tick"], ["left.Tick", "LEFT.TICK"], ["left.Unknown"]]:
                request("POST", "/api/sim/run", {"scenario": pulse.read_text(), "watch": watch}, 400)
            capped = request("POST", "/api/sim/run", {
                "scenario": "[[steps]]\nwait_ms=200000", "watch": tags.split(","),
            })
            check(not capped["ok"] and "65536 cells" in capped["failures"][0]
                  and len(capped["trace"]["rows"]) == 65536 // 6, capped["failures"])
            miss = request("POST", "/api/sim/run", {"scenario": """[[steps]]
expect = { var = "left.Outside", op = "eq", value = 9007199254740992, within_ms = 10 }
"""})
            check(not miss["ok"] and "9007199254740993" in miss["failures"][0], miss)
            request("POST", "/api/sim/run", {"scenario": "[[steps]]\ninject={scan_stall_ms=20}"}, 400)
            snap = request("GET", "/api/runtime/snapshot", run_id=successor)
            status = request("GET", "/api/runtime/status", run_id=successor)
            values = {v["name"]: v["value"] for v in snap["vars"]}
            print("replaced", simulation.returncode, error.strip()[-300:],
                  "successor running", status["running"], "enabled", values.get("left.Enabled"))
            check(simulation.returncode == 2 and "409" in error and "run" in error, error)
            check(status["running"] and status["run_id"] == successor and not status["forces"], status)
            check(values.get("left.Enabled") == "FALSE", values)
            verify_layout(request, project, successor)
        finally:
            if simulation.poll() is None:
                simulation.kill()
            request("POST", "/api/stop", {})


def verify_panel(request, path):
    complete = request("GET", path + "?view=full")
    check(complete["forces"] and complete["last_snapshot"], "empty full status")
    panel = request("GET", path + "?view=panel")
    check(set(panel) == set(complete) - {"last_snapshot", "forces"}, set(panel))
    check(panel["retain"] == {"attention": complete["retain"]["attention"]}, panel["retain"])
    for key in ("run_id", "project", "mode", "runtime_id", "scan_period_ms", "fault",
                "device_health", "watchdog_tripped", "latch_reason", "failsafe_status"):
        check(panel[key] == complete[key], (key, panel[key], complete[key]))
    check(panel["scan_count"] >= complete["scan_count"], "backward scan")
    request("GET", path + "?view=unknown", status=400)
    request("GET", path + "?view=panel&view=full", status=400)


def verify_proxy(request):
    base = "/api/edges/fixture/"
    home = Path.home()
    (home / "fixture.etag").write_text('"previous"')
    refused = subprocess.run(
        ["cs", "--server", os.environ["SRV"], "--project", "native_writes", "api",
         "POST", base + "attach", "--if-match", "@fixture.etag"],
        cwd=home, timeout=8, capture_output=True, text=True)
    check(refused.returncode == 2 and "412" in refused.stderr, refused)
    check(not request("GET", base + "attachment")["attached"], "changed endpoint attached")
    status = request("GET", base + "status")
    current = status["run_id"]
    check(current and current == status["last_snapshot"]["run_id"], status)
    request("GET", base + "timing", status=400, run_id="invalid/id")
    request("GET", base + "timing", status=409, run_id="previous")
    check(request("GET", base + "timing", run_id=current)["run_id"] == current, "wrong remote run")
    request("GET", base + "history", status=409, run_id="previous")
    request("GET", base + "history/previous", status=404, run_id=current)
    remote = request("GET", base + "history?vars=left.Enabled,right.Echo&step_ms=2000", run_id=current)
    check(remote["run_id"] == current and [s["name"] for s in remote["series"]] ==
          ["left.Enabled", "right.Echo"], remote)
    cli = ["cs", "--server", os.environ["SRV"], "--project", "native_writes",
           "get", "edges/fixture/timing"]
    report = json.loads(subprocess.check_output(cli, timeout=12))
    check(report["run_id"] == current and len(report["instances"]) == 2, report)
    target = "right.Outside"
    for op in ["step", "pause", "resume", "write", "force", "unforce", "alarms/enabled/ack"]:
        path = base + "runtime/" + op
        payload = {"name": target, "value": "ULINT#1"} if op in {"write", "force"} else {}
        request("POST", path, payload, 400, run_id="invalid/id")
        request("POST", path, payload, 409, run_id="previous")
    for op, n in [("write", 2**64-2), ("force", 2**63+1)]:
        cmd = ["cs", "--server", os.environ["SRV"], "--project", "native_writes",
               "runtime", op, target, str(n), "--edge", "fixture"]
        ack = json.loads(subprocess.check_output(cmd, timeout=12))
        check(ack["value"] == f"ULINT#{n}", ack)
        deadline = time.monotonic() + 3
        while True:
            observed = request("GET", base + "status")
            check(observed["run_id"] == current, observed)
            var = next(v for v in observed["last_snapshot"]["vars"] if v["name"] == target)
            if var["bits"] == n:
                break
            check(time.monotonic() < deadline, (var, ack))
            time.sleep(.03)
    verify_panel(request, base + "status")
    request("POST", base + "runtime/unforce", {"name": target}, run_id=current)
    check(not request("GET", base + "status")["forces"], "proxy unforce failed")
    print("Proxy guards and exact CLI writes passed using local curl in place of SSH.")


@contextmanager
def fixture_edge(home, address):
    edge = home / "native_writes" / "edges" / "fixture.toml"
    edge.parent.mkdir(exist_ok=True)
    destination = home / "fixture-address"
    with edge.open("x") as f:
        f.write('name="fixture"\nhost="fixture.invalid"\nruntime_port=' + address.rsplit(":", 1)[1] + "\n")
    try:
        destination.write_text(address)
        yield
    finally:
        edge.unlink()
        destination.unlink(missing_ok=True)


def previous_history(resource):
    command = ["cs", "--server", os.environ["SRV"], "--project", "native_writes",
               "get", resource + "/history/previous", "--query", "vars=left.Enabled"]
    return json.loads(subprocess.check_output(command, timeout=12))


def verify_persistence(request, send, wait_for):
    directory = Path.home() / "edge-state" / "history"

    def until(checkpoint, label):
        deadline = time.monotonic() + 6
        while not checkpoint():
            check(time.monotonic() < deadline, label)
            time.sleep(0.025)

    def latest():
        history = request("GET", "/history?vars=left.Enabled")
        points = history["series"][0]["points"]
        return points[-1]["v"] if points else None

    until(lambda: request("GET", "/health")["history_persist_dropped"] > 0, "lost row unreported")
    before = request("GET", "/status")
    check(before["history_persist_dropped"] > 0 and latest() == 0, before)
    send("write", "left.Enabled", 1)
    wait_for({"left.Enabled": "TRUE"})
    until(lambda: request("GET", "/alarms")[0]["active"], "alarm failed during disk outage")
    until(lambda: latest() == 1, "trend failed during disk outage")
    until(lambda: request("GET", "/health")["history_persist_dropped"] >= 2, "second loss unreported")
    failed = request("GET", "/health")
    check(failed["scan_count"] > before["scan_count"], failed)
    check(directory.read_text() == "occupied", "writer modified an unrelated file")
    directory.rename(directory.with_name("original-file"))
    directory.mkdir()
    send("write", "left.Enabled", 0)
    until(lambda: not request("GET", "/alarms")[0]["active"], "alarm failed to clear")
    request("POST", "/alarms/enabled/ack", {})
    check(request("GET", "/alarms")[0]["acked"], "alarm acknowledgement failed")

    def persisted():
        for f in directory.glob("history-*.jsonl"):
            for line in f.read_text().splitlines(keepends=True):
                if line.endswith("\n") and json.loads(line)["v"]["left.Enabled"] == 0:
                    return True
        return False

    until(persisted, "no new disk sample after recovery")
    after = request("GET", "/health")
    check(after["snapshot_tap"]["running"] and after["snapshot_tap"]["faults"] == 0, after)
    check(after["history_persist_dropped"] == failed["history_persist_dropped"], after)
    print("Disk failure, continued trends and alarms, then live persistence recovery passed.")


if __name__ == "__main__":
    home = Path.home()
    address = os.environ["IA2_ACCEPTANCE_SERVER"]
    check(home == Path(os.environ["IA2_ACCEPTANCE_HOME"]) and home.name.startswith("ia2-local-")
          and os.environ["SRV"] == "http://" + address and address.startswith("127.0.0.1:")
          and os.environ["IA2_AGENT_SESSION"], "requires scripts/ia2_local.py")
    if sys.argv[1:2] == ["--scenarios"]:
        receipts(address, False, sys.argv[2])
        sys.exit(0)
    if sys.argv[1:] in (["--alarms"], ["--math"], ["--tasks"]):
        project = "native_" + sys.argv[1][2:]
        receipts(address, False, project)
        with loopback(["ia2-runtime", "--project-dir", home / project,
                       "--state-dir", home / (project + "-state")], dict(os.environ, IA2_PRINT_LISTEN_ADDR="1")) as edge:
            receipts(edge, True, project)
        sys.exit(0)
    if sys.argv[1:] == ["--instances"]:
        receipts(address, False, "native_instances")
        command = ["ia2-runtime", "--project-dir", home / "native_instances",
                   "--state-dir", home / "instances-state"]
        browser = os.environ.get("IA2_ACCEPTANCE_WEB") == "1"
        if browser:
            command.extend(["--static-dir", Path("apps/web/dist").resolve(strict=True)])
        with loopback(command, dict(os.environ, IA2_PRINT_LISTEN_ADDR="1")) as edge:
            receipts(edge, True, "native_instances")
            if browser:
                subprocess.run(["node", "apps/web/scripts/check-native-instances.mjs", edge],
                               check=True, timeout=25)
        sys.exit(0)
    if sys.argv[1:] == ["--recipes"]:
        from acceptance_recipes import verify_recipes
        verify_recipes(home)
        sys.exit(0)
    if sys.argv[1:] == ["--channels"]:
        resized_channels(home)
        sys.exit(0)
    if sys.argv[1:] == ["--paused-checkpoint"]:
        receipts(address, False, "native_retain")
        sys.exit(0)
    receipts(address, False)
    env = dict(os.environ, IA2_PRINT_LISTEN_ADDR="1")
    (home / "edge-state").mkdir()
    (home / "edge-state" / "history").write_text("occupied")
    with (home / "native_writes" / "alarms.toml").open("x") as alarm:
        alarm.write('[[alarms]]\nid="enabled"\nvariable="left.Enabled"\n'
                    'condition="is_true"\nseverity="info"\nmessage="enabled"\n')
    command = ["ia2-runtime", "--project-dir", home / "native_writes",
               "--state-dir", home / "edge-state"]
    with loopback(command, env) as local:
        receipts(local, True)
        with closing(HTTPConnection(local, timeout=5)) as client:
            earlier = requests(client)("/status")["run_id"]
        if shutil.which("curl"):
            with fixture_edge(home, local):
                receipts(address, False)
                if os.environ.get("IA2_ACCEPTANCE_WEB") == "1":
                    (home / "ready").touch()
                    subprocess.run(["node", "apps/web/scripts/check-native-edge.mjs"],
                                   check=True, timeout=40)
        else:
            print("Loopback SSH proxy acceptance skipped (curl unavailable).")
    # Only the private edge image has been stopped. Simulate a segment
    # copied from a different owner followed by a torn write from this one.
    last = max((home / "edge-state" / "history").glob("history-*.jsonl"))
    row = json.loads(last.read_bytes().splitlines()[-1])
    check(row["run_id"] == earlier and row["scope"], row)
    with last.open("ab") as stream:
        stream.write(json.dumps(dict(row, scope="other", run_id="98-1-1")).encode() + b"\n")
        stream.write(json.dumps(dict(row, run_id="99-1-1")).encode())
    with loopback(command, env) as restarted, closing(HTTPConnection(restarted, timeout=5)) as client:
        read = requests(client)
        current = read("/status")["run_id"]
        check(current != earlier, "edge restart reused run ID")
        deadline = time.monotonic() + 5
        while True:
            fresh = read("/history?vars=left.Enabled")
            check(fresh["run_id"] == current and fresh["previous_run_id"] == earlier, fresh)
            if fresh["series"][0]["points"]:
                break
            check(time.monotonic() < deadline, fresh)
            time.sleep(.05)
        archive = read("/history/previous?vars=left.Enabled")
        check(archive["run_id"] == earlier and archive["series"][0]["points"], archive)
        if shutil.which("curl"):
            with fixture_edge(home, restarted):
                check(previous_history("edges/fixture") == archive, "edge proxy changed the previous run")
    print("Separate current and previous samples verified after IDE and edge restarts.")

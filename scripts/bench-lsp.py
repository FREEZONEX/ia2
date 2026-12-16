#!/usr/bin/env python3
"""Time an ST edit through the release language server's stdio transport."""
from pathlib import Path
import hashlib
import json
import subprocess
import sys
import threading
import time

from ia2_local import private_home


def workloads():
    library = {p.stem: p.read_bytes() for p in sorted(Path("library/process-control/pous").glob("*.st"))}
    caller = "PROGRAM User VAR lag : FB_LAG; END_VAR\nlag(u := @.0); END_PROGRAM"
    yield "single", {}, "main", "PROGRAM User VAR c:DINT; END_VAR c := c + @; END_PROGRAM", []
    yield "caller", library, "main", caller, []
    yield "unknown", library, "main", caller.replace("@.0", "signal@"), ["P4007"]
    for path, old, new in [
        ("fb_lag", "t_s   : REAL := 1.0;", "t_s   : REAL := @.0;"),
        ("fb_scale", "raw_max : REAL := 27648.0;", "raw_max : REAL := @.0;"),
        ("demo_main", "h_sp := 80.0,", "h_sp := @.0,"),
    ]:
        text = library[path].decode()
        if old not in text or "@" in text:
            raise ValueError(f"Review edit location in {path}")
        yield path, library, path, text.replace(old, new, 1), []
    zones = {f"zone{i}": f"""FUNCTION_BLOCK Zone{i}
VAR_INPUT Actual, Target, Band : DINT; Permissive : BOOL; END_VAR
VAR_OUTPUT Demand : BOOL; ErrorVal : DINT; END_VAR
ErrorVal := Target - Actual;
IF NOT Permissive THEN Demand := FALSE;
ELSIF ErrorVal > Band THEN Demand := TRUE;
ELSIF ErrorVal < -Band THEN Demand := FALSE;
END_IF;
END_FUNCTION_BLOCK""".encode() for i in range(1024)}
    yield "zones", zones, "main", ("PROGRAM User VAR Mixer : Zone733; END_VAR\n"
        "Mixer(Actual := 1, Target := @, Band := 5, Permissive := TRUE); END_PROGRAM"), []


def frame(data):
    if not isinstance(data, bytes):
        data = json.dumps(data, ensure_ascii=False, separators=(",", ":")).encode()
    return b"Content-Length: %d\r\n\r\n" % len(data) + data


def uri(name):
    return f"file:///{name}.st"


def measure(binary, env, sources, name, template, expected):
    def send(data):
        proc.stdin.write(frame(data))
        proc.stdin.flush()

    def receive():
        header = proc.stdout.readline()
        if not header.startswith(b"Content-Length: ") or proc.stdout.readline() != b"\r\n":
            raise RuntimeError(f"Invalid language service frame {header[:120]!r}")
        return proc.stdout.read(int(header.split(b":")[1]))

    proc = subprocess.Popen([binary, "--project-input"], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    timeout = threading.Timer(60, proc.kill)
    timeout.start()
    try:
        start = time.perf_counter_ns()
        send([[uri(p), '"' + hashlib.sha256(text).hexdigest() + '"'] for p, text in sources.items()])
        for data in sources.values():
            send(data)
        send(dict(jsonrpc="2.0", method="initialize", id=1, params=dict(capabilities={})))
        if json.loads(receive())["result"]["capabilities"]["positionEncoding"] != "utf-16":
            raise RuntimeError("Expected UTF-16 positions")
        send(dict(jsonrpc="2.0", method="initialized", params={}))
        elapsed = []
        for version in range(1, 413):
            doc = dict(uri=uri(name), version=version)
            text = template.replace("@", str(version))
            params = dict(textDocument=doc)
            if version == 1:
                doc.update(languageId="st", text=text)
            else:
                params["contentChanges"] = [dict(text=text)]
            method = "textDocument/didOpen" if version == 1 else "textDocument/didChange"
            request = frame(dict(jsonrpc="2.0", method=method, params=params))
            before = time.perf_counter_ns()
            proc.stdin.write(request)
            proc.stdin.flush()
            reply = receive()
            end = time.perf_counter_ns()
            response = json.loads(reply)
            result = response["params"]
            if (response["method"] != "textDocument/publishDiagnostics" or result["version"] != version
                    or result["uri"] != doc["uri"] or [d["code"] for d in result["diagnostics"]] != expected):
                raise RuntimeError(reply[:600])
            if version == 1:
                first = end - start
            if version > 11:
                elapsed.append(end - before)
        send(dict(jsonrpc="2.0", method="shutdown", id=2))
        if json.loads(receive())["id"] != 2:
            raise RuntimeError("Missing shutdown reply")
        send(dict(jsonrpc="2.0", method="exit"))
        if proc.wait(timeout=5):
            raise RuntimeError("Language service failed")
        elapsed.sort()
        return [first, elapsed[200], elapsed[380], elapsed[396]]
    finally:
        timeout.cancel()
        if proc.poll() is None:
            proc.kill()
        proc.wait()
        proc.stdin.close()
        proc.stdout.close()


if __name__ == "__main__":
    launcher = Path(sys.argv[1] if len(sys.argv) > 1 else "target/release/lsp-launcher").resolve()
    with private_home() as (_, environment):
        print("workload\tsaved\topen_us\tmedian_us\tp95_us\tp99_us")
        for label, sources, name, template, expected in workloads():
            timings = measure(launcher, environment, sources, name, template, expected)
            print(label, len(sources), *(f"{t / 1000:.2f}" for t in timings), sep="\t")

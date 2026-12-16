"""Use an IDE checkpoint in a changed edge layout with the same project identity."""
from contextlib import closing
from http.client import HTTPConnection
import json
import os
import shutil
import struct
import subprocess
import time

from ia2_local import loopback, requests


def expected_recipe(prefix, *, point=None, enlarged=False):
    updated = point is not None
    offset = -0.0625 if updated else 0.125
    values = {
        "trim.serial": (2**64 - 2 if updated else 9, "ULINT"),
        "trim.enabled": (int(updated), "BOOL"),
        "trim.offset": (int.from_bytes(struct.pack("<d", offset), "little"), "LREAL"),
        "points[-2]": (4, "INT"),
        "points[-1]": (point if updated else 5, "INT"),
        "points[0]": (6, "INT"),
    }
    if enlarged:
        values["points[-3]"] = (3, "INT")
    return {f"{prefix}.{path}": (str(n % 2**64), ty) for path, (n, ty) in values.items()}


def checkpoint(raw, expected):
    content = json.loads(raw)
    actual = {k: (v["bits"], v["layout"]["type_name"]) for k, v in content["vars"].items()}
    if actual != expected or content["schema"] != 3:
        raise RuntimeError(("layout or raw word mismatch", set(expected.items()) ^ set(actual.items())))


def verify_recipes(home):
    project = home / "native_recipes"
    target = home / "expanded-recipes"
    state = home / "recipe-state"
    state.mkdir()
    path = state / "retain.json"
    shutil.copytree(project, target, ignore=shutil.ignore_patterns("retain-state"))
    shutil.copyfile(project / "retain-state/retain.json", path)
    edits = {(-1, 2): -321, (0, 4): 1234}

    def bank(enlarged):
        cells = expected_recipe("main.book.previous", point=1234, enlarged=enlarged)
        for r in range(-2 if enlarged else -1, 1):
            for c in range(1 if enlarged else 2, 5):
                cells.update(expected_recipe(f"main.bank[{r},{c}]", point=edits.get((r, c)), enlarged=enlarged))
        return cells

    old, new = bank(False), bank(True)
    checkpoint(path.read_bytes(), old)
    # Move the record, change both strides, reorder fields and insert a
    # new leading point. No old raw offset identifies the same layout.
    main = target / "pous/main.st"
    st = main.read_text().replace("[-1..0, 2..4]", "[-2..0, 1..4]").replace(
        "trim : Calibration;\n        points : ARRAY[-2..0] OF INT := [4, 5, 6];",
        "points : ARRAY[-3..0] OF INT := [3, 4, 5, 6];\n        trim : Calibration;")
    main.write_text(st)
    manifest = target / "project.toml"
    with manifest.open("a") as f:
        f.write('required = ["MAIN.BANK[-1,2].Trim.Serial", "main.book.previous.points[-1]"]\n')
    command = ["ia2-runtime", "--project-dir", target, "--state-dir", state]
    env = dict(os.environ, IA2_PRINT_LISTEN_ADDR="1")

    def observe(admit):
        with loopback(command, env) as addr, closing(HTTPConnection(addr, timeout=5)) as client:
            request = requests(client)
            deadline = time.monotonic() + 5
            while time.monotonic() < deadline:
                status = request("/status")
                recovery = status["retain"]["recovery"]
                if recovery["kind"] == "pending":
                    time.sleep(.02)
                    continue
                if recovery["admitted"] is not admit:
                    raise RuntimeError(recovery)
                if not admit:
                    if recovery["kind"] != "layout_mismatch" or status["scan_count"] != 0:
                        raise RuntimeError(status)
                    return
                sample = status["last_snapshot"]
                if sample:
                    actual = {v["name"]: v["bits"] for v in sample["vars"]}
                    for key, value in {"firstPoint": 2**64 - 321, "lastPoint": 1234,
                                       "remembered": 1234, "number": 2**64 - 2, "active": 1}.items():
                        if actual.get(key) != value:
                            raise RuntimeError((key, actual))
                    if (set(recovery["restored"]) != old.keys()
                            or set(recovery["initialized"]) != new.keys() - old.keys()):
                        raise RuntimeError(recovery)
                    return
                time.sleep(.02)
        raise RuntimeError("no recipe recovery conclusion")

    observe(True)
    raw = path.read_bytes()
    checkpoint(raw, new)
    main.write_text(st.replace("offset : LREAL", "offset : REAL").replace("LREAL#", "REAL#"))
    observe(False)
    if path.read_bytes() != raw:
        raise RuntimeError("a leaf layout change replaced the checkpoint")
    # Mixed shapes must not partly succeed or leak an internal buffer handle.
    main.write_text(st.replace("enabled : BOOL;", "enabled : BOOL; title : STRING[8];"))
    result = subprocess.run([*command, "--bind", "127.0.0.1:0"], env=env,
                            capture_output=True, text=True, timeout=5)
    if result.returncode == 0 or "unsupported RETAIN" not in result.stderr or path.read_bytes() != raw:
        raise RuntimeError((result.returncode, result.stderr[-400:]))
    print(f"Moved {len(old)} recipe values, initialized {len(new)-len(old)} new leaves and refused two incompatible revisions.")

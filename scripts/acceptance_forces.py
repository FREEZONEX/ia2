"""Force, replace, and release sorted rows across multiple pages on both hosts."""
from contextlib import closing
from http.client import HTTPConnection
import json
from pathlib import Path
import random
import sys
import time

from ia2_local import private_home, requests, serving


def exercise(client, project, edge):
    request = requests(client)
    prefix = "" if edge else "/api/runtime"
    if not edge:
        request("/api/projects/open", {"path": str(project)})
        request("/api/run", {"kind": "project"})
    request(prefix + "/pause", {})
    forced = {}

    def check():
        expected = [dict(name=k, value=v) for k, v in sorted(forced.items())]
        actual = request(prefix + "/status")["forces"]
        if expected != actual or (not edge and request(prefix + "/forces") != expected):
            raise RuntimeError(("force list disagrees with receipts", len(actual), len(forced)))

    def change(index, value):
        key = f"Pin{index}"
        alias = f"MAIN.{key.lower()}" if value is None or index % 2 else key
        if edge:
            if value is None:
                request("/unforce", {"name": alias})
            else:
                request("/force", {"name": alias, "value": value})
        elif value is None:
            client.request("DELETE", prefix + "/forces/" + alias, headers={"X-IA2-Origin": "cs"})
            response = client.getresponse()
            reply = json.loads(response.read())
            if response.status != 200 or reply["forced"]:
                raise RuntimeError(reply)
        else:
            request(prefix + "/forces/" + alias, {"value": value})
        if value is None:
            del forced[key]
        else:
            forced[key] = value

    order = list(range(513))
    random.Random(2026121316).shuffle(order)
    for i in order:
        change(i, i)
    check()
    for i in reversed(order):
        change(i, 10_000 - i)
    check()
    request(prefix + "/resume", {})
    deadline = time.monotonic() + 4
    while True:
        snap = request("/status")["last_snapshot"] if edge else request(prefix + "/snapshot")
        if snap and {v["name"]: v["bits"] for v in snap["vars"]} == forced:
            break
        if time.monotonic() >= deadline:
            raise RuntimeError("force acknowledgements did not match applied values")
        time.sleep(.02)
    # Remove the first remaining key on every iteration. Page boundaries
    # move as pages merge, so check intermediate as well as empty states.
    for i in sorted(order, key=str):
        change(i, None)
        if len(forced) % 31 == 0:
            check()
    if not edge:
        request("/api/stop", {})
    print(f"{'Edge' if edge else 'IDE'} 513 forced values, replacements, readback and releases passed.")


def verify(server, runtime):
    with private_home() as (home, env):
        p = home / "pins"
        (p / "pous").mkdir(parents=True)
        (p / "project.toml").write_text('name="pins"\n')
        (p / "tasks.toml").write_text('[[tasks]]\nname="scan"\ninterval_ms=5\npriority=1\n'
                                      '[[programs]]\ntask="scan"\ninstance="main"\nprogram="Main"\n')
        pins = "".join(f"Pin{i}:DINT;\n" for i in range(513))
        (p / "pous/main.st").write_text(f"PROGRAM Main VAR\n{pins}END_VAR\nEND_PROGRAM\n")
        for args in ([server], [runtime, "--project-dir", p, "--state-dir", home / "state"]):
            with serving(args, env) as (addr, _), closing(HTTPConnection(addr, timeout=5)) as c:
                exercise(c, p, args[0] == runtime)


if __name__ == "__main__":
    verify(*(Path(s).resolve(strict=True) for s in sys.argv[1:]))

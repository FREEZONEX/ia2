"""Optional real-broker acceptance. Requires local Mosquitto and its CLI clients."""
from contextlib import closing, contextmanager
from http.client import HTTPConnection
import json
from pathlib import Path
import shutil
import socket
import subprocess
import sys
import time

from ia2_local import private_home, serving


def until(read, okay, seconds=8):
    deadline = time.monotonic() + seconds
    while True:
        value = read()
        if okay(value):
            return value
        if time.monotonic() >= deadline:
            raise RuntimeError(f"timed out waiting for expected result, last value {str(value)[:500]}")
        time.sleep(.03)


@contextmanager
def broker(home, env, port):
    config = home / "mosquitto.conf"
    config.write_text(f"listener {port} 127.0.0.1\nallow_anonymous true\npersistence false\n")
    log = home / "mosquitto.log"
    with log.open("w") as out, subprocess.Popen(
        ["mosquitto", "-c", config], cwd=home, env=env, stdout=out, stderr=out
    ) as proc:
        try:
            def ready():
                if proc.poll() is not None:
                    raise RuntimeError(log.read_text()[:500])
                return log.read_text()

            until(ready, lambda s: " running" in s)
            yield proc
        finally:
            proc.terminate()
            proc.wait(5)


def check(binary):
    with private_home() as (home, env):
        with socket.socket() as reservation:
            reservation.bind(("127.0.0.1", 0))
            port = reservation.getsockname()[1]
        prefix = "ia2/native_writes"
        project = home / "native_writes"
        shutil.copytree(Path(__file__).resolve().parents[1] / "examples/native_writes", project)
        (project / "northbound.toml").write_text(f"""[mqtt]
broker_host = "127.0.0.1"
broker_port = {port}
qos = 1
publish_interval_ms = 100
allow_write = true
""")
        source = project / "pous/station.st"
        source.write_text(source.read_text().replace("END_PROGRAM", """
IF Narrow = 137 THEN Tick := Tick / (INT_TO_DINT(Narrow) - 137); END_IF;
END_PROGRAM"""))
        command = [binary, "--project-dir", project, "--state-dir", home / "state"]

        def mqtt(topic, payload=None, retain=False):
            args = ["-h", "127.0.0.1", "-p", str(port), "-V", "mqttv311",
                    "-q", "1", "-t", prefix + "/" + topic]
            if payload is None:
                args = ["mosquitto_sub", *args, "-C", "1", "-W", "6"]
            else:
                args = ["mosquitto_pub", *args, "-m", payload]
                if retain:
                    args.append("-r")
            return subprocess.check_output(args, env=env, cwd=home, timeout=8, text=True).strip()

        def send(name, value, **options):
            mqtt("write", json.dumps(dict(name=name, value=value, **options)))

        def replay():
            mqtt("write", '{"name":"left.Narrow","value":123}', retain=True)

        def snapshot():
            return json.loads(mqtt("snapshot"))

        def get(path):
            with closing(HTTPConnection(addr, timeout=3)) as conn:
                conn.request("GET", path)
                res = conn.getresponse()
                if res.status != 200:
                    raise RuntimeError((path, res.status))
                return json.loads(res.read())

        def audit(count):
            entries = until(lambda: get("/audit"), lambda v: len(v) >= count)
            assert len(entries) == count, entries
            assert all(r["origin"] == "mqtt" for r in entries)
            return entries

        # Restart the broker independently of the scan and re-establish
        # the same subscription with a stored write on each connection.
        with broker(home, env, port) as first:
            replay()
            with serving(command, env) as (addr, runtime):
                assert mqtt("status") == "online"
                initial = snapshot()
                run = initial["run_id"]
                assert run == get("/status")["run_id"]
                assert initial["values"]["left.FullWidth"] == "ULINT#18446744073709551615"
                assert initial["values"]["left.Low"] == "LINT#-9007199254740993"
                assert initial["values"]["left.MaxExact"] == 9007199254740991
                assert "retained" in audit(1)[0]["result"]
                send("LEFT.Sample", 1.2345678901234567, run_id=run)
                send("left.Guarded", "ULINT#9007199254740993")
                send("left.LotId", "ULINT#18446744073709551615")
                send("right.count", 4000000000)
                send("left.Enabled", True)
                send("left.Delay", "LT#1.25ms")
                send("left.Narrow", 32, run_id="a-previous-run")
                send("left.Outside", 9007199254740993)
                send("Narrow", 70)
                send("right.Absent", 1)
                send("left.Sample", "DINT#2")
                send("left.Fixed", 9)
                send("left.Tick", 0)
                send("left.Narrow", 18, run_id=None)
                mqtt("write", '{"name":"left.Narrow","value":1,"value":2}')
                entries = audit(16)
                assert [v["result"] for v in entries[1:7]] == ["ok", "clamped", "clamped", "ok", "ok", "ok"], entries
                assert entries[2]["applied"] == "ULINT#9007199254740992"
                assert entries[3]["applied"] == "ULINT#18446744073709551614"
                assert all("applied" not in r for r in entries[7:]), entries
                frame = until(snapshot, lambda s: s["values"]["right.Echo"] == 4000000000)
                assert frame["sequence"] > initial["sequence"]
                assert frame["values"]["left.Sample"] == 1.2345678901234567
                assert frame["values"]["left.Guarded"] == "ULINT#9007199254740992"
                assert frame["values"]["left.LotId"] == "ULINT#18446744073709551614"
                assert frame["values"]["left.Enabled"] is True
                assert frame["values"]["left.Delay"] == 1250000
                assert frame["values"]["left.Narrow"] == 0
                assert frame["values"]["right.Narrow"] == 0
                first.terminate()
                first.wait(4)
                with broker(home, env, port) as second:
                    replay()
                    assert mqtt("status") == "online"
                    assert "retained" in audit(17)[-1]["result"]
                    resumed = snapshot()
                    assert resumed["run_id"] == run and resumed["sequence"] > frame["sequence"]
                    assert resumed["values"]["left.Narrow"] == 0
                    send("left.Narrow", 8, run_id=run)
                    assert audit(18)[-1]["result"] == "ok"
                    until(snapshot, lambda s: s["values"]["left.Running"] is True)
                    send("left.Narrow", 137, run_id=run)
                    assert audit(19)[-1]["result"] == "ok"
                    until(lambda: get("/status"), lambda s: bool(s["fault"]))
                    until(lambda: mqtt("status"), lambda v: v == "degraded", seconds=2)
                    # The HTTP service stays active to report the trap. No
                    # subsequent publication may present the frozen frame.
                    stale = subprocess.run(["mosquitto_sub", "-h", "127.0.0.1", "-p", str(port),
                        "-t", prefix + "/snapshot", "-C", "1", "-W", "1"],
                        cwd=home, env=env, capture_output=True, timeout=4)
                    if stale.returncode != 27 or stale.stdout:
                        raise RuntimeError(("unexpected message or subscriber failure", stale))
                    second.terminate()
                    second.wait(4)
                    with broker(home, env, port):
                        if mqtt("status") != "degraded":
                            raise RuntimeError("reconnect misrepresented the trapped program")
                        runtime.terminate()
                        if runtime.wait(5) != 0 or mqtt("status") != "offline":
                            raise RuntimeError("edge did not publish offline during shutdown")
    print("MQTT 3.1.1 QoS 1, exact readings, 19 audited packets, retained replay, reconnect, trap and offline status passed.")


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("run without Python optimization so the checks execute")
    check(Path(sys.argv[1]).resolve(strict=True))

"""Exercise IA2 hosts against an independent, loopback-only Modbus peer."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing, contextmanager
from http.client import HTTPConnection
import json
from pathlib import Path
import socket
from socketserver import StreamRequestHandler, ThreadingTCPServer
import struct
import subprocess
import sys
import threading
import time

from ia2_local import isolated, prepare_browser, private_home, requests, serving

PROBE = "/api/devices/loop/modbus-probe"
ROOT = Path(__file__).resolve().parent.parent


class Wire(StreamRequestHandler):
    def handle(self):
        peer = self.server
        peer.connections += 1
        self.request.settimeout(10)
        try:
            while header := self.rfile.read(7):
                tx, proto, size, unit = struct.unpack(">HHHB", header)
                assert proto == 0 and 2 <= size <= 254
                pdu = self.rfile.read(size - 1)
                peer.frames.append((unit, pdu))
                response = peer.reply(pdu)
                if response is None:
                    return  # lose the acknowledgement
                self.wfile.write(struct.pack(">HHHB", tx, 0, len(response) + 1, unit) + response)
        except (ConnectionError, TimeoutError):
            pass
        except Exception as error:
            peer.errors.append(error)


class Station(ThreadingTCPServer):
    daemon_threads = True

    def __init__(self):
        super().__init__(("127.0.0.1", 0), Wire)
        self.transport = f'kind="tcp"\nhost="127.0.0.1"\nport={self.server_address[1]}'
        self.words, self.frames, self.errors = {}, [], []
        self.connections = self.generation = 0
        self.fault = None
        self.delay = {}

    def __enter__(self):
        threading.Thread(target=self.serve_forever, args=(0.02,), daemon=True).start()
        return self

    def __exit__(self, *args):
        self.shutdown()
        self.server_close()
        if self.errors:
            raise self.errors[0]

    def reply(self, pdu):
        fc, addr, n = struct.unpack(">BHH", pdu[:5])
        if fc in self.delay:
            time.sleep(self.delay[fc])
        if fc == 1:
            size = (n + 7) // 8
            return bytes([fc, size]) + bytes(size)
        if fc == 3:
            if self.fault == "drop_read":
                return None
            self.generation += 1
            values = [self.words.get(addr + i, self.generation) for i in range(n)]
            return struct.pack(f">BB{n}H", fc, 2 * n, *values)
        if fc == 6:
            if addr == 7 and self.fault == "reject":
                return bytes([0x86, 2])
            self.words[addr] = n
            if addr == 7 and self.fault == "disconnect":
                self.fault = None
                return None
            return pdu
        if fc == 22:
            or_mask, = struct.unpack(">H", pdu[5:])
            self.words[addr] = (self.words[addr] & n) | (or_mask & ~n)
            return pdu
        assert fc == 16 and pdu[5] == n * 2
        values = struct.unpack(f">{n}H", pdu[6:])
        self.words.update(enumerate(values, addr))
        return pdu[:5]


def channel(name, address, access="read", extra="", *, failsafe='mode="hold"'):
    stop = f"failsafe={{{failsafe}}}\n" if access == "write" else ""
    return (f'[[channels]]\nname="{name}"\naddress={address}\nkind="holding_register"\n'
            f'access="{access}"\n{stop}{extra}\n')


def mapping(var, point=None, direction="input", instance="main"):
    return (f'[[mappings]]\napplication="{instance}"\nvariable="{var}"\n'
            f'device="loop"\nchannel="{point or var}"\ndirection="{direction}"\n')


def project(home, transport, channels, body, io="", *, programs=(("main", "Main"),),
            poll=10, unit=1, extra=""):
    path = home / "Documents/IA2/observer"
    (path / "pous").mkdir(parents=True)
    (path / "devices").mkdir()
    (path / "project.toml").write_text('name="observer"\nversion="0.1"\n')
    tasks = '[[tasks]]\nname="cycle"\ninterval_ms=10\npriority=1\n'
    for instance, program in programs:
        tasks += f'[[programs]]\ninstance="{instance}"\nprogram="{program}"\ntask="cycle"\n'
    (path / "tasks.toml").write_text(tasks)
    (path / "pous/main.st").write_text(body)
    (path / "iomap.toml").write_text(io or "mappings=[]\n")
    (path / "devices/loop.toml").write_text(
        f'name="loop"\nprotocol="modbus"\nslave_id={unit}\npoll_interval_ms={poll}\n'
        f'timeout_ms=500\nreconnect_backoff_ms=40\n{extra}\n[transport]\n{transport}\n{channels}')
    return path


@contextmanager
def running(host, *args, **kwargs):
    with private_home() as (home, env):
        path = project(home, *args, **kwargs)
        edge = host.stem == "ia2-runtime"
        cmd = [host, "--project-dir", path, "--state-dir", home / "state"] if edge else [host]
        with serving(cmd, env) as (addr, _), closing(HTTPConnection(addr, timeout=10)) as client:
            call = requests(client)
            if not edge:
                call("/api/projects/open", {"path": str(path)})
                call("/api/run", {})
            yield call, "/status" if edge else "/api/runtime/status"
            if not edge:
                call("/api/stop", {})


def until(check, description, limit=5):
    deadline = time.monotonic() + limit
    while not check():
        if time.monotonic() >= deadline:
            raise RuntimeError(f"Modbus timeout waiting for {description}")
        time.sleep(0.02)


def verify_tcp_addresses(host):
    """An IPv4-only station must remain reachable on a dual-stack PC."""
    addresses = ["::ffff:127.0.0.1"]
    try:
        local = {row[4][0] for row in socket.getaddrinfo("localhost", 0, type=socket.SOCK_STREAM)}
    except socket.gaierror:
        local = set()
    if "127.0.0.1" in local and local <= {"127.0.0.1", "::1"}:
        addresses.append("localhost")
    else:
        print("Skipping localhost, no unambiguous IPv4 loopback mapping")
    body = "PROGRAM Main VAR input1 : UINT; seen : UINT; END_VAR seen := input1; END_PROGRAM\n"
    for address in addresses:
        with Station() as peer:
            peer.words[17] = 12345
            transport = peer.transport.replace("127.0.0.1", address)
            with running(host, transport, channel("input1", 17), body, mapping("input1")) as (call, status):
                def observed():
                    snap = call(status)["last_snapshot"] if status == "/status" else call("/api/runtime/snapshot")
                    return snap and any(v["name"] == "seen" and v["bits"] == 12345 for v in snap["vars"])

                until(observed, f"{address} input on {host.name}")
                if status != "/status":
                    assert call(PROBE, {})["ok"]
            assert peer.frames and all(frame == (1, bytes.fromhex("0300110001")) for frame in peer.frames)
            print(f"{host.name} read IPv4 station using {address}")


def verify_images(host):
    """A changing input must agree across aliases, a write span across all words."""
    inputs = [f"in{i}" for i in range(512)]
    outputs = [f"out{i}" for i in range(40)]
    declarations = "\n".join(f"{name} : UINT;" for name in inputs + outputs)
    writes = "\n".join(f"{name} := scans;" for name in outputs)
    body = f"""PROGRAM Main
VAR
{declarations}
    scans : UINT;
    torn : UINT;
    wide : ULINT := ULINT#4294967297;
END_VAR
scans := scans + 1;
IF {inputs[0]} <> {inputs[-1]} THEN torn := torn + 1; END_IF;
{writes}
END_PROGRAM
"""
    channels = channel("generation", 0) + channel("wide", 80, "write", 'data_type="u32"')
    channels += "".join(channel(name, i, "write") for i, name in enumerate(outputs, 10))
    io = "".join(mapping(name, "generation") for name in inputs)
    io += "".join(mapping(name, direction="output") for name in outputs + ["wide"])
    with Station() as peer, running(host, peer.transport, channels, body, io, poll=5) as (call, status):
        until(lambda: peer.generation >= 20 and peer.words.get(10, 0) >= 25, "input and output cycles")
        snap = call(status)["last_snapshot"] if status == "/status" else call("/api/runtime/snapshot")
        values = {v["name"]: v["bits"] for v in snap["vars"]}
        assert values["torn"] == 0 and values["in0"] > 0 and values["scans"] > 1
        assert peer.words[80] == peer.words[81] == 65535
        spans = [p for _, p in peer.frames if p[0] != 3 and int.from_bytes(p[1:3], "big") < 80]
        assert len(spans) >= 2
        for p in spans:
            assert p[:6] == struct.pack(">BHHB", 16, 10, 40, 80) and p[6:] == p[6:8] * 40


def verify_scaling(host):
    """A reversed span below machine epsilon at 1.0 still has two distinct endpoints."""
    scale = 'scale={raw_min=0.0,raw_max=10000.0,eng_min=1e-18,eng_max=0.0,clamp=true}'
    channels = channel("reading", 1, extra=scale) + channel("echo", 4, "write", scale)
    body = "PROGRAM Main\nVAR reading : REAL; echo : REAL; END_VAR\necho := reading;\nEND_PROGRAM\n"
    io = mapping("reading") + mapping("echo", direction="output")
    with Station() as peer:
        peer.words[1] = 7500
        with running(host, peer.transport, channels, body, io) as (call, status):
            expected = int.from_bytes(struct.pack(">f", 2.5e-19), "big")

            def round_trip():
                if peer.words.get(4) != 7500:
                    return False
                snap = call(status)["last_snapshot"] if status == "/status" else call("/api/runtime/snapshot")
                return snap and any(v["name"] == "reading" and v["bits"] == expected for v in snap["vars"])

            until(round_trip, "small signal round trip")
            peer.words[1] = 65535
            until(lambda: peer.words.get(4) == 10000, "reversed scale clamp")


def verify_initial_diagnostics(host):
    """Hold the first read until ST has evaluated the unavailable image."""
    body = """PROGRAM Main
VAR
    sample : UINT := 77;
    busOk : BOOL := TRUE;
    ageMs : DINT := 7;
    narrow : INT := 5;
    waiting : DINT;
    incorrect : DINT;
END_VAR
IF sample = 77 THEN
    waiting := waiting + 1;
    IF busOk OR ageMs <> 2147483647 OR narrow <> 32767 THEN
        incorrect := incorrect + 1;
    END_IF;
    narrow := 5;
END_IF;
END_PROGRAM
"""
    io = (mapping("sample") + mapping("busOk", "_healthy")
          + mapping("ageMs", "_poll_age_ms") + mapping("narrow", "_poll_age_ms"))
    with Station() as peer:
        peer.fault = "drop_read"
        peer.words[65535] = 1721
        with running(host, peer.transport, channel("sample", 65535), body, io) as (call, status):
            def observed(ready):
                state = call(status)
                snap = state.get("last_snapshot") if status == "/status" else call("/api/runtime/snapshot")
                if not snap or not state.get("device_health"):
                    return False
                values = {v["name"]: v["bits"] for v in snap["vars"]}
                if values["waiting"] < 4 or values["sample"] != (1721 if ready else 77):
                    return False
                assert values["incorrect"] == 0 and bool(values["busOk"]) == ready, values
                dev = state["device_health"][0]
                if dev["healthy"] != ready:
                    return False
                diag = dev["modbus"]
                if ready:
                    assert diag["connected"] and diag["poll_count"] > 0, diag
                    assert values["ageMs"] < 2147483647, values
                    assert values["narrow"] == min(values["ageMs"], 32767), values
                else:
                    assert not diag["connected"] and diag["poll_count"] == 0, diag
                    assert "max_poll_gap_ms" not in diag, diag
                    assert "FC03 link closed before the reply" in diag["last_error"], diag
                    assert values["ageMs"] == 2147483647, values
                stale = [v["input"]["stale"] for v in snap["vars"] if v.get("input")]
                assert stale == [not ready] * 4, stale
                return True

            until(lambda: observed(False), "first poll unavailable")
            assert peer.frames and peer.frames[0] == (1, struct.pack(">BHH", 3, 65535, 1))
            alarms = "/alarms" if status == "/status" else "/api/runtime/alarms"

            def startup_alarm(active):
                return any(a["id"] == "__device/loop" and a["active"] == active
                           and "startup failed" in a["message"] for a in call(alarms))

            until(lambda: startup_alarm(True), "startup alarm")
            peer.fault = None
            until(lambda: observed(True), "first complete input image")
            until(lambda: startup_alarm(False), "startup alarm return")
            assert peer.connections >= 2


def verify_recovery(host):
    body = """PROGRAM Main
VAR A : UINT; B : UINT; sensor : REAL; z : REAL; END_VAR
A := 104; B := B + 1; z := sensor + 1.0;
END_PROGRAM
"""
    channels = channel("A", 7, "write") + channel("B", 15, "write")
    channels += channel("sensor", 2, extra='data_type="f32"')
    io = mapping("sensor") + mapping("A", direction="output") + mapping("B", direction="output")
    with Station() as peer:
        peer.words.update({2: 0x4040, 3: 0})
        peer.fault = "reject"
        with running(host, peer.transport, channels, body, io) as (call, status):
            def health():
                return call(status)["device_health"][0]

            def sample():
                snap = call(status)["last_snapshot"] if status == "/status" else call("/api/runtime/snapshot")
                return {v["name"]: v for v in snap["vars"]}

            until(lambda: peer.words.get(15, 0) >= 8 and health()["modbus"]["write_count"] > 0,
                  "B to succeed while A is rejected")
            state = health()
            assert not state["healthy"] and state["modbus"]["unconfirmed_outputs"] == 1
            assert "A:" in state["modbus"]["output_error"]
            assert not sample()["sensor"]["input"]["stale"]
            for name, problem in [("A", "loop"), ("B", None)]:
                if status == "/status":
                    receipt = call("/write", {"name": name, "value": 104})
                else:
                    receipt = call("/api/runtime/variables/" + name, {"value": 104})
                assert receipt["undelivered_device"] == problem, (name, receipt)
            alarms = "/alarms" if status == "/status" else "/api/runtime/alarms"
            until(lambda: any(a["active"] and a["id"] == "__device/loop"
                              and "output unconfirmed" in a["message"] for a in call(alarms)),
                  "output failure alarm")
            peer.fault = None
            until(lambda: peer.words.get(7) == 104 and health()["healthy"], "A acknowledgement")
            assert not health()["modbus"].get("output_error")
            until(lambda: any(not a["active"] and not a["acked"] and "output unconfirmed" in a["message"]
                              for a in call(alarms)), "alarm return with original cause")
            peer.words[2] = 0x7fc0  # NaN must not become a process value
            until(lambda: not health()["healthy"] and sample()["sensor"]["input"]["stale"], "bad reading")
            assert sample()["z"]["bits"] == 0x40800000  # last good sensor 3 + 1
            peer.words[2] = 0xc080
            until(lambda: health()["healthy"] and sample()["z"]["bits"] == 0xc0400000, "fresh input")
            if status != "/status":
                # A small nonzero reading must survive both VM and probe display.
                peer.words.update({2: 0x3406, 3: 0x37bd})
                until(lambda: sample()["sensor"]["bits"] == 0x340637bd, "small float")
                result = call(PROBE, {})
                row = next(c for c in result["channels"] if c["name"] == "sensor")
                assert result["ok"] and struct.pack(">f", float(row["decoded"])).hex() == "340637bd", row

    with Station() as peer:
        peer.fault = "disconnect"
        peer.words.update({2: 0x4040, 3: 0})
        with running(host, peer.transport, channels, body, io, poll=5000,
                     extra="output_refresh_ms=70") as (call, status):
            until(lambda: peer.connections >= 2 and sum(p[:3] == b"\x06\x00\x07" for _, p in peer.frames) >= 4,
                  "refresh without waiting for the next 5 s poll", limit=3)
            assert call(status)["device_health"][0]["healthy"]


def verify_late_write(host):
    """A fresh input after reconnect must not confirm a timed-out FC16."""
    applied = threading.Event()
    resume = threading.Event()
    rejected = threading.Event()
    accept = threading.Event()

    class DelayedStation(Station):
        def reply(self, pdu):
            if pdu[0] == 16:
                if not applied.is_set():
                    response = super().reply(pdu)
                    applied.set()
                    assert resume.wait(8)
                    return response
                if not accept.is_set():
                    rejected.set()
                    return bytes([0x90, 2])
            elif pdu[0] == 3 and applied.is_set():
                # Do not race the snapshot cadence against a 40 ms reconnect.
                # Hold the first read until the caller can observe the outage.
                assert resume.wait(8)
            return super().reply(pdu)

    body = """PROGRAM Main
VAR feedback, commandWord : UDINT; END_VAR
commandWord := feedback;
END_PROGRAM
"""
    channels = channel("feedback", 65534, extra='data_type="u32"')
    channels += channel("commandWord", 0, "write", extra='data_type="u32"')
    io = mapping("feedback") + mapping("commandWord", direction="output")
    with DelayedStation() as peer:
        peer.words.update({65534: 1, 65535: 2})
        with running(host, peer.transport, channels, body, io) as (call, status):
            def observed(*, online, confirmed):
                report = call(status)
                snap = report.get("last_snapshot") if status == "/status" else call("/api/runtime/snapshot")
                if not snap or not report["device_health"]:
                    return False
                dev = report["device_health"][0]
                diag = dev["modbus"]
                value = next(v for v in snap["vars"] if v["name"] == "feedback")
                if diag["connected"] != online or value["input"]["stale"] != (not online):
                    return False
                if value["bits"] != (0x30004 if online else 0x10002):
                    return False
                if confirmed:
                    return dev["healthy"] and not diag["unconfirmed_outputs"] and diag["write_count"] > 0
                return (not dev["healthy"] and diag["unconfirmed_outputs"] == 1
                        and "commandWord" in diag["output_error"] and not diag["write_count"])

            try:
                until(lambda: applied.is_set() and peer.connections >= 2
                      and observed(online=False, confirmed=False),
                      "lost write acknowledgement and stale input")
                assert (peer.words[0], peer.words[1]) == (1, 2)
                peer.words.update({65534: 3, 65535: 4})
                resume.set()
                until(lambda: rejected.is_set() and observed(online=True, confirmed=False),
                      "fresh input with the write still unconfirmed")
                assert (peer.words[0], peer.words[1]) == (1, 2)
                accept.set()
                until(lambda: observed(online=True, confirmed=True), "replacement write acknowledgement")
                assert (peer.words[0], peer.words[1]) == (3, 4)
            finally:
                resume.set()
    print(f"{host.name} kept FC16 unconfirmed through reconnect until the next accepted write.")


def verify_stop_bank(host):
    """A responsive peer with a 30 ms turnaround cannot accept 128 single writes in 3 s."""
    class Bank(Station):
        lamps = None

        def reply(self, pdu):
            # Two unmapped outputs behind a read-only point and a held output.
            # This bank accepts only per-channel writes.
            if pdu[:5] == struct.pack(">BHH", 16, 130, 2):
                return bytes([0x90, 2])  # Illegal Data Address
            if pdu[0] == 15:
                assert pdu[:6] == struct.pack(">BHHB", 15, 65534, 2, 1)
                self.lamps = pdu[6]
                return pdu[:5]
            return super().reply(pdu)

    with Bank() as peer:
        channels, declarations, code, mappings = [], [], [], []
        expected = {}
        for addr in range(128):
            # The 32-bit output at 119 must stay intact across the 120-word cut.
            if addr == 120:
                continue
            name = f"cmd{addr}"
            pair = addr == 119
            value = 0x1234ABCD if pair else 200 + addr
            if pair:
                expected.update({119: 0x1234, 120: 0xABCD})
            else:
                expected[addr] = value
            channels.append(channel(name, addr, "write", 'data_type="u32"' if pair else "",
                                    failsafe=f'mode="value",value={value}.0'))
            declarations.append(f"{name} : {'UDINT' if pair else 'UINT'};")
            code.append(f"{name} := {1000 + addr};")
            mappings.append(mapping(name, direction="output"))
        channels.extend([channel("sense", 128), channel("keep", 129, "write")])
        peer.words.update({128: 444, 129: 555, 130: 666, 131: 777})
        for i in range(2):
            channels.append(channel(f"single{i}", 130 + i, "write", failsafe='mode="zero"'))
        for i in range(2):
            coil = channel(f"lamp{i}", 65534 + i, "write", failsafe=f'mode="value",value={i}.0')
            channels.append(coil.replace("holding_register", "coil"))
            declarations.append(f"lamp{i} : BOOL;")
            code.append(f"lamp{i} := TRUE;")
            mappings.append(mapping(f"lamp{i}", direction="output"))
        body = "\n".join(["PROGRAM Main", "VAR", *declarations, "END_VAR", *code, "END_PROGRAM", ""])
        with running(host, peer.transport, "".join(channels), body, "".join(mappings),
                     poll=300, extra="inter_frame_delay_ms=30") as (call, status):
            until(lambda: peer.words.get(127) == 1127 and peer.lamps == 3, "bank outputs")
            first = len(peer.frames)
            # The context stops the edge and checks its exit status. The IDE
            # stays open, so also verify its completed teardown receipt.
            if status == "/api/runtime/status":
                call("/api/stop", {})
                until(lambda: (call(status).get("teardown") or {}).get("pending") is False,
                      "stop bank receipt")
                report = call(status)["teardown"]["failsafe_status"]
                assert report["acknowledged"] == ["loop"] and not report["unconfirmed"], report
        writes = [struct.unpack(">BHH", p[:5]) for _, p in peer.frames[first:] if p[0] not in (1, 3)]
        assert writes == [(16, 0, 119), (16, 119, 9), (16, 130, 2),
                          (6, 130, 0), (6, 131, 0), (15, 65534, 2)], writes
        assert peer.lamps == 2
        assert peer.words == {**expected, 128: 444, 129: 555, 130: 0, 131: 0}
        print(f"{host.name} verified 128 stop registers, single-write fallback and two coils.")


def verify_fairness(host):
    targets = [f"cmd{i}" for i in range(1, 13)]
    declarations = ", ".join(targets) + " : UINT;"
    assignments = "\n".join(f"{name} := scans;" for name in targets)
    body = f"PROGRAM Main\nVAR scans : UINT; {declarations} END_VAR\nscans := scans + 1;\n{assignments}\nEND_PROGRAM\n"
    channels = "".join(channel(name, 2 * i, "write") for i, name in enumerate(targets, 1))
    io = "".join(mapping(name, direction="output") for name in targets)
    for delay, gap in [({6: 0.035}, 8), ({3: 0.008}, 0)]:
        with Station() as peer:
            peer.delay = delay
            with running(host, peer.transport, channels, body, io, poll=15,
                         extra=f"max_span_gap={gap}") as (call, status):
                until(lambda: len(peer.words) == len(targets), "highest output address")
                # Slow writes must yield between frames. A read plan that
                # overruns every cycle must also leave time for writes.
                if 6 in delay:
                    wire = [p[0] for _, p in peer.frames]
                    assert 3 in wire[wire.index(6):len(wire) - wire[::-1].index(6)]
                else:
                    until(lambda: peer.generation >= 3 * len(targets), "overloaded read cycles")
                # The gap includes time spent behind the slow write or
                # reading twelve spans, even if individual reads are fast.
                diag = call(status)["device_health"][0]["modbus"]
                assert diag["poll_overruns"] > 0 and diag["max_poll_gap_ms"] >= 30, diag


def verify_schedule(server):
    source = """PROGRAM Feed
VAR sensor : UINT; doubled : UINT; END_VAR
doubled := sensor * 2;
END_PROGRAM
"""
    channels = channel("L", 0) + channel("R", 1)
    channels += "".join(channel(f"cmd{i}", i, "write") for i in (10, 11, 12))
    io = mapping("sensor", "L", "input", "Left") + mapping("sensor", "R", "input", "Right")
    io += "".join(mapping("doubled", f"cmd{i}", "output", owner)
                  for i, owner in [(10, "Left"), (11, "Right"), (12, "Right")])
    with Station() as peer, isolated(server) as (addr, env), closing(HTTPConnection(addr, timeout=10)) as c:
        peer.words = {0: 41, 1: 73}
        path = project(Path(env["HOME"]), peer.transport, channels, source, io,
                       programs=(("Left", "Feed"), ("Right", "Feed")))
        call = requests(c)
        call("/api/projects/open", {"path": str(path)})
        call("/api/run", {"program": "Feed", "file_path": "main"}, expect=400)
        assert peer.connections == 0
        call("/api/run", {})
        until(lambda: [peer.words.get(i) for i in (10, 11, 12)] == [82, 146, 146], "instance routing")
        call("/api/stop", {})


def verify_rtu_port_ownership(server):
    """Validate offline, even on a host without COM ports. Do not start the project."""
    with isolated(server) as (addr, env), closing(HTTPConnection(addr, timeout=10)) as conn:
        def rtu(port):
            return f"kind='rtu'\nserial_device='{port}'\nbaud_rate=19200"

        path = project(Path(env["HOME"]), rtu("COM21"), channel("sample", 0), "PROGRAM Main END_PROGRAM\n")
        template = (path / "devices/loop.toml").read_text()
        for name, port in [("alias", r"\\.\com21"), ("other", "COM22"),
                           ("upper", "/dev/ttyUSB0"), ("lower", "/dev/ttyusb0")]:
            device = template.replace('name="loop"', f'name="{name}"').replace(rtu("COM21"), rtu(port))
            (path / f"devices/{name}.toml").write_text(device)
        call = requests(conn)
        call("/api/projects/open", {"path": str(path)})
        errors = call("/api/project/validate", {})
        assert len(errors) == 2, errors
        for owner in ("loop", "alias"):
            assert any(e["code"] == "device-validate"
                       and f"device '{owner}': serial port 'COM21'" in e["message"] for e in errors), errors
        assert not call("/api/runtime/status")["running"]


def verify_editor_metadata(server):
    """Exercise background IDE reads and diagnostics during conditional Modbus saves."""
    with Station() as peer, isolated(server) as (addr, env), closing(HTTPConnection(addr, timeout=10)) as writer:
        body = "PROGRAM Main\nVAR total : DINT; END_VAR\ntotal := total + 1;\nEND_PROGRAM\n"
        path = project(Path(env["HOME"]), peer.transport, channel("feed", 8), body)
        call = requests(writer)
        call("/api/projects/open", {"path": str(path)})
        endpoint = "/api/devices/loop"
        writer.request("GET", endpoint)
        response = writer.getresponse()
        device = json.loads(response.read())
        initial = response.getheader("ETag")
        assert response.status == 200 and initial
        headers = {"Content-Type": "application/json", "X-IA2-Origin": "cs", "If-Match": initial}
        check = "/api/check?language=st&path=main"
        reads = ["/api/project", "/api/pous/main/variables", "/api/project/pous",
                 "/api/project/variables", endpoint, "/api/runtime/status", "/api/library",
                 "/api/project/validate", check]
        count = 160
        ready = threading.Barrier(len(reads) + 1, timeout=10)

        def read(client, url, address):
            ready.wait()
            if url == check:
                client.request("POST", url, body.encode(),
                               {"Content-Type": "text/plain; charset=utf-8", "X-IA2-Origin": "cs"})
                response = client.getresponse()
                data = response.read()
                assert response.status == 200 and json.loads(data) == [], (response.status, data[:200])
                return
            fetch = requests(client)
            if url == "/api/project/validate":
                errors = fetch(url, {})
                assert errors == [], errors
                return
            row = fetch(url)
            # Either the previous or current version is valid at this barrier.
            if url in ("/api/project", endpoint):
                config = row["devices"][0] if url == "/api/project" else row
                assert config["channels"][0]["address"] in (address - 1, address)
            elif url == "/api/runtime/status":
                assert not row["running"] and row["configuration_source"] == "project", row
                assert not row.get("configuration_error"), row
            elif url == "/api/library":
                assert isinstance(row, list)
            elif url == "/api/project/pous":
                assert row["pous"][0]["name"] == "Main"
            else:
                variables = row["variables"] if url == "/api/project/variables" else row
                assert variables[0]["name"] == "total"

        with ExitStack() as clients, ThreadPoolExecutor(max_workers=len(reads)) as pool:
            readers = [(clients.enter_context(closing(HTTPConnection(addr, timeout=10))), url)
                       for url in reads]
            for address in range(9, 9 + count):
                futures = [pool.submit(read, client, url, address) for client, url in readers]
                ready.wait()
                device["channels"][0]["address"] = address
                writer.request("PUT", endpoint, json.dumps(device), headers)
                response = writer.getresponse()
                data = response.read()
                assert response.status == 200 and json.loads(data)["ok"], (response.status, data[:200])
                headers["If-Match"] = response.getheader("X-IA2-Version")
                assert headers["If-Match"]
                for future in futures:
                    future.result()
        device["channels"][0]["address"] = 8
        headers["If-Match"] = initial
        writer.request("PUT", endpoint, json.dumps(device), headers)
        response = writer.getresponse()
        response.read()
        assert response.status == 412 and call(endpoint)["channels"][0]["address"] == 8 + count
        assert not peer.connections
    print(f"Modbus editor verified {count} saves, {count * len(reads)} concurrent reads and one stale write (412)")


def verify_probe(server, web):
    with Station() as peer, isolated(server, web) as (addr, env), closing(HTTPConnection(addr, timeout=10)) as c:
        source = "PROGRAM Main\nVAR total : DINT; END_VAR\ntotal := total + 1;\nEND_PROGRAM\n"
        path = project(Path(env["HOME"]), peer.transport, channel("feed", 8), source, unit=0)
        call = requests(c)
        call("/api/projects/open", {"path": str(path)})
        raw = {"kind": "holding_register", "address": 0}
        for bad in ({"address": 0}, {"count": 2}, dict(raw, count=0), dict(raw, count=126),
                    dict(raw, address=65535, count=2)):
            call(PROBE, bad, expect=400)
        call(PROBE, {"adress": 4}, expect=422)
        assert not peer.connections
        for kind, count in (("holding_register", 125), ("coil", 2000)):
            reply = call(PROBE, dict(raw, kind=kind, count=count))
            assert reply["ok"] and len(reply["channels"]) == count
        assert peer.frames == [(0, bytes.fromhex("030000007d")), (0, bytes.fromhex("01000007d0"))]
        if web:
            env["SRV"] = "http://" + addr
            subprocess.run(["node", "apps/web/scripts/check-modbus.mjs"], env=env, cwd=ROOT,
                           check=True, timeout=60)
            assert (255, bytes.fromhex("03001e0002")) in peer.frames
            assert all(p[0] in (1, 3) for _, p in peer.frames)


def verify_channel_edits(server, edge, web):
    """Run the same browser-edited device file on both hosts without hand edits."""
    body = """PROGRAM Main
VAR
    flowIn, flowOut, tempIn, tempOut : REAL;
    flagIn, maskOut : BOOL;
END_VAR
flowOut := flowIn;
tempOut := tempIn;
maskOut := flagIn;
END_PROGRAM
"""
    inputs = {"flowIn": 10, "tempIn": 65535, "flagIn": 20}
    outputs = {"flowOut": 1002, "tempOut": 1010, "maskOut": 1012}
    channels = "".join(channel(k, v) for k, v in inputs.items())
    channels += "".join(channel(k, v, "write") for k, v in outputs.items())
    links = "".join(mapping(k) for k in inputs) + "".join(mapping(k, direction="output") for k in outputs)

    with Station() as peer, isolated(server, web) as (addr, env), closing(HTTPConnection(addr, timeout=10)) as c:
        home = Path(env["HOME"])
        path = project(home, peer.transport, channels, body, links, poll=25, extra="max_span_gap=0")
        call = requests(c)
        call("/api/projects/open", {"path": str(path)})
        unit = 0 if env.get("IA2_WINDOWS_BROWSER") == "msedge" else 255
        subprocess.run(["node", "apps/web/scripts/check-modbus-tuning.mjs", str(unit)],
                       env=dict(env, SRV="http://" + addr), cwd=ROOT, check=True, timeout=60)
        assert not peer.frames and not call("/api/project/validate", {})
        device = path / "devices/loop.toml"
        saved = device.read_bytes()

        def exercise():
            start = len(peer.frames)
            # Two reversed scale endpoints, an interior value, clamping, and
            # one step larger than the configured 0.125 engineering deadband.
            for raw, scaled, flag, bits in [(0, 10000, False, 0xc12e1234), (12500, 3750, True, 0x409c5678),
                                            (20000, 0, False, 0xc3800400), (32000, 0, True, 0x41220000),
                                            (19950, 25, False, 0xc0180000)]:
                a, b, c, d = bits.to_bytes(4, "big")
                peer.words.update({10: raw, 20: 0x0fd6 | (flag << 15), 65534: d << 8 | c, 65535: b << 8 | a})
                # DCBA in, BADC out. FC22 must preserve every bit except bit 5.
                expected = [scaled, b << 8 | a, d << 8 | c, 0xb59a | (flag << 5)]
                until(lambda: [peer.words.get(i) for i in (1002, 1010, 1011, 1012)] == expected,
                      f"edited channels, input {raw}, expected registers {expected}")
            assert {pdu[0] for _, pdu in peer.frames[start:]} == {3, 6, 16, 22}
            assert all(u == unit for u, _ in peer.frames)

        def check_stop():
            # 12.5 engineering units over -12.5..87.5 must write 2500 raw.
            writes = [pdu for _, pdu in peer.frames if pdu[0] != 3]
            assert writes[-1] == struct.pack(">BHH", 6, 1002, 2500), writes[-1].hex()
            assert peer.words[1002] == 2500

        peer.words[1012] = 0xb59a
        run = call("/api/run", {})
        exercise()
        call("/api/stop", {})

        def stopped():
            state = call("/api/runtime/status")
            report = state.get("teardown")
            if not report or report["pending"]:
                return False
            assert state["run_id"] == run["run_id"] and not report.get("error"), report
            return report["failsafe_status"]["acknowledged"] == ["loop"]

        until(stopped, "edited device stop acknowledgement")
        check_stop()
        peer.frames.clear()
        peer.words.clear()
        peer.words[1012] = 0xb59a
        with serving([edge, "--project-dir", path, "--state-dir", home / "state"], env):
            exercise()
        check_stop()
        assert not peer.errors and device.read_bytes() == saved
        print("Verified cancelled access edits and FC06 stop value 2500 on both hosts.")
        print(f"Modbus unit {unit} passed on both hosts (browser edits, scaling, byte order, masked writes)")


def verify_alarm_ui(edge, web):
    """Drive status recovery and alarm paging from the same FC03 register."""
    with private_home() as (home, env):
        pause = home / "pause-reads"

        class Levels(Station):
            def reply(self, pdu):
                assert pdu == bytes.fromhex("03ffff0001")
                if pause.exists():
                    return bytes([0x83, 4])
                self.words[65535] = 5 if (home / "returned").exists() else 90
                return super().reply(pdu)

        with Levels() as peer:
            path = project(home, peer.transport, channel("sensor", 65535),
                           "PROGRAM Main\nVAR sensor : UINT; measured : DINT; END_VAR\n"
                           "measured := sensor;\nEND_PROGRAM\n", mapping("sensor"), poll=25,
                           # Show stale inputs without adding a device alarm to the five levels.
                           extra="unhealthy_after_failures=4000")
            (path / "alarms.toml").write_text("".join(
                f'[[alarms]]\nid="level{i}"\nvariable="measured"\ncondition="gt"\n'
                f'limit={10*i}.0\nseverity="high"\nmessage="Level above {10*i} percent"\n'
                for i in range(1, 6)))
            table = dict(type="alarmlist", id="current", x=16, y=16, w=340, h=214, max_rows=2)
            doc = dict(version=1, level=2, title="Levels", grid=dict(w=390, h=270, snap=8),
                       root=dict(type="group", id="plate", layout="absolute", children=[table]))
            (path / "hmi").mkdir()
            (path / "hmi/level.hmi.json").write_text(json.dumps(doc))
            cmd = [edge, "--project-dir", path, "--state-dir", home / "state", "--static-dir", web]
            with serving(cmd, env) as (addr, _), closing(HTTPConnection(addr, timeout=10)) as client:
                call = requests(client)
                until(lambda: sum(a["active"] for a in call("/alarms")) == 5, "five active alarms")
                pause.touch(exist_ok=False)
                until(lambda: call("/status")["device_health"][0]["modbus"]["consecutive_failures"],
                      "a failed read before the first panel request")
                prepare_browser(env)
                env["SRV"] = "http://" + addr
                subprocess.run(["node", "apps/web/scripts/check-modbus-alarms.mjs"],
                               env=env, cwd=ROOT, check=True, timeout=80)
                states = call("/alarms")
                assert all(a["acked"] and not a["active"] for a in states), states
                assert sorted(a["count"] for a in states) == [0, 1, 1, 1, 1, 1], states


def verify_demo(server):
    with isolated(server, demo=True) as (_, env):
        with socket.create_connection(("127.0.0.1", int(env["IA2_DEMO_PORT"])), timeout=5) as client, \
                client.makefile("rb") as stream:
            # A two-word request at the last register must not modify its first word.
            for tx, (request, expected) in enumerate([
                ("0603ff5555", "0603ff5555"), ("1003ff00020411223344", "9002"),
                ("0303ff0001", "03025555"), ("030006007e", "8303"),
                ("0f03ff00020103", "8f02"), ("0103ff0001", "010100")
            ]):
                pdu = bytes.fromhex(request)
                response = bytes.fromhex(expected)
                client.sendall(struct.pack(">HHHB", tx, 0, len(pdu) + 1, 1) + pdu)
                assert stream.read(7) == struct.pack(">HHHB", tx, 0, len(response) + 1, 1)
                assert stream.read(len(response)) == response


def verify_serial(server, baud):
    """Linux PTYs exercise the real serial driver, framing and idle interval."""
    import os
    import pty
    import select
    import tty

    def crc(frame):
        value = 0xffff
        for byte in frame:
            value ^= byte
            for _ in range(8):
                value = (value >> 1) ^ (0xa001 if value & 1 else 0)
        return value.to_bytes(2, "little")

    master, slave = pty.openpty()
    frames, errors = [], []
    stop = threading.Event()

    def respond():
        last = None
        try:
            while not stop.is_set():
                if not select.select([master], [], [], 0.05)[0]:
                    continue
                packet = os.read(master, 8)
                now = time.monotonic()
                while len(packet) < 8:
                    packet += os.read(master, 8 - len(packet))
                assert crc(packet[:6]) == packet[6:], packet.hex()
                unit, fc, offset, n = struct.unpack(">BBHH", packet[:6])
                assert unit == 13 and (fc, offset) in ((3, 0), (6, 7))
                frames.append((fc, now - last if last is not None else None))
                if fc == 3:
                    # The default gap bridges offsets 0 and 7, including output readback.
                    assert n == 8, (fc, offset, n)
                    data = bytes([13, 3, n * 2]) + bytes([0, 11]) * n
                else:
                    data = packet[:6]
                last = time.monotonic()
                os.write(master, data + crc(data))
        except Exception as error:
            errors.append(error)

    thread = threading.Thread(target=respond, daemon=True)
    try:
        tty.setraw(slave)
        thread.start()
        transport = f'kind="rtu"\nserial_device="{os.ttyname(slave)}"\nbaud_rate={baud}'
        channels = channel("x", 0) + channel("y", 7, "write")
        body = "PROGRAM Main\nVAR x : UINT; y : UINT; END_VAR\ny := y + x;\nEND_PROGRAM\n"
        io = mapping("x") + mapping("y", direction="output")
        with running(server, transport, channels, body, io, unit=13, poll=20) as (call, status):
            call(PROBE, {}, expect=409)
            until(lambda: errors or len(frames) >= 24, "RTU requests")
            if errors:
                raise errors[0]
            assert call(status)["device_health"][0]["healthy"]
    finally:
        stop.set()
        if thread.ident is not None:
            thread.join(1)
        os.close(master)
        os.close(slave)
    assert not errors and {fc for fc, _ in frames} == {3, 6}
    gap = min(delay for _, delay in frames if delay is not None)
    assert gap >= (3.5 * 11 / baud if baud <= 19200 else 0.00175), (baud, gap)
    print(f"Modbus RTU passed (Linux PTY, {baud} baud, minimum gap {gap * 1000:.3f} ms)")


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("run without Python -O")
    server, edge, *web = [Path(arg).resolve(strict=True) for arg in sys.argv[1:]]
    verify_demo(server)
    verify_rtu_port_ownership(server)
    verify_editor_metadata(server)
    verify_probe(server, web[0] if web else None)
    if web:
        verify_channel_edits(server, edge, web[0])
        verify_alarm_ui(edge, web[0])
    verify_schedule(server)
    if sys.platform == "linux":
        for rate in (9600, 115200):
            verify_serial(server, rate)
    for binary in (server, edge):
        verify_tcp_addresses(binary)
        verify_images(binary)
        verify_scaling(binary)
        verify_initial_diagnostics(binary)
        verify_recovery(binary)
        verify_late_write(binary)
        verify_stop_bank(binary)
        verify_fairness(binary)
        print(f"Modbus {binary.name} passed (loopback TCP, process images, recovery)")

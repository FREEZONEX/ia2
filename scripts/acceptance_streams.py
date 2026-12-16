"""Compare a real incremental event stream with the default full stream."""
from contextlib import closing
from http.client import HTTPConnection
import json
import time
import zlib


class Events:
    """Read at most one HTTP chunk per pull, including flushed gzip events."""

    def __init__(self, response, compressed):
        self.response = response
        self.wire = 0
        self.buffer = bytearray()
        expected = "gzip" if compressed else None
        if response.getheader("Content-Encoding") != expected:
            raise RuntimeError(("event content coding", expected, response.getheaders()))
        self.decoder = zlib.decompressobj(31) if compressed else None

    def readline(self):
        if not self.decoder:
            line = self.response.readline()
            self.wire += len(line)
            return line
        pos = 0
        while True:
            end = self.buffer.find(b"\n", pos)
            if end >= 0:
                line = bytes(self.buffer[:end + 1])
                del self.buffer[:end + 1]
                return line
            pos = len(self.buffer)
            chunk = self.response.read1(65536)
            if not chunk:
                if not self.decoder.eof or self.buffer:
                    raise RuntimeError("truncated event stream")
                return b""
            self.wire += len(chunk)
            self.buffer.extend(self.decoder.decompress(chunk))
            if self.decoder.unused_data:
                raise RuntimeError("unexpected bytes after gzip trailer")


def unpack(previous, packet):
    if "vars" in packet:
        return packet
    if (previous is None or packet["base_sequence"] != previous["sequence"]
            or packet["run_id"] != previous["run_id"]
            or packet["sequence"] != previous["sequence"] + 1
            or packet["count"] != len(previous["vars"])):
        raise RuntimeError("delta with no compatible base")
    rows = previous["vars"].copy()
    last = -1
    for i, value in packet["changes"]:
        if i <= last or rows[i]["name"] != value["name"]:
            raise RuntimeError("out-of-order or mismatched row")
        rows[i] = value
        last = i
    return dict(previous, vars=rows, **{k: packet[k] for k in
                ("run_id", "sequence", "timestamp_us", "scan_count", "device_health")})


def compare_streams(addr, edge, run_id, send):
    endpoint = "/events" if edge else "/api/events"

    def subscribe(conn, delta, compressed=False):
        coding = "br, GZip;q=0.9" if compressed else "gzip;q=0, *;q=0.8"
        conn.request("GET", endpoint + ("?delta=true" if delta else ""),
                     headers={"Accept-Encoding": coding})
        r = conn.getresponse()
        if r.status != 200 or not r.headers["Content-Type"].startswith("text/event-stream"):
            raise RuntimeError((endpoint, r.status))
        if "accept-encoding" not in r.getheader("Vary", "").lower():
            raise RuntimeError("missing Vary on event stream")
        return Events(r, compressed)

    def receive(response):
        while True:
            line = response.readline()
            if not line:
                raise RuntimeError("SSE ended before a snapshot")
            if not line.startswith(b"data:"):
                continue
            event = json.loads(line[5:])
            if edge:
                return event
            if event["type"] in ("snapshot", "snapshot_delta"):
                if (event["project"] != "native_writes"
                        or (event["type"] == "snapshot") != ("vars" in event["data"])):
                    raise RuntimeError("incorrect event envelope")
                return event["data"]

    deadline = time.monotonic() + 6
    with closing(HTTPConnection(addr, timeout=5)) as a, closing(HTTPConnection(addr, timeout=5)) as b:
        full = subscribe(a, False)
        diff = subscribe(b, True, compressed=True)
        initial = receive(diff)
        if "vars" not in initial or initial["run_id"] != run_id:
            raise RuntimeError("first event must be a full sample of the active run")
        prior = initial
        exact = receive(full)
        marker = send("write", "right.Narrow", 29)["sample_after"]
        matched = deltas = 0
        observed = False
        while matched < 4 or deltas < 3 or not observed:
            if time.monotonic() > deadline:
                raise RuntimeError(("no matching snapshots", matched, deltas, observed))
            packet = receive(diff)
            prior = unpack(prior, packet)
            while exact["sequence"] < prior["sequence"]:
                exact = receive(full)
            if exact["sequence"] != prior["sequence"]:
                continue
            if exact != prior or exact["run_id"] != run_id:
                raise RuntimeError(("delta reconstruction differs from full sample", prior["sequence"]))
            deltas += int("changes" in packet)
            matched += 1
            if prior["sequence"] > marker:
                value = next(v for v in prior["vars"] if v["name"] == "right.Narrow")
                if value["bits"] != 29 or value["value"] != "29":
                    raise RuntimeError(("write missing from stream", value))
                observed = True
        send("write", "right.Narrow", 0)

    with closing(HTTPConnection(addr, timeout=5)) as c:
        first = receive(subscribe(c, True))
        if first["run_id"] != run_id or "vars" not in first or first["sequence"] <= prior["sequence"]:
            raise RuntimeError("reopening SSE did not restore a full frame")
    print(f"{endpoint} reconstructed {deltas} gzip deltas, matched raw bits, text, quality and metadata, "
          "then reconnected on a full frame.")

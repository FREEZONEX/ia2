"""Two real IDE servers sharing files, independent registries and loopback only."""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, ExitStack
from hashlib import sha256
from http.client import HTTPConnection
import json
import os
import socket
import time
from pathlib import Path
import shutil
from threading import Barrier

from ia2_local import loopback, private_home


def request(client, method, path, body=None, tag=None, allowed=(200,)):
    source = isinstance(body, str)
    headers = {"Content-Type": "text/plain" if source else "application/json"}
    if tag:
        headers["If-Match"] = tag
    if body is not None:
        body = body.encode() if source else json.dumps(body)
    client.request(method, "/api/" + path, body, headers)
    response = client.getresponse()
    data = response.read()
    if response.status not in allowed:
        raise RuntimeError((method, path, response.status, data[:240]))
    if response.status == 503 and b"transaction is busy" not in data:
        raise RuntimeError(f"unexpected service failure {data[:240]}")
    version = response.getheader("X-IA2-Version" if method == "PUT" else "ETag")
    return response.status, version, json.loads(data) if response.status == 200 else None


def digest(path):
    data = b"\x01" + path.read_bytes() if path.is_file() else b"\x00"
    return '"' + sha256(data).hexdigest() + '"'


def check_context(project, reader, writer):
    """Exercise unsaved buffers and a dependent edit through two real IDEs."""
    def verify(source, codes, query=""):
        findings = request(reader, "POST", "check" + query, source)[2]
        if [item["code"] for item in findings] != codes:
            raise RuntimeError(("buffer diagnostics", query, codes, findings))

    # The initial project has just counts.st. Replace it in memory, edit
    # one routine, then change the binding between the two routines.
    target = "?path=counts"
    first = "FUNCTION Measure : DINT Measure := 7; END_FUNCTION"
    second = "FUNCTION Reading : DINT Reading := 3; END_FUNCTION"
    verify(first + "\n" + second, [], target)
    changed = first.replace("7", "TRUE") + "\n" + second
    verify(changed, ["P4100"], target)
    verify(first + " (* moved *) " + second.replace("3", "5"), [], target)
    verify(first + "\n" + second.replace("3", "Measure()"), [], target)
    verify(first.replace("Measure", "Absent") + "\n" + second.replace("3", "Measure()"),
           ["P4012"], target)

    types = "TYPE Point : STRUCT value : DINT; END_STRUCT; END_TYPE"
    globals_ = "VAR_GLOBAL signalValue : DINT; END_VAR"
    helper = "FUNCTION Sample : DINT Sample := 7; END_FUNCTION"
    caller = "FUNCTION Reading : DINT Reading := Sample(); END_FUNCTION"
    sources = {"model": types, "globals": globals_, "helpers": caller + "\n" + helper,
               "second": helper.replace("Sample", "Spare")}
    for slug, text in sources.items():
        (project / "pous" / (slug + ".st")).write_text(text)
    for text in (types, globals_, caller, sources["helpers"]):
        verify(text, [])
    active = "FUNCTION Display : DINT Display := Reading(); END_FUNCTION"
    verify(active, [], "?path=display")
    _, tag, _ = request(writer, "GET", "pous/second")
    _, tag, _ = request(writer, "PUT", "pous/second", helper.replace("Sample", "SAMPLE"), tag)
    verify(active, ["P4013"], "?path=display")
    verify("FUNCTION Independent : DINT Independent := 1; END_FUNCTION", [])
    request(writer, "PUT", "pous/second", sources["second"], tag)
    verify(active, [], "?path=display")
    for slug in sources:
        (project / "pous" / (slug + ".st")).unlink()

    # The disk editor can preserve both length and modification time.
    nested = project / "pous" / "meters" / "saved.st"
    nested.parent.mkdir()
    nested.write_text(helper)
    verify(caller, [], target)
    stamp = nested.stat()
    nested.write_text(helper.replace("Sample", "Hidden"))
    os.utime(nested, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
    verify(caller, ["P4012"], target)
    nested.unlink()
    nested.parent.rmdir()


def round_trip(project, left, right):
    # Create descriptions on disk only. No program or connection is started.
    for kind, body, name in [
        ("hmi", {"path": "overview"}, "hmi/overview.hmi.json"),
        ("devices", {"name": "demo", "protocol": "modbus"}, "devices/demo.toml"),
        ("edges", {"name": "lab", "host": "localhost"}, "edges/lab.toml"),
    ]:
        _, created, _ = request(left, "POST", kind, body)
        if created != digest(project / name):
            raise RuntimeError(f"{kind} returned the wrong creation revision")
    for path, target in [
        ("pous/counts", "pous/counts.st"),
        ("hmi/overview", "hmi/overview.hmi.json"),
        ("devices/demo", "devices/demo.toml"),
        ("edges/lab", "edges/lab.toml"),
        ("tasks", "tasks.toml"),
        ("alarms", "alarms.toml"),
        ("iomap", "iomap.toml"),
        ("northbound", "northbound.toml"),
    ]:
        _, before, content = request(left, "GET", path)
        if before != digest(project / target):
            raise RuntimeError(f"{path} returned a mismatched GET revision")
        if path.startswith("pous/"):
            content = content["source"]
        _, saved, _ = request(right, "PUT", path, content, before)
        _, observed, _ = request(left, "GET", path)
        if saved != digest(project / target) or saved != observed:
            raise RuntimeError(f"{path} returned a mismatched save receipt")


def compete(project, clients, rounds):
    path = "pous/counts"
    target = project / "pous/counts.st"
    gate = Barrier(2, timeout=5)
    conflicts = Counter()

    def write(client, text, tag):
        gate.wait()
        return request(client, "PUT", path, text, tag, allowed=(200, 412, 503))

    with ThreadPoolExecutor(2) as workers:
        for i in range(rounds):
            _, previous, _ = request(clients[0], "GET", path)
            edits = [f"(* revision {i} editor {k} *)\nPROGRAM Main\nEND_PROGRAM\n" for k in range(2)]
            pending = [workers.submit(write, client, text, previous)
                       for client, text in zip(clients, edits)]
            results = [job.result(timeout=8) for job in pending]
            winners = [k for k, result in enumerate(results) if result[0] == 200]
            if len(winners) != 1:
                raise RuntimeError(f"two writers for one base version produced {results}")
            winner = winners[0]
            if target.read_text() != edits[winner] or results[winner][1] != digest(target):
                raise RuntimeError("on-disk winner or response version does not match")
            loser = 1 - winner
            conflicts[results[loser][0]] += 1
            request(clients[loser], "PUT", path, edits[loser], previous, allowed=(412,))
    print(f"Eight document round trips, {rounds} paired writes, one winner each. Conflicts {dict(conflicts)}")


def bounded_reads(home, project, addr, client):
    # Only this temporary project is affected. No program gets started.
    if hasattr(os, "mkfifo"):
        invalid = home / "invalid"
        invalid.mkdir()
        os.mkfifo(invalid / "project.toml")
        request(client, "POST", "projects/open", {"path": str(invalid)}, allowed=(400,))
    path = project / "pous/large.st"
    with path.open("wb") as file:
        file.truncate(16 * 1024 * 1024 + 1)
    request(client, "GET", "pous/large", allowed=(413,))
    source = "PROGRAM Large\nEND_PROGRAM\n"
    path.write_text(source)
    # Exercise the full compiler limit through the same API as the IDE.
    large = source.ljust(4 * 1024 * 1024)
    if request(client, "POST", "check?path=large", large)[2]:
        raise RuntimeError("the maximum-sized ST document was not accepted")
    request(client, "PUT", "pous/large", large)
    request(client, "PUT", "pous/large", large + " ", allowed=(413,))
    if path.read_text() != large:
        raise RuntimeError("oversized PUT changed the saved source")
    # Retain the body buffers by deliberately leaving the responses unread.
    # A seventeenth request must time out without blocking a writer.
    with ExitStack() as stack:
        for _ in range(16):
            peer = stack.enter_context(socket.socket())
            peer.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4096)
            peer.settimeout(6)
            peer.connect(("127.0.0.1", int(addr.split(":")[1])))
            peer.sendall(f"GET /api/pous/large HTTP/1.1\r\nHost: {addr}\r\n\r\n".encode())
            reply = stack.enter_context(peer.makefile("rb"))
            if not reply.readline().startswith(b"HTTP/1.1 200"):
                raise RuntimeError("cannot fill download slots")
        waiting = stack.enter_context(closing(HTTPConnection(addr, timeout=6)))
        waiting.request("GET", "/api/pous/counts")
        time.sleep(0.1)
        writer = stack.enter_context(closing(HTTPConnection(addr, timeout=2)))
        request(writer, "PUT", "pous/large", source)
        response = waiting.getresponse()
        if response.status != 429:
            raise RuntimeError(f"expected download limit, got {response.status}")
        response.read()
    _, version, body = request(client, "GET", "pous/large")
    if body["source"] != source or version != digest(path):
        raise RuntimeError("queued download interfered with saving")
    print("Bounded manifest and source reads, stalled downloads, save and recovery passed.")


def creation(home, client):
    # Locate the private registry written by this exact server. Never assume
    # that the platform's default Documents folder follows HOME.
    registry = next(home.rglob(".ia2-open-projects.json"))
    root = registry.resolve().parent
    if home.resolve() not in root.parents:
        raise RuntimeError("project registry outside temporary home")
    for i, conflict in enumerate(("pous/main.st", "pous/main.ld.json", "tasks.toml", "iomap.toml")):
        name = f"occupied{i}"
        occupied = root / name / conflict
        occupied.parent.mkdir(parents=True)
        occupied.write_text("existing content")
        request(client, "POST", "projects", {"name": name}, allowed=(409,))
        if occupied.read_text() != "existing content" or (root / name / "project.toml").exists():
            raise RuntimeError(f"project creation overwrote {conflict}")
    request(client, "POST", "projects", {"name": "empty"})
    _, _, projects = request(client, "GET", "projects")
    if [p["name"] for p in projects].count("empty") != 1:
        raise RuntimeError(f"ambiguous project listing {projects}")
    request(client, "POST", "projects/close", {})


def screens(server, edge):
    """Same project bytes on a live IDE and a deployed panel, with no devices."""
    with private_home() as (home, env):
        root = shutil.copytree(Path(__file__).resolve().parents[1] / "examples/sim_smoke", home / "sample")
        folder = root / "hmi"
        folder.mkdir(exist_ok=True)
        page = folder / "line.hmi.json"
        with (loopback([server], env) as ide_addr,
              loopback([edge, "--project-dir", root, "--state-dir", home / "state"], env) as addr,
              closing(HTTPConnection(ide_addr, timeout=10)) as ide,
              closing(HTTPConnection(addr, timeout=10)) as panel):
            request(ide, "POST", "projects/open", {"path": str(root)})
            _, _, doc = request(ide, "POST", "hmi", {"path": "line", "title": "Line A"})
            # Restore timestamps on same-size edits to exercise content identity.
            issued = page.stat()
            for title in ("Line A", "Line B", "Line A"):
                doc["title"] = title
                page.write_text(json.dumps(doc))
                os.utime(page, ns=(issued.st_atime_ns, issued.st_mtime_ns))
                for client in (ide, panel):
                    _, _, rows = request(client, "GET", "hmi")
                    _, tag, screen = request(client, "GET", "hmi/line")
                    if rows != [{"path": "line", "title": title, "level": 2}] or screen != doc:
                        raise RuntimeError(("stale HMI", rows, screen))
                    if client is ide and tag != digest(page):
                        raise RuntimeError("screen has the wrong ETag")

            # Header alone is insufficient. A broken child invalidates the entry.
            broken = folder / "broken.hmi.json"
            broken.write_text(json.dumps({**doc, "root": {"id": "root", "type": "unknown"}}))
            rows = request(ide, "GET", "hmi")[2]
            if rows[0] != {"path": "broken", "title": "broken", "level": 0}:
                raise RuntimeError(("lost editable broken screen", rows))
            if request(panel, "GET", "hmi")[2] != rows[1:]:
                raise RuntimeError("broken screen reached the panel index")
            request(ide, "GET", "hmi/broken", allowed=(400,))
            request(panel, "GET", "hmi/broken", allowed=(500,))

            # Four sparse unreadable files still consume the 64 MiB budget.
            for i in range(4):
                with (folder / f"blank{i}.hmi.json").open("wb") as handle:
                    handle.truncate(16 * 1024 * 1024)
            for client in (ide, panel):
                request(client, "GET", "hmi", allowed=(413,))
                if request(client, "GET", "hmi/line")[2] != doc:
                    raise RuntimeError("an over-budget catalog blocked a single screen")
            request(ide, "POST", "project/validate", {}, allowed=(413,))
            for path in folder.glob("blank*.hmi.json"):
                path.unlink()
            broken.unlink()
            if request(panel, "GET", "hmi")[2] != rows[1:]:
                raise RuntimeError("catalog did not recover")
    print("IDE and edge HMI content, invalidation, broken documents and bounded catalog passed.")


def assets(server, edge):
    with private_home() as (home, env):
        project = shutil.copytree(Path(__file__).resolve().parents[1] / "examples/sim_smoke", home / "ui")
        env["RUST_LOG"] = "error,tower_http::trace=off"
        web = home / "web"
        (web / "assets").mkdir(parents=True)
        (web / "index.html").write_bytes(b"editor")
        (web / "hmi.html").write_bytes(b"panel")
        js = web / "assets/main.js"
        js.write_bytes(b"var demo=true;")

        def fetch(client, path, expected, method="GET", **headers):
            client.request(method, path, headers=headers)
            response = client.getresponse()
            data = response.read()
            if response.status != expected:
                raise RuntimeError((path, response.status, data[:200]))
            return data, response

        with (loopback([server, "--static-dir", web], env) as ide_url,
              loopback([edge, "--project-dir", project, "--state-dir", home / "state",
                        "--static-dir", web], env) as panel_url,
              closing(HTTPConnection(ide_url, timeout=3)) as ide,
              closing(HTTPConnection(panel_url, timeout=3)) as panel):
            for client in (ide, panel):
                fetch(client, "/api/typo", 404)
                fetch(client, "/assets/absent.js", 404)
                body, head = fetch(client, "/assets/main.js", 200, "HEAD")
                if body or head.getheader("Content-Length") != "14":
                    raise RuntimeError("incorrect asset metadata")
                body, partial = fetch(client, "/assets/main.js", 206, Range="bytes=1-3")
                if body != b"ar " or partial.getheader("Content-Range") != "bytes 1-3/14":
                    raise RuntimeError("incorrect asset range")
                fetch(client, "/assets/main.js", 304, **{"If-None-Match": head.getheader("ETag")})
            # A bookmark keeps the same URL across upgrades and rollbacks.
            # Exercise the response pair a browser caches, then replace both
            # entry files with an older build while the hosts stay up.
            bookmarks = []
            for client, routes, expected in (
                (ide, ("/", "/index.html", "/settings", "/?project=observer"), b"editor"),
                (ide, ("/hmi.html",), b"panel"),
                (panel, ("/hmi", "/hmi/", "/hmi/screen", "/hmi.html"), b"panel"),
            ):
                for route in routes:
                    body, first = fetch(client, route, 200)
                    if body != expected or first.getheader("Cache-Control") != "no-cache":
                        raise RuntimeError(("stale or incorrect entry", route))
                    validators = {"If-None-Match": first.getheader("ETag"),
                                  "If-Modified-Since": first.getheader("Last-Modified")}
                    _, same = fetch(client, route, 304, **validators)
                    if same.getheader("Cache-Control") != "no-cache":
                        raise RuntimeError(("lost revalidation policy", route))
                    bookmarks.append((client, route, expected, validators))
            for page, body in (("index.html", b"EDITOR"), ("hmi.html", b"PANEL")):
                (web / page).write_bytes(body)
                os.utime(web / page, (1700000000, 1700000000))
            for client, route, expected, validators in bookmarks:
                if fetch(client, route, 200, **validators)[0] != expected.upper():
                    raise RuntimeError(("rollback served a stale page", route))
            for client, path, route, refused in (
                (ide, web / "index.html", "/settings", 500),
                (panel, web / "hmi.html", "/hmi/screen", 404),
                (panel, web / "assets/late.js", "/assets/late.js", 404),
                (ide, web / "assets/late.js", "/assets/late.js", 404),
            ):
                path.unlink(missing_ok=True)
                if hasattr(os, "mkfifo"):
                    os.mkfifo(path)
                    fetch(client, route, refused)
                    path.unlink()
                    path.symlink_to(js)
                    fetch(client, route, refused)
                    path.unlink()
                else:
                    # A directory is not a file. No Developer Mode needed.
                    path.mkdir()
                    fetch(client, route, refused)
                    path.rmdir()
                path.write_bytes(b"updated")
                if fetch(client, route, 200)[0] != b"updated":
                    raise RuntimeError("asset did not recover")
    print("IDE and panel served browser entries, ranges and revalidation and refused special files.")


def verify(server, rounds=16):
    with private_home() as (home, a), private_home() as (_, b):
        project = home / "native_alarms"
        shutil.copytree(Path(__file__).resolve().parents[1] / "examples/native_alarms", project)
        a["RUST_LOG"] = b["RUST_LOG"] = "error,tower_http::trace=off"
        with (loopback([server], a) as first, loopback([server], b) as second,
              closing(HTTPConnection(first, timeout=6)) as left,
              closing(HTTPConnection(second, timeout=6)) as right):
            for client in left, right:
                request(client, "POST", "projects/open", {"path": str(project)})
            check_context(project, left, right)
            round_trip(project, left, right)
            compete(project, (left, right), rounds)
            bounded_reads(home, project, first, left)
            creation(home, left)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("server", type=Path)
    parser.add_argument("rounds", type=int, nargs="?", default=16)
    parser.add_argument("--edge", type=Path)
    args = parser.parse_args()
    binary = args.server.resolve(strict=True)
    verify(binary, args.rounds)
    if args.edge:
        screens(binary, args.edge.resolve(strict=True))
        assets(binary, args.edge.resolve(strict=True))

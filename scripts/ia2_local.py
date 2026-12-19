"""Private loopback server for the offline acceptance run and HTTP benchmark."""
import argparse
from contextlib import contextmanager
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import re
import queue
import signal
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time


def requests(client):
    def request(path, body=None, *, expect=200):
        client.request("POST" if body is not None else "GET", path,
                       json.dumps(body) if body is not None else None,
                       {"Content-Type": "application/json", "X-IA2-Origin": "cs"})
        response = client.getresponse()
        data = response.read()
        if response.status != expect:
            raise RuntimeError((path, response.status, data[:250]))
        return json.loads(data) if expect == 200 else data
    return request


def wait_port(proc, log):
    """Read a complete announcement from a child whose output goes to disk."""
    deadline = time.monotonic() + 15
    while proc.poll() is None and time.monotonic() < deadline:
        match = re.search(r"^IA2_LISTEN_ADDR=127\.0\.0\.1:(\d{1,5})\n", log.read_text(errors="replace"), re.M)
        if match and 0 < int(match[1]) <= 65535:
            return int(match[1])
        time.sleep(0.05)
    reason = "timeout" if proc.poll() is None else f"exit {proc.returncode}"
    raise RuntimeError(f"No loopback port ({reason}). {log.read_text(errors='replace')[-1000:]}")


@contextmanager
def loopback(command, env):
    with serving(command, env) as (address, _):
        yield address


def announced_address(stream, *, portable=False):
    # Windows selectors only support sockets. Bound the complete line read
    # on all hosts, including the case of a partially written announcement.
    lines = queue.Queue(maxsize=1)
    threading.Thread(target=lambda: lines.put(stream.readline(128)), daemon=True).start()
    try:
        announcement = lines.get(timeout=20).strip()
    except queue.Empty:
        raise TimeoutError("timed out starting IA2") from None
    pattern = r"http://(127\.0\.0\.1:\d{1,5})/" if portable else r"IA2_LISTEN_ADDR=(127\.0\.0\.1:\d{1,5})"
    match = re.fullmatch(pattern, announcement)
    if not match or not 0 < int(match[1].split(":")[1]) <= 65535:
        raise RuntimeError(f"unexpected listener: {announcement}")
    return match[1]


@contextmanager
def serving(command, env, *, expected_exit=0, portable=False):
    args = command if portable else [*command, "--bind", "127.0.0.1:0"]
    with subprocess.Popen(args, cwd=env["HOME"], env=env,
                          stdout=subprocess.PIPE, text=True, encoding="utf-8",
                          creationflags=subprocess.CREATE_NEW_PROCESS_GROUP if os.name == "nt" else 0) as proc:
        try:
            yield announced_address(proc.stdout, portable=portable), proc
        finally:
            try:
                if proc.poll() is None:
                    # TerminateProcess never reaches the RETAIN shutdown path.
                    if os.name == "nt":
                        proc.send_signal(signal.CTRL_BREAK_EVENT)
                    else:
                        proc.terminate()
                proc.wait(timeout=8)
            except (subprocess.TimeoutExpired, OSError) as error:
                proc.kill()
                proc.wait()
                raise RuntimeError(f"{command[0]} did not shut down cleanly") from error
        if proc.returncode != expected_exit:
            raise RuntimeError(f"{command[0]} exited with {proc.returncode}")


@contextmanager
def private_home():
    """Exclude local configuration and user-controlled device defaults."""
    with tempfile.TemporaryDirectory(prefix="ia2-local-") as tmp:
        env = {k: v for k, v in os.environ.items() if not k.startswith("IA2_")}
        env.pop("LSP_LAUNCHER", None)
        env.update(HOME=tmp, XDG_CONFIG_HOME=tmp, XDG_DATA_HOME=tmp,
                   IA2_PRINT_LISTEN_ADDR="1", DEMO_MODBUS_ADDR="", RUST_LOG="error",
                   IA2_ACCEPTANCE_HOME=tmp)
        if os.name == "nt":
            # Playwright supplies a private browser profile. Replacing Known
            # Folder environment variables breaks the installed browser.
            env["IA2_HOME"] = tmp
        yield Path(tmp), env


def prepare_browser(env):
    """Use a private profile with the browser installed by the caller."""
    env["IA2_ACCEPTANCE_WEB"] = "1"
    if os.name == "nt":
        env["IA2_WINDOWS_BROWSER"] = os.environ.get("IA2_WINDOWS_BROWSER", "msedge")
    if "PLAYWRIGHT_BROWSERS_PATH" not in env:
        cache = (Path.home() / "Library/Caches" if sys.platform == "darwin"
                 else Path(os.environ.get("XDG_CACHE_HOME", Path.home() / ".cache")))
        env["PLAYWRIGHT_BROWSERS_PATH"] = str(cache / "ms-playwright")
    if output := os.environ.get("IA2_BROWSER_EVIDENCE_DIR"):
        env["IA2_BROWSER_EVIDENCE_DIR"] = output


@contextmanager
def isolated(server, static_dir=None, *, demo=False):
    server = server.resolve(strict=True)
    with private_home() as (home, env):
        tools = home / "tools"
        tools.mkdir()
        proxy = tools / "ssh"
        shutil.copyfile(Path(__file__).with_name("acceptance-ssh.py"), proxy)
        proxy.chmod(0o700)
        env["PATH"] = os.pathsep.join((str(tools), str(server.parent), os.environ["PATH"]))
        command = [server]
        if demo:
            command.extend(["--demo-modbus-addr", "127.0.0.1:0"])
        if static_dir:
            command.extend(["--static-dir", static_dir])
            prepare_browser(env)
        with loopback(command, env) as addr:
            conn = HTTPConnection(addr, timeout=10)
            conn.request("GET", "/api/projects/open-list")
            response = conn.getresponse()
            projects = json.loads(response.read())
            conn.close()
            if response.status != 200 or projects.get("projects") != []:
                raise RuntimeError("an empty workspace is required")
            if demo:
                conn = HTTPConnection(addr, timeout=10)
                conn.request("GET", "/health")
                status = conn.getresponse()
                bound = json.loads(status.read())["demo_modbus_addr"]
                conn.close()
                host, port = bound.rsplit(":", 1)
                if status.status != 200 or host != "127.0.0.1" or not 1 <= int(port) <= 65535:
                    raise RuntimeError(f"missing private demo listener: {bound}")
                env["IA2_DEMO_PORT"] = str(int(port))
            yield addr, env


if __name__ == "__main__":
    root = Path(__file__).resolve().parent.parent
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("profile", choices=["debug", "release"], default="debug", nargs="?")
    parser.add_argument("--web", action="store_true", help="exercise the built IDE and live WebSocket")
    args = parser.parse_args()
    profile = args.profile
    target = Path(os.environ.get("CARGO_TARGET_DIR", root / "target"))
    binaries = (target / profile).resolve()
    for name in ("server", "cs", "ia2-runtime", "lsp-launcher"):
        if not (binaries / name).is_file() or not os.access(binaries / name, os.X_OK):
            raise RuntimeError(f"missing {profile} binary {binaries / name}")
    with isolated(binaries / "server", root / "apps/web/dist" if args.web else None, demo=True) as (address, context):
        context["IA2_ACCEPTANCE_SERVER"] = address
        context["SRV"] = "http://" + address
        # Reserve an unlistened port for the offline-device alarm. Keep it
        # bound so another local service cannot answer that fixture's polls.
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as unavailable:
            unavailable.bind(("127.0.0.1", 0))
            context["IA2_UNAVAILABLE_PORT"] = str(unavailable.getsockname()[1])
            subprocess.run([binaries / "cs", "--server", context["SRV"], "agent", "run",
                            "--label", "IA2 native acceptance", "--", "bash",
                            "scripts/native-acceptance.sh"], check=True, env=context,
                           cwd=root, timeout=180)

    subprocess.run([sys.executable, "-B", "scripts/acceptance_documents.py",
                    binaries / "server", "--edge", binaries / "ia2-runtime"],
                   check=True, cwd=root, timeout=40)
    subprocess.run([sys.executable, "-B", "scripts/acceptance_tunnels.py", binaries / "server"],
                   check=True, cwd=root, timeout=40)
    subprocess.run([sys.executable, "-B", "scripts/acceptance_publication.py",
                    binaries / "server", binaries / "ia2-runtime"],
                   check=True, cwd=root, timeout=60)
    subprocess.run([sys.executable, "-B", "scripts/acceptance_forces.py",
                    binaries / "server", binaries / "ia2-runtime"],
                   check=True, cwd=root, timeout=40)
    subprocess.run([sys.executable, "-B", "scripts/acceptance_watchdog.py",
                    binaries / "server", binaries / "ia2-runtime"],
                   check=True, cwd=root, timeout=40)
    subprocess.run([sys.executable, "-B", "scripts/acceptance_modbus.py",
                    binaries / "server", binaries / "ia2-runtime",
                    *([root / "apps/web/dist"] if args.web else [])],
                   check=True, cwd=root, timeout=90)
    subprocess.run([sys.executable, "-B", "scripts/acceptance_shutdown.py",
                    binaries / "server", binaries / "ia2-runtime"],
                   check=True, cwd=root, timeout=40)

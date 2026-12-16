"""A private install, real tar and two local runtimes. No SSH or service manager."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import shlex
import shutil
import sys
import tempfile
import time
from urllib.parse import urlsplit


def local_command(home):
    # This file replaces SSH only for this process. The shell gets a
    # private command directory with no sudo, systemctl or ssh executable
    # from the host. The two service stand-ins cannot start anything.
    root = home / "install"
    if (not home.name.startswith("ia2-local-") or home != Path.home()
            or sys.argv[-2] != "fixture.invalid" or not (home / "local").is_dir()):
        sys.exit("unexpected target")
    cmd = sys.argv[-1]
    args = shlex.split(cmd)
    if len(args) == 3 and args[:2] == ["bash", "-c"] and args[2].startswith(f"set -euo pipefail\nINSTALL_DIR='{root}'\nPROJECT='project'\n"):
        os.chdir(home)
        os.execve("/bin/bash", args,
                  {"PATH": str(home / "local"), "HOME": str(home)})
    if cmd.startswith("systemctl show ia2 "):
        print("ActiveState=active")
        print(f"ExecStart={{ argv[]={root}/current/runtime --project-dir {root}/current/project ; }}")
        return
    url = urlsplit(args[-1])
    if args[0] != "curl" or (url.path, url.query) != ("/status", "view=panel"):
        sys.exit("unrecognized local command")
    port = int((home / "live").read_text())
    with (home / "reads").open("a") as f:
        print(port, file=f)
    # Even a minimal offline image can verify the version transition.
    # The separate proxy fixture exercises real curl when installed.
    if not shutil.which("curl"):
        with closing(HTTPConnection("127.0.0.1", port, timeout=3)) as client:
            client.request("GET", "/status?view=panel")
            response = client.getresponse()
            sys.stdout.buffer.write(response.read() + f"\n{response.status}".encode())
        return
    args[-1] = f"http://127.0.0.1:{port}/status?view=panel"
    os.execvp("curl", ["curl", "-q", "--noproxy", "*", *args[1:]])


def executable(path, body):
    path.write_text(body)
    path.chmod(0o700)


def commands(home):
    local = home / "local"
    local.mkdir()
    for cmd in "date mkdir mktemp rm chmod tee tail tar cat cmp mv cp ln readlink basename rmdir sleep touch".split():
        (local / cmd).symlink_to(shutil.which(cmd))
    if flock := shutil.which("flock"):
        (local / "flock").symlink_to(flock)
    if sys.platform == "darwin":
        (local / "mv").unlink()
        executable(local / "mv", f'''#!{sys.executable}
import os, sys
if sys.argv[1] == "-Tf":
    os.replace(sys.argv[2], sys.argv[3])
else:
    os.execv("/bin/mv", sys.argv)
''')
    executable(local / "systemctl", '''#!/bin/sh
if [ "$1" = is-enabled ]; then exit 0; fi
[ "$*" = "show ia2 --value -p ActiveState -p Job" ] || exit 2
if [ -f "$HOME/stop-state" ]; then cat "$HOME/stop-state"; else echo inactive; fi
''')
    executable(local / "sudo", '''#!/bin/sh
[ "$1 $2 $4" = "-n systemctl ia2" ] || exit 2
echo "$3" >> "$HOME/actions"
if [ "$3" = stop ]; then
  [ ! -e "$HOME/deny-stop" ] && [ ! -e "$HOME/deny-cancel" ]
  exit $?
fi
[ "$3" = restart ] || exit 2
if [ -f "$HOME/deny-after-restart" ]; then
  touch "$HOME/deny-cancel"
  exit 1
fi
if [ -f "$HOME/hold" ]; then
  touch "$HOME/blocked"
  n=0
  while [ -f "$HOME/hold" ] && [ "$n" -lt 600 ]; do sleep .02; n=$((n+1)); done
  exit 1
fi
exit 0
''')
    # Simulate a producer which emitted a complete-looking archive
    # before reporting a read error. Never execute a bundled runtime.
    tools = home / "tools"
    tar = shlex.quote(shutil.which("tar"))
    executable(tools / "tar", f'''#!/bin/sh
if [ "$1" = "-cf" ] && [ -f "$HOME/pack-error" ]; then
  {tar} "$@"
  exit 73
fi
exec {tar} "$@"
''')
    executable(tools / "ssh", "#!/usr/bin/env python3\n" + Path(__file__).read_text())


def wait_for(predicate):
    until = time.monotonic() + 12
    while not predicate():
        if time.monotonic() >= until:
            raise RuntimeError("version handover timed out")
        time.sleep(.02)


def verify(server, runtime):
    from acceptance_documents import request
    from ia2_local import isolated, loopback

    with isolated(server) as (address, env):
        home = Path(env["HOME"])
        commands(home)
        root = home / "install"
        old = root / "versions" / "prior"
        old.mkdir(parents=True)
        executable(old / "runtime", "#!/bin/sh\nexit 73\n")
        current = root / "current"
        current.symlink_to(old)
        src = shutil.copytree("examples/native_alarms", home / "source")
        shutil.copytree(src, old / "project")
        (old / "web").mkdir()
        (old / "web/hmi.html").write_text("prior")
        path = "edges/check"
        with closing(HTTPConnection(address, timeout=6)) as client:
            request(client, "POST", "projects/open", {"path": str(src)})
            edge = request(client, "POST", "edges", {"name": "check", "host": "fixture.invalid"})[2]
            request(client, "PUT", path, {**edge, "install_dir": str(root)})

        def publish(endpoint=address):
            with closing(HTTPConnection(endpoint, timeout=30)) as client:
                return request(client, "POST", path + "/deploy", {})[2]

        def observe(endpoint, version):
            with closing(HTTPConnection(endpoint, timeout=3)) as client:
                for view in ("/status", "/status?view=panel"):
                    client.request("GET", view)
                    result = json.loads(client.getresponse().read())
                    if result["deployment_version"] != version:
                        raise RuntimeError((version, result["deployment_version"]))
                client.request("GET", "/hmi")
                if client.getresponse().read().decode() != version:
                    raise RuntimeError("panel switched under the loaded project")

        # The override names an exact artifact. Keep one server alive
        # while it goes from missing to truncated to a foreign CPU.
        override = home / "edge binary"
        probe = dict(env, IA2_RUNTIME_BIN=str(override), XDG_CONFIG_HOME=str(home / "probe"))
        actions = home / "actions"
        with loopback([server], probe) as other:
            with closing(HTTPConnection(other, timeout=6)) as client:
                request(client, "POST", "projects/open", {"path": str(src)})

            def rejected(reason):
                reply = publish(other)
                if (reply["ok"] or reply["version"] or reply.get("health") is not None
                        or reason not in reply["log"] or current.resolve() != old.resolve()
                        or actions.exists() or set((root / "versions").iterdir()) != {old}):
                    raise RuntimeError(reply)
            rejected("IA2_RUNTIME_BIN")
            with runtime.open("rb") as stream:
                override.write_bytes(stream.read(1024))
            rejected("IA2_RUNTIME_BIN")
            if sys.platform.startswith("linux"):
                shutil.copyfile(runtime, override)
                with override.open("r+b") as stream:
                    stream.seek(18)  # ELF e_machine, neither host can match this value.
                    stream.write(b"\xff\xff")
                rejected("ELF architecture mismatch")
                # Cross-built test binaries may run through translation.
                # The remote script still targets the local shell's ABI.
                override.unlink()
                override.symlink_to(runtime)
                def target(path):
                    with path.open("rb") as stream:
                        header = stream.read(20)
                    return header[:6], header[18:20]
                if target(runtime) != target(Path("/bin/bash")):
                    rejected("ELF architecture mismatch")
                else:
                    (home / "deny-stop").touch()
                    reply = publish(other)
                    if (reply["ok"] or "stop failed before activation" not in reply["log"]
                            or actions.read_text().splitlines() != ["stop"] or current.resolve() != old):
                        raise RuntimeError(reply)
                    (home / "deny-stop").unlink()
                    actions.unlink()

        (home / "pack-error").touch()
        failure = publish()
        if (failure["ok"] or current.resolve() != old.resolve()
                or "incomplete archive transfer" not in failure["log"]):
            raise RuntimeError(failure)
        (home / "pack-error").unlink()
        (home / "deny-stop").touch()
        refusal = publish()
        if (refusal["ok"] or "stop failed before activation" not in refusal["log"]
                or current.resolve() != old.resolve() or actions.read_text().splitlines() != ["stop"]
                or list(root.glob(".current.new.*"))):
            raise RuntimeError(refusal)
        (home / "deny-stop").unlink()
        actions.unlink()
        # A successful stop job can still leave a failed service or a job.
        for status in ("failed", "inactive\n124", ""):
            (home / "stop-state").write_text(status)
            refusal = publish()
            if (refusal["ok"] or "system unit failed" not in refusal["log"]
                    or current.resolve() != old.resolve() or actions.read_text().splitlines() != ["stop"]
                    or list(root.glob(".current.new.*")) or set((root / "versions").iterdir()) != {old}):
                raise RuntimeError(refusal)
            actions.unlink()
        (home / "stop-state").unlink()
        with ThreadPoolExecutor(max_workers=1) as pool:
            hold = home / "hold"
            hold.touch()
            losing = pool.submit(publish)
            try:
                wait_for((home / "blocked").is_file)
                conflict = publish()
                if conflict["ok"] or "status 4" not in conflict["log"]:
                    raise RuntimeError(conflict)
            finally:
                hold.unlink()
            result = losing.result()
            handover = ["stop", "restart", "stop"]
            if (result["ok"] or "ROLLED_BACK=" not in result["log"] or current.resolve() != old.resolve()
                    or actions.read_text().splitlines() != handover):
                raise RuntimeError(result)
            actions.unlink()
            (home / "deny-after-restart").touch()
            refusal = publish()
            if (refusal["ok"] or "stop unconfirmed" not in refusal["log"]
                    or "ROLLED_BACK=" in refusal["log"] or current.is_symlink() or current.exists()
                    or not (old / "runtime").exists() or actions.read_text().splitlines() != handover):
                raise RuntimeError(refusal)
            for marker in ["deny-after-restart", "deny-cancel", "actions"]:
                (home / marker).unlink()
            current.symlink_to(old)

            args = [runtime, "--project-dir", current / "project", "--static-dir", current / "web"]
            reads = home / "reads"
            with loopback(args, env) as before:
                port = before.rsplit(":", 1)[-1]
                (home / "live").write_text(port)
                pending = pool.submit(publish)
                wait_for(lambda: pending.done() or (reads.exists() and len(reads.read_text().splitlines()) >= 3))
                if pending.done():
                    raise RuntimeError(f"accepted stale scan progress: {pending.result()}")
                selected = current.resolve()
                (selected / "web/hmi.html").write_text(selected.name)
                observe(before, "prior")
                with loopback([*args, "--state-dir", home / "new-state"], env) as after:
                    new_port = after.rsplit(":", 1)[-1]
                    observed = home / "next"
                    observed.write_text(new_port)
                    observed.replace(home / "live")
                    result = pending.result(timeout=8)
                    observe(after, selected.name)
                    if (not result["ok"] or result["health"]["state"] != "running"
                            or result["version"] != selected.name
                            or reads.read_text().splitlines().count(new_port) < 2):
                        raise RuntimeError(result)
        if actions.read_text().splitlines() != ["stop", "restart"]:
            raise RuntimeError("unexpected service handover sequence")
        print("Runtime selection, transfer, stop refusal, concurrent install, restart cancellation, rollback and live version checks passed.")


if __name__ == "__main__":
    if Path(__file__).name == "ssh":
        local_command(Path(os.environ["IA2_ACCEPTANCE_HOME"]))
    else:
        # Exercise project-only handover independently of sibling auto-discovery.
        # The explicit binary cases use the original runtime via a symlink.
        with tempfile.TemporaryDirectory(prefix="ia2-publication-") as raw:
            directory = Path(raw) / "bin"
            directory.mkdir()
            server = shutil.copy2(Path(sys.argv[1]).resolve(), directory / "server")
            verify(server, Path(sys.argv[2]).resolve())

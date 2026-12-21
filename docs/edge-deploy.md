# Edge deployment

How to ship an IA2 project to a Linux edge box and use the IDE
for online debugging against it.

Run `ia2-runtime --version` to inspect the version and embedded source
commit offline. It exits without opening a project or contacting a device.

## Windows host

The portable ZIP starts a local IDE on an ephemeral loopback port. The
console prints the address. Launching `IA2.exe` without arguments reuses
that server for the same folder. Closing a tab leaves it running. Stop the
project and use Ctrl+C in the console for an orderly shutdown. Forced process
termination cannot complete a final RETAIN save or output confirmation.

Quit IA2 before copying the whole `state` directory to a new extraction.
Startup restores projects under `state` relative to the new location.
External projects retain their absolute paths. Restoring the open tabs
does not start any controller.

The Windows bundle includes `bin/ia2-runtime.exe` for local operation.
The Linux deployment flow still requires a **Linux** runtime built for the
edge CPU. Do not upload the Windows executable as the Linux service.
Use `nic = "_sim"` for EtherCAT on Windows. A physical NIC is rejected.
Modbus TCP was exercised on loopback. A Windows serial adapter, RS-485 bus
and hardware timing require separate validation.

## What this is

The IDE has three top-level concepts:

| | What it represents |
| --- | --- |
| **POUs** | Your ST source files. One `.st` file can hold one or more PROGRAM / FUNCTION_BLOCK / FUNCTION declarations. |
| **Devices** | Things your program talks to over a bus or network (Modbus, EtherCAT, OPC UA) |
| **Edges** | Linux boxes where the program runs in production |

Edges are deploy targets, not runtime peers. The IDE never opens a network
port to one directly — every interaction goes through SSH. You add an
`~/.ssh/config` entry for the edge, list it in the project, click Deploy,
and the IDE bundles the project + a runtime binary, scp's it over,
atomically swaps the live version, and restarts the systemd unit.

The runtime claims its HTTP listening socket before starting device connections
or creating its state directory. If the address cannot be bound (for example,
another instance already holds the port), it exits with a `binding ...` error
without touching devices. Binding successfully is not proof of healthy devices;
check `/health` and `/status` after startup. The process installs its
shutdown listeners before reporting the bound address. It loads historical
samples and alarm definitions before starting the scan.

On macOS the IDE server and edge runtime request a 256 KiB TCP send
buffer on each accepted HTTP connection. This limits the amount queued
per reader during simultaneous large snapshot transfers. The host logs
a warning and keeps the system setting if the request fails. There is
no change to machine-wide network settings. For continuous monitoring
use [incremental events](api.md#incremental-event-streams) and check
sequence numbers. Slow subscribers can skip samples.

On SIGINT, SIGTERM or `POST /stop` the runtime closes HTTP streams and
starts scan teardown immediately. HTTP requests can finish for up to
one second in parallel. A successful `/stop` response acknowledges the
request only. The runtime exits with code 74 if teardown takes more
than seven seconds, an adapter reports a cleanup failure, or the final
RETAIN attempt fails, times out or lacks directory sync confirmation.
Check the final RETAIN receipt and the results for each adapter even
on a clean exit. A trap can discard a partial scan and skip its save.

During initial device discovery Stop skips the remaining devices. It can
interrupt a Modbus TCP connection or seed read before that adapter starts
its poller. Other in-flight connects and reconnect workers retain ownership
of any adapter they create through cleanup. Startup fault reporting can
precede this cleanup. Check device feedback independently.

A direct edge client can bind a request to the `run_id` it read from
`/events` or `/status`. Send `X-IA2-Run-Id` on the request, including on
`/write`, `/force`, `/stop` or an alarm acknowledgment. A replacement
runtime on the same port returns 409 for the old ID. Reload the state
and have the operator review the action again. The header grants no
permissions. The IDE forwards this check on debug operations and alarm
acknowledgments. Use matching CLI, IDE and runtime versions. The CLI
binds `--edge` write and force operations to the run that supplied the
variable type. A missing run ID or matching snapshot blocks those actions.

`/write` and `/force` accept the same [debug values](api.md#debug-values)
as the IDE. Use an explicit typed string for exact wide values, for
example `{"name":"parts","value":"ULINT#9007199254740993"}`. Audit
`requested` and `applied` retain the typed representation. A receipt
confirms VM application or force registration. Verify actual feedback
separately.

Pause stops program execution while adapter workers keep running. Variable
writes and due pulse resets still update the VM. Force commands register
overrides that apply on the next scan. In timer-driven mode, adapters may
hold the last output values, and output synchronization resumes with `resume`
or `step`. With a bus clock, pause or step latches normal outputs off until
restart. Stopping the program runs the failsafe pass in either mode.

Instances assigned to one timer task share a release time. After a miss,
the next release is one period after the last program in the task
finishes. Snapshots and checkpoints are taken between rounds. Timing
and watchdog counts are maintained for each instance.

On a timer clock, `step N` executes **each scheduled instance** once per
round, then pauses. The first round is due immediately and subsequent
rounds use the shortest task period. Timers still measure elapsed time.
A new step request replaces the remaining count, even for the same N.
Zero requests pause. The response reports mode at dispatch, not completion.
Check mode and the resulting values before relying on the outcome.

For a retained slot, periodic and final samples taken during a pending
pulse store its reset value (zero). A later accepted plain write cancels
the reset and is sampled normally. A force takes over when applied on
a scan. Registering or canceling a force while paused leaves the pending
reset intact. An earlier durable checkpoint remains unchanged.

## Compiler and monitoring compatibility

The IDE and edge use [the same Rust engine](adr/0003-native-engine.md).
Build the matching Linux binary for the target. Reusing a previous runtime
can change compilation, execution and the set of persistent keys. Before
upgrading, save the project and a verified checkpoint, and check private FB
retention against the [recovery matrix](retain-recovery.md). An old binary
may omit those fields on rollback. Retained arrays and structures use
qualified scalar keys in schema 3. Older compilers can reject these
declarations. Keep the previous source, runtime and matching checkpoint
together for rollback.

On a VM trap or budget interruption, `/status` can include a
[versioned call stack](api.md#vm-fault-locations). `/health` keeps the
short `fault` message. Match the deployed source ETag before using
coordinates in a local checkout. A first-scan fault can leave
`last_snapshot` null. The optional `fault_trace.operation` shows the
operands at the fault even in that case. Capture the report before
replacing the process.

Direct clients can request [gzip for live samples](api.md#compression-of-live-samples).
The attached IDE reads `/events` through the tunnel and requests incremental
samples. Keep response buffering off on any intermediary. Use
`/status?view=panel` for status indicators. Full status can still include
large retained-state and force lists even if the sample compresses well.

Scheduled preflight checks device definitions, mappings and alarms against
the compiled public tags. A tag shared across instances is published as
`instance.variable`. Alarm names are case sensitive. `/status` reports
`last_scan_us` and `max_scan_us` for active rounds. Check `snapshot_dropped`
and `history_persist_dropped` on `/health` or `/status`. The first counts
frames missed before rendering. The second counts background disk rows
lost to queue pressure or failed writes. A healthy live feed can coexist
with missing durable history. Verify `snapshot_tap` and retained write
receipts separately.

Use [`GET /timing`](api.md#scan-timing-by-instance) or
`cs get edges/<name>/timing` through the IDE to distinguish a
late start from a long dispatch. Each row identifies the instance,
task, period and priority. Compare the two distributions and
`deadline_misses` within one `run_id`. Synchronized cycles have no
timer start-delay measurement. A successful request gives no evidence
of physical I/O completion.

`/events` defaults to full samples. Current IDE and operator panels
request [incremental frames](api.md#incremental-event-streams). The
parser accepts old full frames and resumes from a full sample after
reconnection. Test any SSE proxy with a full image and a dropped event.
REST, MQTT and disk samples do not use incremental frames.

The edge serves `/hmi`, `/hmi/` and screen links from `hmi.html`.
Browsers revalidate the page when opening a screen. On the first upgrade
from a build that allowed a cached page at the same URL, reload each open
panel with the browser cache bypassed or open the URL in a new private
window. Check the displayed project and connection before operating it.
Use real files in the web bundle. The IDE and edge stream regular files
from open descriptors. The operator shell returns 404 when its file is
absent or a special file. A later regular file becomes available on the
next request for a configured static directory.

## Trend recordings

The edge appends 1 Hz history to JSONL segments in `state/history`.
It normally keeps three segments, rotating after 8 MiB. Each sample
identifies its run and carries a scope hash of the manifest name, RETAIN
project ID and instance ID. Use a dedicated state directory when
independent projects share all three values. The hash prevents accidental
mixing and does not authenticate file contents.

After startup `GET /history` covers the new run, including the empty
window before its first sample. `GET /history/previous` serves the most
recent sampled run found in the retained segments for the same scope.
The two windows have independent monotonic clocks. Read the previous
window with `cs get edges/field_pi/history/previous --query vars=level`.
Check the returned `run_id` and `oldest_us`. A missing recording returns
404. Rows from older releases with no scope or run ID cannot be assigned
reliably. They remain in existing files until rotation. Preserve copies
before upgrading if older recordings are needed.

The first row is written and synced before a segment name becomes
visible. Later writes append to the same file. Recovery reads the most
recent segments first. Only newline-terminated records qualify. Invalid
JSON, duplicate readings, invalid quality lists and partial lines are
skipped. One final row can cross the rotation threshold. A row is
limited to 128 MiB and a segment to 136 MiB during recovery.

These are best-effort trends. The queue can lose rows on disk failure,
overload or shutdown. Check `history_persist_dropped` during the run.
It tracks write losses in the current process. Invalid rows during
recovery produce a warning in the service log.
Use [RETAIN](retain-recovery.md) for restart state.

## Requests over SSH

The IDE uses one SSH command per request and a separate connection for
event streams. Remote curl ignores user configuration and proxy settings
when calling the edge's loopback address. Eight reads and eight commands
can be in flight, independently. The [proxy limits](api.md#edges-deploy-targets)
apply until the last response bytes leave the server. If a control reply
fails in transit, check the active run and the audit record before acting
again. A successful write may have lost its acknowledgement.

During deployment, one 120 s deadline covers the local tar process,
transfer, both sets of pipes and the remote script. The IDE accepts at
most 4 MiB of deploy stdout and 128 KiB of SSH diagnostics. A size or
time limit can interrupt the local observation after the remote system
has already changed. Inspect both `current` and the service state.

## IDE attachment lifetime

The IDE sends the saved edge configuration's ETag with an attachment
or deployment request. For the CLI, capture the version with
`cs get edges/pi --etag-file pi.etag` and pass `--if-match @pi.etag`
to `cs api POST /api/edges/pi/attach` or `cs deploy pi`. A 412 means
the selected file changed. Reload
and check the host, user and ports before trying again. Deployment
also compares the edge in the checked snapshot with the initial and
current on-disk target before starting an upload.

An IDE server holds one SSH child per open project and edge. A new
attachment replaces its predecessor. The [OpenSSH options](https://man.openbsd.org/ssh.1)
precede the destination, keep the child in the foreground and disable
session sharing for the forward. The local listener and remote runtime
are both addressed on loopback. Readiness checks only the local forward.
Check the runtime status and run ID before using telemetry or sending writes.

A detach, project close, edge deletion, or an API change to the SSH host,
user, SSH port or runtime port cancels outstanding handshakes and closes
the old forward. Editing notes leaves it intact. Use the `attachment_id`
from `attach` when cleaning up a specific connection, since port numbers
can be reused. An old session's conditional detach cannot close a newer
listener. The identifier selects a connection and grants no permissions.

## MQTT publishing and writes

The edge reads `[mqtt]` in `northbound.toml` at startup. The default
prefix is `ia2/<project>`. The status at `<prefix>/status` is retained.
A terminal scan fault, an unhealthy snapshot task or a frame that cannot
be encoded sets `degraded` and stops snapshot publication. A reconnect
starts a fresh client queue and announces the current state. An orderly
shutdown attempts to publish `offline` and disconnect for up to 300 ms.
Unexpected loss relies on the broker's Last Will. The status describes
the data feed. Check `/status` for the run mode, device health and
output inhibit.

`<prefix>/snapshot` includes `run_id`, `sequence`, `ts_us`, `scan`,
`values`, `inputs` and `device_health`. Scans can outnumber published
samples. Use `run_id` and `sequence` to recognize repeated frames. A
producer may publish the same sampled sequence more than once.
Boolean values and ordinary numbers are JSON scalars. An integer
outside the [JSON interoperability range](https://www.rfc-editor.org/rfc/rfc8259#section-6)
is an explicitly typed string, for example `"ULINT#18446744073709551615"`.
Text, calendar values and non-finite floats carry their display spelling.
Numeric time intervals are in milliseconds for TIME and nanoseconds for
LTIME. The encoder stops at 1,044,480 bytes of payload. A frame that
does not fit is never sent in part.

`allow_write` defaults to false. When enabled, send a non-retained
message on `<prefix>/write` with a name, an engineering value and, where
possible, the `run_id` from a fresh snapshot. For example, use
`{"name":"left.Sample","value":1.25,"run_id":"<current run id>"}`.
Both REAL and LREAL accept ordinary decimal numbers. Use a typed IEC
literal string for integers beyond the interoperable range. A present
`run_id` must match. Omitting it leaves a legacy write unguarded.
The scan applies the same ownership checks and limits as HTTP. No
MQTT write can force a variable. There is no write reply topic.
Read `/audit` to distinguish rejection, application and clamping.
A malformed message can lack a usable name or requested value.

The runtime rejects retained replays received on subscription. With
[MQTT 3.1.1 section 3.3.1.3](https://docs.oasis-open.org/mqtt/mqtt/v3.1.1/os/mqtt-v3.1.1-os.html)
a broker clears that flag on a live delivery to an established
subscription. Never retain a command. QoS 1 can deliver duplicates.
The run check does not detect duplicates within a run. The process
limits incoming packets to 64 KiB and queues up to 64 writes in order.
Broker delivery does not establish execution, persistence or physical
feedback.

## One-time edge setup

You need a Linux box reachable over SSH with key-based auth (no password
prompts — the IDE runs `ssh -o BatchMode=yes`).

1. **Get a runtime binary for the edge's architecture**. From a Linux dev
   machine of the same arch:
   ```sh
   cargo build --release -p ia2-runtime
   # binary lands at target/release/ia2-runtime
   ```
   For cross-arch (e.g. ARM64 edge from x86_64 dev), use `cross`:
   ```sh
   cargo install cross --git https://github.com/cross-rs/cross
   cross build --release -p ia2-runtime \
     --target aarch64-unknown-linux-gnu
   # binary lands at target/aarch64-unknown-linux-gnu/release/ia2-runtime
   ```
   The dependency tree is NOT pure Rust: `ring` (C + assembly) arrives via
   `rumqttc` → `tokio-rustls` → `rustls` for the MQTT northbound's TLS. So a
   cross build needs a C toolchain for the target, which is the reason to use
   `cross` (it supplies one in a container) rather than plain
   `cargo build --target`. A bare `rustup target add` plus `cargo build
   --target x86_64-unknown-linux-musl` on macOS fails in `ring`'s build script
   with `failed to find tool "x86_64-linux-musl-gcc"` — verified 2026-09-16.
   Check with `cargo tree -p ia2-runtime -i cc` before assuming otherwise.

2. **Bootstrap the edge**. From your dev machine:
   ```sh
   scp infra/ia2.service edge:/tmp/
   scp infra/install.sh             edge:/tmp/
   scp target/.../release/ia2-runtime edge:/tmp/
   ssh edge "sudo INSTALL_DIR=/opt/ia2 \
                 RUNTIME_BIN=/tmp/ia2-runtime \
                 UNIT_FILE=/tmp/ia2.service \
                 bash /tmp/install.sh"
   ```
   Verify with `ssh edge systemctl status ia2`. It should be
   *enabled, not yet started*.

3. **Optional: smoke-start the stub**. Confirms the binary itself runs:
   ```sh
   ssh edge "sudo systemctl start ia2 && \
             curl -s http://127.0.0.1:13001/health"
   # → {"status":"ok","uptime_secs":2,"scan_count":15}
   ```

## In the IDE

1. **Add the edge to your project**. Click `+` next to "Edges" in the
   tree. Name it (free-form, no spaces), and point `Host` at your SSH
   alias. The IDE will run literally `ssh <host>`, so any
   `~/.ssh/config` entry works — including jump hosts, custom keys, etc.

2. **Wait for the probe**. The edge pane auto-probes every 10 s and on
   open. Green `running` badge = the runtime's `/health` came back ok
   **and** every configured fieldbus device reports healthy. Hover over
   `degraded` to see affected names. A rejected Modbus output can coexist
   with fresh reads on that device. Inspect the channel diagnostics on
   `/status` and the input quality flags. A red `faulted` badge means the runtime
   answers but its program stopped (a VM trap, say) — hover it, or read
   the status grid, for the reason. A red `output phase inhibited` badge means the
   outputs are latched off, by the scan watchdog or by the project's
   alarm-supervision policy (the badge says which): normal output publication is
   inhibited until restart. The badge also reports pending/unconfirmed device
   safe-value attempts; adapter acknowledgements do not establish physical safety.
   An ochre `degraded` badge also covers a runtime
   whose snapshot task has ended or is stuck on one snapshot: the program and
   the buses are fine, but history is not recording and process alarms are not
   being evaluated (`/health`'s `snapshot_tap.running` is `false`, or
   `stalled_for_ms` is set; restart the runtime). The
   badge only judges that persistent state; whether `snapshot_tap.faults` is
   still climbing is for `cs probe` and a second look.

   An ST invocation with its callees has a limit of 10,000,000 work
   units or one second, whichever comes first. A shorter explicit VM
   watchdog wins. The diagnostic still says `opcodes`. A block move
   costs one unit per word and [text operations](adr/0003-native-engine.md)
   incur length-dependent charges. Time is sampled every 256 units and
   at completion. A bulk operation crossing the boundary is checked on
   either side. Individual instructions cannot be preempted.
   A loop exceeding either
   ceiling ends the program with `VM execution budget exceeded in <instance>:
   instruction limit (10000000 opcodes per scan)` (or `time limit (<n> ms per
   scan)`), visible in
   `/health`'s `fault`, then attempts device failsafe/shutdown. Unlike the
   five-overrun latch, this does not keep the VM computing. Partial scan
   outputs and final RETAIN state are discarded. A normal stop (deploy,
   SIGTERM) lets the scan in flight finish and attempts the final RETAIN
   checkpoint. A scan still running 250 ms after Stop is observed is
   discarded as hung, with no fault and no final RETAIN write. Fault exit
   stops reconnect attempts while keeping delivered devices' I/O tasks alive
   through drain. Stopping while a device is still mid-connect delays the
   scan thread's exit by at most 2 s; the late adapter is failsafed by its
   own worker, and if that did not finish in time the closing log line says
   the outcome is unconfirmed rather than "exited cleanly".

3. **Deploy**. Click `Deploy`. The IDE:
   - packs a checked copy of the project and, when selected, a private
     copy of the runtime under the fixed archive member name `runtime`
   - Pipes the tar into `ssh edge bash …` which extracts to
     `$INSTALL_DIR/versions/<UTC-timestamp>.<unique-suffix>/`. For an enabled
     system unit the installer stops the service, switches `current`
     atomically and restarts the same service
   - Streams the remote script's output back into the pane

   **Runtime selection.** Set `IA2_RUNTIME_BIN` on the IDE server to
   choose an exact file. An absent, unreadable, truncated or non-ELF
   override fails preflight. A symbolic alias to the executable works.
   Without an override the server looks for an ELF sibling named
   `ia2-runtime` and then a build in the adjacent `release` directory.
   If neither supplies a binary, the installer copies the current runtime.
   Before stopping a service or changing the link, the installer compares
   the native image's [ELF class, encoding and machine](https://gabi.xinuos.com/elf/02-eheader.html)
   with the running shell using [cmp](https://man7.org/linux/man-pages/man1/cmp.1.html)
   and [procfs](https://man7.org/linux/man-pages/man5/proc_pid_exe.5.html).
   A disagreement or unavailable comparison fails the deployment. Use a
   native Linux userspace on the target. These checks do not run the
   uploaded program, authenticate it, or establish compatibility with the
   installed loader, libraries and devices. A carried-forward script uses
   its own interpreter.

   **Service state.** Disabling a [systemd unit](https://www.freedesktop.org/software/systemd/man/latest/systemctl.html#disable%20UNIT%E2%80%A6)
   can leave it running. Every switch under systemd requires an inactive
   unit without a queued job. For enabled units IA2 checks this after
   [stop](https://www.freedesktop.org/software/systemd/man/latest/systemctl.html#stop%20PATTERN%E2%80%A6)
   returns. A successful job can still leave the unit failed. IA2
   then keeps `current` unchanged and does not issue a restart.
   Staging for a disabled, idle unit has health `not_checked`.

   **What the report covers**
   - deploy first copies regular project files into a private temporary snapshot.
     The shared runtime pre-check and upload both consume that same copy, so
     edits after the check cannot alter the upload. The snapshot is cleaned up
     after success, failure or cancellation. Symlinks and special files are
     refused before upload; replace them with regular project files;
   - a project the edge runtime would refuse at startup is refused before
     upload, and nothing on the edge changes: deploy first runs the
     runtime's own start path on it (open the project, which validates
     `[governance]`; require `tasks.toml`; the multi-instance mutable `VAR_GLOBAL`
     rule; compile every scheduled PROGRAM). The report is `ok: false`
     with an empty `version` and the reason in `log`. It compiles with
     this server's compiler — the edge's too when the deploy ships a
     runtime binary built from the same tree. A deploy that ships none
     keeps the edge's own binary, whose compiler may differ; the
     post-restart check below stays the authority;
   - a [tar reader can accept a missing end marker](https://www.gnu.org/software/tar/manual/tar.pdf#page=213).
     The IDE appends a fresh 32-byte transfer ID only after the local packer
     exits successfully. Bash streams into tar while keeping the last 32
     bytes. The stream uses `/dev/fd` or, on a minimal Linux image,
     [`/proc/self/fd`](https://man7.org/linux/man-pages/man5/proc_pid_fd.5.html).
     A failed pipeline or missing trailer stops publication before
     touching `current`. SSH supplies transport integrity. The trailer
     signals producer completion, not authenticity.
   - separate uploads have private staging directories. Before reading the
     rollback target or reusing files, the installer takes an exclusive
     [descriptor lock](https://man7.org/linux/man-pages/man1/flock.1.html)
     on `$INSTALL_DIR/.ia2-publish`. It releases at process exit. Leave the
     regular lock file in place. On hosts without `flock` an exclusive
     directory at the same path guards publication. After a hard kill this
     directory can remain. Confirm no publication is active before removing
     an abandoned empty lock directory. Overlapping publishers fail with
     exit 4. The installer leaves another writer’s selection intact if it
     detects that `current` changed before rollback.
   - a failed system stop or restart fails the deploy (`ok:false` + log).
     After a rejected restart the installer stops the system unit again
     before restoring the previous link. Otherwise a queued retry could
     start an earlier program without a new start request. See
     [rollback](#rollback) for manual recovery and
     [the systemd experiment](recovery-r11-offline.md) for evidence.
   - a missing `VERSION=` line from the remote script fails the deploy
     (script drift = state unknown);
   - the runtime pins the project directory at startup. The standard
     `current/web` panel, whether explicit or auto-detected, stays beside
     that loaded project when `current` moves. `deployment_version` reports
     the opened `versions/<id>/project` directory's ID in both status views.
     It does not attest file contents. After restart, only observations
     matching the installer’s `VERSION=` marker count. An old process,
     unversioned install or runtime without this field cannot confirm the
     deployment. A persistent mismatch is `unknown`. With the release
     identified, continuous mode and advancing positive scan counts
     are required in consecutive `/status?view=panel` reads. Counter/uptime resets and changed `runtime_id` restart the observation;
     unchanged counts are waited for, since long-cycle tasks may not advance each
     second. New runtimes provide a per-process `runtime_id`; older ones fall back
     to counter/uptime evidence, which cannot exclude every fast restart;
   - the entire check, including SSH reads and poll sleeps, has a 30 s deadline.
     A fault/watchdog is `faulted`, paused/single-step mode is `not_running`, and
     failure to confirm progress before the deadline is `unknown`. A runtime whose
     snapshot task has stopped, is stuck on one snapshot (`snapshot_tap.stalled_for_ms`),
     or whose `snapshot_tap.faults` rose between two reads, is `unmonitored`: nothing is recorded, no process alarm can be raised,
     and `scan_count` freezes with the task, so progress cannot be confirmed
     either. A fault count that is steady does not change the verdict but is
     named in it. `faulted`, `not_running`, `unmonitored` and `unknown` all fail
     the deploy (`ok:false`). **Unknown does not prove stopped or physically safe.**
     A project that declares `[supervision] on_loss = "safe_state"` is also held
     to it: the check compares the declaration with the `supervision` the
     runtime reports it is enforcing, and `unprotected` (also `ok:false`) means
     they differ, typically because the edge runs an older runtime that ignores
     the table.
     A task with a period longer than the observation window may remain unknown;
   - the new version stays installed and current. No automatic rollback or
     restart of the previous program occurs after a failed health check. Inspect
     runtime and plant state before choosing manual recovery; the log names the
     previous version. A down device on a running program remains a warning.
     If nothing was restarted or the install directory differs from the service,
     `not_checked` retains installation success (`ok:true`), while the IDE shows
     program state unconfirmed, never green live;
   - invalid `[governance]` (unknown keys, `min > max`, non-finite bounds)
     is refused during snapshot preflight, before upload;
   - install_dir vs systemd-unit drift stays a deploy-level `warning`
     field in the report (structured, plus a WARNING line in the log) —
     the files land, but the service will not see them until you
     reconcile `install_dir` with the unit's `INSTALL_DIR`.

4. **Attach for live debugging**. Click `Attach`. The IDE opens an
   `ssh -N -L 127.0.0.1:<random>:127.0.0.1:<edge_runtime_port>` tunnel
   and switches the MonitorPane / VariablesPanel SSE source over to it.
   The same charts and pills you use locally now reflect the running
   program on the edge. Click `Detach` to go back to local mode.

## Layout on the edge

After deploy, an edge box looks like:

```
/opt/ia2/
├── current → versions/2026-05-12T08-30-00Z/       (atomic symlink)
├── versions/
│   ├── 2026-05-12T08-30-00Z/       latest
│   │   ├── runtime                  binary
│   │   ├── project/                 project.toml + pous/ + devices/ + tasks.toml + iomap.toml + hmi/
│   │   └── web/                     built web assets — the runtime's --static-dir serves the
│   │                                standalone HMI panel (/hmi) from here
│   ├── 2026-05-12T07-15-00Z/       previous (kept for rollback)
│   └── _initial/                   install.sh stub
└── state/                       retain.json + historian segments + engineering observations — sibling of `current`,
                                 so a symlink swap never touches it
```

A panel loads only decodable HMI screens. Direct reads allow 16 MiB per
screen. The [screen index](hmi-design.md#reading-deployed-and-editable-screens)
admits 4,096 paths and 64 MiB per listing. HTTP 413 indicates a size or
count limit. HTTP 429 on document reads indicates occupied download or
serialization capacity.

## Upgrading pre-HMI edges

Edges bootstrapped before the HMI release run a unit whose `ExecStart`
has no `--static-dir`. The runtime auto-detects `current/web` next to
the project when the flag is absent, so such a box starts serving the
panel as soon as a deploy has landed both the web assets and a runtime
binary that knows the fallback — no unit edit required. To adopt the
current unit anyway:

```sh
scp infra/ia2.service edge:/tmp/
ssh edge "sudo install -m 0644 /tmp/ia2.service /etc/systemd/system/ia2.service && \
          sudo systemctl daemon-reload && sudo systemctl restart ia2"
```

Do **not** re-run `install.sh` on a live edge: it repoints `current` at
the `_initial` stub, knocking the deployed project off the box until
the next deploy.

## Rollback

The installer and health probe use the system manager. They never start
a similarly named user service. Keep a single manager responsible for the
install directory. A separately enabled user service is outside this
handover and may still run. The deploy account needs noninteractive
`sudo -n systemctl stop ia2` and `sudo -n systemctl restart ia2` on an
enabled edge. Without the first permission, deployment stops before a
link change. A stopped service can remain down if SSH drops or a later
step fails.

The shipped unit uses [Type=exec](https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html#Type=)
and [start limits in the Unit section](https://www.freedesktop.org/software/systemd/man/latest/systemd.unit.html#StartLimitIntervalSec=interval).
A missing executable or interpreter should fail the system restart.
Failure inside an executable that has already started still requires the
separate runtime health check. Deploying a project does not update the unit.
For an existing installation, review the installed unit and any drop-ins,
preserve its local paths and account, and arrange a maintenance window
to install the corrected settings and reload the manager. Verify with
`systemctl show ia2 -p Type -p Restart -p RestartPreventExitStatus -p StartLimitIntervalUSec -p StartLimitBurst`.
Expect `exec`, `on-failure`, `74`, one minute and five starts. An older `simple`
unit can acknowledge an execution failure as a successful restart.

The shipped [restart exception](https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html#RestartPreventExitStatus=)
keeps the service stopped after exit 74, including an HTTP stop. Older
units without the exception can restart it. On failure check
`systemctl status ia2`, `journalctl -u ia2`, the [retained state](retain-recovery.md)
and physical outputs. Resolve the cause before acknowledging a failed
unit with `systemctl reset-failed ia2`. The installer never clears a
failure for the operator.

After a restart command fails, the installer requests a synchronous
system stop to cancel queued retries. If successful it restores the
previous `current` link, or removes the link on a first installation.
It does not start the previous program. If that stop also fails it removes
only its own selection so a later retry cannot pick either image by that
path. Both version directories remain. The error names the previous target.
A detected outside change to `current` prevents rollback. These checks
coordinate cooperating publishers. Operators must avoid concurrent manual
changes. A failed command, disconnection or incomplete cleanup leaves
process and equipment state unconfirmed. Inspect the service, queued
jobs, journal, selected files, device feedback and retained data before
choosing any restart. The normal crash restart policy still applies to a
successfully launched image.

There's no Rollback button (yet). Manually:
```sh
ssh edge
sudo ls /opt/ia2/versions/   # find the previous timestamp
sudo ln -sfn /opt/ia2/versions/<prev> /opt/ia2/.current.new
sudo mv -Tf /opt/ia2/.current.new /opt/ia2/current
sudo systemctl restart ia2
```

The Deploy code uses the same symlink-swap recipe; doing it by hand for
rollback is just "point `current` at an older version and restart".

## Security notes

- The runtime binds **127.0.0.1** on the edge — only ever reachable via
  the SSH tunnel the IDE sets up. Don't poke a hole in the firewall to
  expose `:13001` directly.
- A forwarded port is also reachable by every web page open in the browser on
  the dev machine, so the runtime refuses any request that names a foreign
  `Origin` or (while bound to loopback) a non-loopback `Host`, and answers a
  cross-origin page only for the IDE's `GET /events` (or an explicitly named
  origin). Without `Origin`, Fetch Metadata blocks requests from another
  origin, including GET/HEAD; only top-level navigations to the panel's HTML
  entries are excepted, never API navigations or frames. Tools with neither
  header (curl, `cs`, the IDE server) still work; older browsers sending neither
  remain a residual blind-GET exposure. Mapped IPv6 loopback binds enforce the
  same Host restriction. Details in the **Auth**
  notes of `docs/api.md` (an operator panel behind a reverse proxy needs
  `--allow-origin <its public origin>` on the unit's `ExecStart`). Don't paste
  the forwarded address into pages you don't trust; the guard is the backstop,
  not the plan.
- The runtime validates `--allow-origin` / `IA2_ALLOWED_ORIGINS` before it loads
  or compiles the project, claims the socket, connects devices or starts scans.
  A malformed value therefore cannot briefly drive outputs and then skip the
  normal shutdown drain. IPv6 origin literals are compared in normalized form.
  Browser local-network permission requirements are independent of this guard;
  the former PNA preflight response header alone does not determine access.
- The systemd unit grants `CAP_NET_RAW` so that EtherCAT (when wired)
  works. If you only use Modbus, you can drop it and run as a dedicated
  user; see the comments in `ia2.service`.
- Credentials are **not stored** in the project. The IDE's only auth
  mechanism is whatever `ssh` resolves via your agent / `~/.ssh/config`.
- Hardening is on (`PrivateTmp`, `ProtectSystem=strict`, `NoNewPrivileges`).
  If you find a legitimate access blocked, loosen carefully — these are
  there to limit what a misbehaving runtime can touch.

## Diagnostic logs

The IDE writes diagnostics to stderr. The running edge uses stdout and
keeps an independent in-memory tail. Offline `--retain-resolve` reserves
stdout for the JSON receipt and sends diagnostics to stderr. The host
starts a dedicated console thread before any scan. The queue holds 256
events, each up to 16 KiB. The producer drops an event on overflow.
A full pipe never delays adapter dispatch. `/health.console_dropped`
counts console overflows, oversized events and I/O errors. A final
console flush has a 200 ms wait limit.

The edge `/logs` response counts losses in its own `dropped` field.
The ring keeps up to 2000 lines and 4 MiB. Slow stream readers can also
receive a `lag` event. Use the typed status and checkpoint receipts for
run and storage decisions. Log availability does not confirm delivery.

## Shutdown and failsafe evidence

The edge waits up to seven seconds for the scanner, device owners and
late reconnect cleanup. The scan owner logs a reconnect that outlives its
two-second grace period. Both hosts still wait for that worker before
releasing ownership. The edge exits nonzero on a drain timeout, failed
safe-value attempt at shutdown, failed close or failed late cleanup.
`POST /stop` acknowledges the request only. Check the process exit and
the `failsafe_failed` and `shutdown_failed` counts in the scan log.
Check the preceding device errors and final RETAIN result separately.
Physical state requires independent feedback.

On a running edge, inspect `/status` → `device_health[].modbus`.
A device that failed to start reports zero successful polls and its first
error until the adapter joins. On both hosts, the PLC receives false for
`_healthy` and 2147483647 for `_poll_age_ms` (DINT) while waiting. A
restored measurement may look plausible. Check both diagnostics before
using that measurement. The startup retry delay doubles from one second
to a maximum of 30 seconds between passes. The configured reconnect
backoff takes effect after the first successful connection.

A failed read keeps the previous complete input image and marks its
inputs stale. An invalid or rejected write sets `unconfirmed_outputs`
and `output_error` until a valid replacement succeeds for that channel.
Check `connected` and `last_good_age_ms` separately. A healthy read does
not confirm an output, and the last recorded error can outlive recovery.

Use one RTU device per serial port and station IDs 1–247. Use `COM21` on
Windows. Preflight treats `com21` and `\\.\COM21` as the same port, even
with different station IDs. Unix paths remain case-sensitive.
Direct Modbus TCP additionally accepts 0 and
255. Configure a positive TCP port, timeout and poll period. Use explicit
read access for readbacks that share an address with an output. Overlapping
writers, even on an unused channel or the second word of a 32-bit value,
fail preflight. The driver honors the RTU inter-frame minimum even with no
configured delay. Reconnection and periodic output refresh have independent
deadlines, subject to the current I/O operation.

The Modbus connection owner rejects ordinary writes at admission after the
fence, including buffered writes. A write admitted before the fence can
start or finish on the wire afterwards. The same connection owner then
processes the safe-value sweep. A read-only or hold-only device needs
no stop write, even when disconnected. Hold leaves the physical state unknown.
After the final attempt completes or times out, the adapter gives its
poller up to 250 ms to finish the current frame. It cancels a blocked
poller and waits for it to exit before releasing the connection. Closing
the transport does not confirm the output or retry a lost acknowledgement.

On Stop or Trip the Modbus worker discards queued ordinary writes.
It visits configured stop values in declaration order. Adjacent channels
can share FC15 (coils) or FC16 (holding registers) up to the largest
multi-channel request of that kind acknowledged on this connection.
Reconnection clears both limits. Without that evidence the worker
writes one channel at a time. It never fills address gaps or splits a
32-bit value. Packed bits in one register can share a mask. `zero`
writes raw zero, while `value` uses the channel's engineering scale.

A grouped FC15 or FC16 rejected with exception 01, 02 or 03 falls back
to individual channels for that function on this connection. A single
two-word channel still requires FC16. Other protocol exceptions leave
the affected writes unconfirmed and the sweep continues with later
groups. A timeout, connection loss or mismatched acknowledgement aborts
the sweep without replaying the ambiguous request. A transport failure
takes precedence over an earlier protocol rejection.

Check the full stop sequence on a software station with representative
request delays. Each frame still observes `inter_frame_delay_ms` and
the RTU silence interval. Sparse addresses, a newly connected device
or a fallback to individual writes can exhaust the shutdown deadline.
Some outputs can then retain running values even when every request
that reached the station succeeded. Inspect the final receipt and
independent feedback.

For a live run, `/health` and `/status` expose `failsafe_status` separately from
`watchdog_tripped`: `pending` device names, `acknowledged` adapter names, and
`unconfirmed` entries with `device` and `error`. The probe, CLI and operator
views carry the same report. `null` means no report, not confirmed safe. Check
`device_health` for configured devices that never connected. Acknowledgement
has the adapter's scope: for EtherCAT it confirms mirror preparation for a
later exchange, not a transmission fence. Safe values for opted-in OPC UA or
CANopen channels may be nonzero. No physical readback is implied.

Each configured run admits its device executor before the first connection.
Watchdog and shutdown tasks reuse it, including under OS thread exhaustion.
The first two seconds are an observation window. If a live attempt takes
longer, the owner reports an unconfirmed result and continues waiting. A
late result updates the report. An explicit repeat can retry unconfirmed
adapters after their previous attempts finish. The latch reason remains.

On shutdown each owner gets three seconds to return an outstanding
attempt. An unresponsive attempt is cancelled by its owner and remains
unconfirmed. Other adapters can proceed independently. A completed live
attempt gets one final pass with its own three-second deadline. Owners
then invoke the adapter close hook even after a failed attempt. A slow
close can outlive the host deadline. The IDE refuses to start another run
until the previous owners release their transports. Inspect the stopped
run's `teardown` in `GET /api/runtime/status` for its final results.

## EtherCAT mode selection

For timer-driven EtherCAT, the cyclic worker checks the output fence at
image admission. It selects a zero image once fenced, including fields that
gear processing would otherwise populate. An image admitted before the
fence can still be exchanged. A synchronized device latches its handoff
gate and selects zero outputs through that gate.

Each real EtherCAT transport owns its TX/RX socket task. On shutdown the
cyclic worker attempts its final zero-output exchange in OP. If it is
acknowledged, the worker requests SAFE-OP from the configured stations and
continues transmitting the same zero output image while it reads their AL
status. After confirmation or a bounded failure, the worker cancels and
waits for the socket task to release its resources before the worker exits.
Initialization errors and worker panics also drain that task. If the worker
is still running after two seconds of waiting, the adapter logs a warning
and retains the join handle. The IDE waits for actual worker exit before
admitting a replacement run. The edge process has the outer drain deadline
described above.

Worker/socket closure and output delivery are reported separately. Only
a final exchange of an entirely zero output image, returning the expected
LRW working counter and all configured subdevices in OP, is logged as
`final zero-output exchange acknowledged`. This is protocol evidence,
not measured voltage, torque, or actuator position. DC and free-run modes
use the same check, including PDI split across multiple LRWs.

The SAFE-OP step has its own 250 ms budget and a separate receipt.
The master does not acknowledge AL errors or reset drives during that step.
If a station refuses the transition or confirmation is unavailable, the
adapter releases the transport and returns a shutdown error that preserves
the earlier zero-output delivery receipt.

During an unhealthy bus or re-walk/backoff, failsafe still disengages gears
and zeros the local mirror, but reports that delivery is unconfirmed. Stop
does not start a new re-walk just to flush outputs. If no final cyclic
exchange ran, it failed, returned partial WKC/non-OP states, or the worker
did not join successfully, shutdown returns an error to the shared engine.
The final failure counts and closing log therefore preserve unconfirmed
delivery even when the worker and socket closed normally.

`iomap-ethercat` picks between two implementations based on the device
config's `nic` field:

| `nic` value | Behaviour |
| --- | --- |
| `"_sim"` (or empty) | In-memory PDO buffer. Outputs echo the encoded PDO value. Inputs start at zero. |
| anything else (e.g. `"eth0"`) | Real `ethercrab::MainDevice` on that NIC. Walks the bus, transitions to OP, runs a cyclic exchange on its own thread. Requires Linux + `CAP_NET_RAW` (already set in `ia2.service`). |

The simulator uses the same per-entry codec for valid widths, including
signed extension, unsigned saturation and finite REAL checks. It gives each
name a separate slot. The live simulator warns on incompatible layouts and
uses the declared type width for invalid lengths. The
[logical clock](api.md#virtual-scenarios) requires valid layouts and the
explicit `_sim` name. Neither mode verifies physical packing or wiring.

The gear and synchronized clocks each require a worker in a live
simulation. A thread creation error fails that connection. Shutdown
interrupts the cycle wait and joins the worker. The gear engine clears
engagement in the same tick that latches a travel trip.

For real-mode channels, you must fill in `pdi_byte_offset` (and
`pdi_bit_offset` for sub-byte digital I/O) — the byte/bit position of
this PDO entry within the SubDevice's input or output PDI region. The
device editor surfaces these alongside the CoE `pdo_index` / `sub_index`
fields. They default to 0 for back-compat with sim-only configs.

On link loss, recovery first counts responding slaves with one read-only
BRD(Type). If that count differs from the last successful walk, it keeps
the existing capped backoff without resetting/configuring the surviving
slaves. A matching count still requires the full walk, configured identity
checks, and OP transition; it does not mark the bus healthy by itself.
The `reinits` heartbeat field counts recovery attempts, including census
deferrals, not just full bus walks. See
[reconnect cadence acceptance](bench/ethercat-reconnect-cadence.md) for
the offline evidence and the remaining hardware timing check.

### Dedicate the NIC to EtherCAT

EtherCAT is raw Layer-2 with no IP. The interface must be left alone by
the OS network stack and have hardware offloads off — otherwise frames
get corrupted and you'll see `init_single_group: Timeout(Pdu)` at startup
and `failed to decode raw PDU data` mid-run.

On a NetworkManager host (most Ubuntu/Debian edges) this is the common
gotcha: NM keeps the EtherCAT port "managed", and its periodic
DHCP/activation puts non-EtherCAT traffic on the wire and flaps the link
out from under the master. **Set the port unmanaged:**

```sh
# one-off (until reboot or NM restart)
sudo nmcli device set enp2s0 managed no
# persistent
printf '[keyfile]\nunmanaged-devices=interface-name:enp2s0\n' \
  | sudo tee /etc/NetworkManager/conf.d/99-ethercat.conf
sudo systemctl reload NetworkManager
sudo ip link set enp2s0 up      # raw L2 needs the link up — no IP
```

Also disable the NIC's hardware offloads — checksum / segmentation
offload mangles raw L2 frames:

```sh
sudo ethtool -K enp2s0 rx off tx off gso off gro off lro off tso off
```

(Some may report `[fixed]` and can't be changed — that's fine; verify
with `ethtool -k enp2s0`.) Use a **separate NIC** for EtherCAT from the
one carrying your SSH / management traffic.

## Caveats

- Field-input quality travels with each snapshot: mapped input variables carry
  `input: { device, channel, stale }`, and the snapshot carries `device_health`.
  Keep last-known values distinct from fresh measurements. MQTT snapshots keep
  the existing `values` object and add `inputs` (variable-name → the same quality
  object) and `device_health`; consumers must inspect quality before using a value.
  This does not trace dependencies through PLC calculations.
- Sustained device loss automatically raises `__device/<name>` after 1 s,
  even with no `alarms.toml`. Recovery returns the alarm; acknowledgement is
  still required for an unacknowledged occurrence. The existing `/alarms`,
  `/alarms-journal`, and encoded-id ack endpoint expose it. Process alarms do
  not evaluate stale field inputs, and persisted history marks stale buckets.

### Alarm supervision

The alarm engine, the history and the live feed all hang off one task in the
edge runtime. When it stops, is stuck inside one snapshot, or keeps failing,
the alarm list is quiet because nothing is looking, which on a panel reads as
"nothing is wrong". The runtime reports that state (`snapshot_tap` in
`/health` and `/status`, `cs probe`, the edge badge, the operator panel's
`ALARMS OFF`, and a failed `unmonitored` post-restart check), and the project
says what the runtime does about it in `alarms.toml`:

```toml
[supervision]
on_loss = "report"      # default: report it and keep running
# on_loss = "safe_state"  # latch the outputs off if alarm evaluation stays lost
grace_secs = 30         # 1..=3600; ignored for "report"
```

- **`report` is the default, and stops nothing.** Whether stopping is the safe
  direction depends on the plant (an unplanned stop can itself be the
  hazard), so the runtime does not decide it. Choose `safe_state` only where
  losing alarm evaluation is the more dangerous of the two.
- **`safe_state`** latches the outputs off once alarm evaluation has been lost
  for `grace_secs` in a row, exactly like a scan-watchdog trip: normal output
  publication is inhibited and each owned device receives a failsafe attempt,
  while the loop keeps scanning so the live state stays visible. Safe writes
  can be pending or rejected; `/health` and `/status` expose `failsafe_status`
  and say why (`latch_reason`). It is never undone automatically and never done by
  restarting the process: a person restarts the program to re-arm.
  A loss that clears inside the grace starts the clock over.
- **Deploy refuses an `alarms.toml` it cannot read**, and a `[supervision]`
  table with an unknown key (`on_los`), an unknown `on_loss` or a `grace_secs`
  outside 1..=3600: a misspelt protective setting must not deploy and protect
  nothing. (An unreadable `alarms.toml` used to deploy, with the runtime
  logging a warning and running without alarms.)
- **The runtime refuses to start on one too.** It reads the project through the
  same loader as the deploy preflight, so an `alarms.toml` it cannot read makes
  `ia2-runtime` exit at startup with the reason, instead of running without
  alarms as it used to. The case that can surface this is an edge whose project
  was deployed by an older server and whose runtime is then upgraded. The
  service retries a few times (`Restart=on-failure`, `StartLimitBurst=5` in 60 s)
  and then stays `failed`, with the reason in the journal; the program does not
  run, and what the outputs do meanwhile is the I/O side's own failsafe, as for
  any stopped runtime. Fix the file and redeploy.
- **Logging is not proportional to time.** Losing alarm evaluation is logged
  at ERROR the moment it is seen, with the policy in the line; reminders then
  back off (1, 2, 4, 8 ... minutes into the episode, at most hourly), and
  recovery is one INFO line. A task that flaps is announced at the 1st, 2nd,
  4th, 8th ... episode. The state itself is always in `snapshot_tap`.
- **The runtime says which policy it is enforcing** (`supervision` on `/health`
  and `/status`, and in `cs probe` beside any alarm-evaluation warning). It is
  what the process read at startup, so a later edit of `alarms.toml` shows up
  only after a restart. A runtime built before `[supervision]` ignores the table
  and omits the key.
- **While it is lost, the same object says how long and how long is left**
  (`lost_for_ms`, and under `safe_state` `latch_in_ms` until a latch is requested).
  `cs probe` prints both on the policy line. While the loss continues,
  `lost_for_ms` remains available under `report` and after a latch; only
  `latch_in_ms` is `null` under `report`, once a latch is requested, or when
  outputs are already latched (`latch_reason` explains a completed latch).
  Both are `null` when nothing is lost or the supervisor has not looked for
  several seconds, so an old countdown is never shown as a live one.
- **It is also a standing alarm.** While alarm evaluation is lost, `GET /alarms`
  lists `__supervision/snapshot_tap` (Critical) beside the process alarms,
  `alarms_standing` counts it, the journal records it, and after it returns it
  stays standing until an operator acknowledges it, so the alarm list is not
  quiet in exactly the case it must not be. The supervisor raises it, not a
  snapshot, so it works when snapshots have stopped. If the alarm engine's own
  lock is wedged it cannot be listed (that is logged, and the policy, the log,
  `/health`, the panel and MQTT carry on). The id is reserved like `__device/`.
- **The northbound MQTT feed follows it.** While alarm evaluation is lost the
  runtime's latest snapshot is frozen, so publishing it would hand the platform
  the same old values every interval next to a retained `online`. Instead the
  retained `<prefix>/status` becomes `degraded` (once, logged) and no snapshot is
  published until it recovers, when `online` is asserted again; a broker
  reconnect re-asserts whichever is current.
- Edge runtime only: the IDE server's local run has no such task to supervise.

- **No EtherCAT hardware on the dev machine**: leave `nic = "_sim"`. The
  IDE will let you configure PDOs and the engine will respond in sim
  mode. On the edge, configure the real NIC.
- **Retained variables** use schema 3 with explicit `[retain]` project/instance
  identity, typed scalar layouts, source preservation and recovery admission.
  State remains beside the versioned release in `$INSTALL_DIR/state/`.
  Schema 1/2 needs explicit migration or cold start; unknown/corrupt data is
  never silently overwritten. Do not delete the whole state directory: it
  also contains history and observations. Use the shared RETAIN resolution
  API or the stopped-process `--retain-resolve request.json` entry with
  a regular file of at most 16 MiB. See
  [compatibility, loss budgets and rollback](retain-recovery.md).
- **Engineering observations** live in `$INSTALL_DIR/state/engineering/`
  (`--state-dir` override applies), outside versioned deployment directories.
  They survive process restarts, deployment swaps and rollback. The local IDE
  stores its own evidence under the project’s `state/engineering/`; deploy
  excludes that directory so local evidence is not shipped as edge observations.
  Remote GET requires a running HTTP service; for offline inspection, explicitly
  save its JSON response or copy the archive file. See
  [engineering state](engineering-state.md).
- **Hot patch / online change** (Codesys-style in-place code update) is
  not implemented. Deploy is stop → swap → start. Plan downtime.
- **Real-time**: stock Linux gives soft-RT only; scan jitter is in the
  millisecond range. For free-running PLC scans, the Linux scan thread
  requests 1 ns timer slack and sleeps until an absolute `CLOCK_MONOTONIC`
  deadline. If a native wait fails, the runtime logs the error and uses the
  Tokio timer for the rest of that run. A 2 ms cycle with DC SYNC0 on a
  dedicated NIC is demonstrated on real hardware (mean 500 scans/s over 89 s — see
  `docs/bench/ethercat-2ms-dc-sync.md`); sub-ms hard real-time control
  is not.
- On macOS the dedicated scan thread sleeps for the remaining time to the
  monotonic deadline for free-running tasks. Fieldbus workers continue on
  their own executor. This is a development host with OS scheduling jitter.
  Compare `scan_count` deltas against snapshot timestamps and inspect
  `scan_overruns` and `watchdog_tripped` under the actual workload.
- **DC distributed clocks**: supported via `dc_sync = "sync0"` (per device,
  with an optional per-SubDevice override for mixed servo + IO buses) —
  servo drives need it to reach OP. Startup CoE writes go through
  `init_sdo` (e.g. `0x6060 = 8` for CSP). CiA 402 CSP motion, including
  electronic gearing, has been run on real hardware.
- **ESI modular couplers**: offline ESI parsing and channel assembly *are*
  shipped. Set `bringup = { mode = "esi_modular", esi_path = "esi/coupler.xml" }`,
  then `cs api POST /api/devices/<device>/esi-assemble` (body
  `{"detected":[…]}`) builds the channel list
  from the coupler's ESI plus its reported modules (tracking byte/bit offsets)
  and replaces the device's channels. What remains hardware-gated is the
  real-bus cyclic bring-up for these couplers (master-programmed
  SyncManager/FMMU + logical-RW exchange), tracked as issue #11; author and
  verify the layout in `nic = "_sim"` meanwhile. Fixed-PDO servos and slices
  (`bringup = auto`, the default) still take hand-authored `pdi_byte_offset`s —
  read them off the connect-time PDO-mapping log, where the runtime dumps each
  `0x1C12`/`0x1C13` entry with its object index and byte offset.

### Panel traffic

A standalone panel requests `/events?delta=true` and reads
`/status?view=panel` for health and write confirmation. Preserve query
parameters across a reverse proxy and disable caching for live reads.
The panel can consume complete frames and full status from older runtimes.
Use ordinary `/status` for force and variable inspection and `/retain`
for the full recovery report. See the [status fields](api.md#edge-status-views).

### Experimental scan diagnostics (offline preparation)

Timer-driven Linux scans wait with a private
[absolute-time futex](https://man7.org/linux/man-pages/man2/FUTEX_WAIT_BITSET.2const.html)
against `CLOCK_MONOTONIC` with minimal timer slack. The dedicated EtherCAT
worker keeps its separate `clock_nanosleep` deadline. Ordinary macOS scan
threads use a private kqueue timer with `NOTE_MACHTIME | NOTE_ABSOLUTE |
NOTE_CRITICAL` to reduce coalescing. A command or a stop can interrupt
the wait through `EVFILT_USER` on macOS and the same futex on Linux.
The next scheduled deadline remains unchanged. Pausing leaves the same
interruptible timer in charge of pulse expiry and queued commands. These
wakeups do not execute a program or consume a debug step.
Windows uses an interruptible [high-resolution waitable timer](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-createwaitabletimerexw)
with a relative due time computed from the monotonic deadline. The
simulated EtherCAT cycle has its own timer. IA2 does not change the global
Windows clock resolution. These waits do not spin and provide no hard
real-time guarantee. Linux inherits the caller's scheduling priority by default.
With ordinary scheduling a failed native wait logs a warning and uses
a fallback. Explicit Linux timer priority and Mach budget requests require
the native timer. A failed wait then faults the run.
`/status.timer` separates delay at input dispatch from scan duration. Late
starts already consumed a complete task period at dispatch. The watchdog
still counts missed completion deadlines. When it trips,
`timer.watchdog` preserves the five start delays and durations, oldest
first, including in the IDE's final `teardown.timer`.
For a timer-driven instance with four consecutive misses, the scan
checks its deadline before handing each output to an adapter. Once the
deadline passes, it skips the remaining ordinary writes. The VM can keep
running. A write already handed to an adapter may complete. A later
safe-value acknowledgement cannot establish what the device did in between.

Windows runs device I/O separately from the scan. For a project with
Modbus devices the I/O thread requests relative priority +1 (base 9
in a normal process). The background reconnect thread does the same
when its pending devices include Modbus. Other adapters on those threads
share that priority. The host logs verified changes and priority errors.
The synchronous COM port open runs on a blocking worker. A slow driver
can still delay that connection. Both I/O threads keep inherited priority
with a custom launcher policy or with `IA2_WINDOWS_SCAN_PRIORITY=0` or `1`.

Each Windows Modbus connection uses one high-resolution timer for
polling, output refresh and inter-frame waits. Both the Windows thread
pool and Tokio can wake the I/O task at the same deadline. The worker
rechecks monotonic time before sending a frame and skips elapsed poll periods.
IA2 logs a warning and falls back to the async runtime
clock if it cannot create or arm the timer. Polls can then be much
slower than requested, especially on a quiet read-only connection.
Compare `device_health[].modbus.poll_count` over time with the configured
period. Check `last_good_age_ms` for current input age and `max_poll_gap_ms`
for the longest interval between successful polls, including recovery.
The latter appears after two successful reads. A low `scan_overruns`
count alone says nothing about input age.

On Windows the dedicated timer-driven scan thread normally requests
[relative priority +2](https://learn.microsoft.com/en-us/windows/win32/procthread/scheduling-priorities)
(base 10 in a normal process). This reduces interference from competing
workers without changing the process or browser priority.
IA2 leaves a custom process class or thread priority alone by default.
IA2 checks the setting before dispatch and reports a verified request in
`timer.windows_priority`. If the default cannot be verified, the host
logs a warning. Set `IA2_WINDOWS_SCAN_PRIORITY` before starting the host
to choose a policy. Use `0` to preserve the inherited setting. An explicit
`1` or `2` requires a normal process and thread and a successful readback.
Invalid values and unfulfilled explicit requests fail before the first
dispatch. The scan priority setting only applies to timer-driven scans.

Priority does not reserve CPU time. Measure on the target PC under the
expected load, including competing builds, storage activity and browser
use. Isolate timing-sensitive runs from dependency installation and
other heavy work. Check the required task periods against the recorded
start delays and execution times before connecting equipment.

On Linux, `IA2_SCAN_TIMER_RT_PRIORITY=1..20` requests
[`SCHED_RR`](https://man7.org/linux/man-pages/man7/sched.7.html)
for the timer-driven scan thread. Leave it unset for normal scheduling.
Use it only after measuring the workload in isolation. Runnable real-time
threads take precedence over ordinary work, including I/O and stop clients.
Keep CPU headroom and the kernel's [runtime budget](https://docs.kernel.org/scheduler/sched-rt-group.html).
The service account needs a suitable `RLIMIT_RTPRIO`. IA2 never changes
that limit or grants privileges. It verifies both the priority and
`SCHED_RESET_ON_FORK` before the first dispatch. Invalid values, permission
denial and failed readback fault the run before that dispatch. Inspect
`timer.linux_rt_priority`, `scan_overruns` and `timer.late_starts` together.
A bus-clocked project ignores this variable. Logical-time simulations
never request a scheduling change.

On macOS each timer-driven scan runs on its own dedicated thread. On
the ordinary time-sharing path it requests [Mach thread precedence](https://developer.apple.com/library/archive/documentation/Darwin/Conceptual/KernelProgramming/scheduler/scheduler.html)
16 to reduce dispatch delays under competing work. The kernel applies
the task's priority limits. The request replaces inherited thread QoS
for this thread and reserves no CPU time. The thread exits with the run.
Set `IA2_MACOS_SCAN_PRECEDENCE=0` to leave the launcher policy in place
or select a relative importance from 1 to 16. A positive value appears
as `timer.macos_precedence` only after readback. Failure to verify the
default logs a warning. An explicit request must verify or startup fails.
Use `scripts/soak-edge.py --macos-precedence 0` to measure inherited
scheduling and `--macos-precedence 16` to repeat with explicit readback.
These process settings do not change IEC task ordering or synchronized I/O.

For a local macOS timing experiment, set `IA2_MACOS_SCAN_BUDGET_US` in
the process environment. It replaces the time-sharing preference. Setting
both variables fails startup. Only a timer-driven scan thread uses it.
For example, 500 specifies 500 µs of nominal CPU time per arrival.
The [Mach scheduling request](https://github.com/apple-oss-distributions/xnu/blob/main/osfmk/mach/thread_policy.h)
uses the shortest task period and a constraint of twice the budget.
The value must be positive and the constraint cannot exceed the period.
IA2 reads back all three fields before running user logic and waits with
`mach_wait_until`. A refused or changed startup policy or a failed
wait faults the scan. The dedicated thread requests the standard
policy again before device teardown. No global setting is changed.

This option is off by default. The budget is a scheduling request.
It neither stops a slow program at 500 µs nor guarantees deadlines.
Measure competing work and actual execution time before using it.
The existing instruction guard and missed-deadline watchdog still apply.
See [Apple's scheduling notes](https://developer.apple.com/library/archive/documentation/Darwin/Conceptual/KernelProgramming/scheduler/scheduler.html).
Use `python3 -B scripts/soak-edge.py --period-ms 2 --scans 10000
--macos-budget-us 500` with a release build to check it without devices.
Omit the budget to exercise the default timer.

The optional `scan-trace` feature on `ia2-runtime` enables a diagnostic
recorder on Linux, macOS and Windows. Release archives omit this feature.
Recording remains inactive unless `IA2_SCAN_TRACE_JSONL` names a new file.
On Linux `IA2_SCAN_TRACE_MARKER` may name a pre-created private tracefs instance's
`trace_marker`. It is opened in nonblocking mode. A failed open disables
the capture, and an incomplete write increments `marker_errors`.
The scan thread submits timestamped deadline misses to a bounded
queue; a separate writer emits JSONL and optional markers. Existing deadline,
cadence and watchdog decisions are preserved. Queue drops, marker errors and
writer failures invalidate diagnostic coverage; they do not block the scan.
After adapter shutdown and final RETAIN processing, the host waits up to
one second for the writer to flush its terminal `end` record. A timeout or
write failure is logged. Discard captures without a complete `end` record
or with gaps in the miss totals, including after an abrupt process exit.
Each miss records the preceding scan-timer wait in `sleep_ns`. The first scan
after a pause has no such wait and reports `null`.

This build is experimental and adds timestamp/queue overhead. Do not treat it as
the unchanged production binary or infer a realtime guarantee from average scan
throughput. On Linux correlate the payload's CLOCK_MONOTONIC timestamps and scan TID
with the same-clock scheduler/IRQ stream. The writer emits markers later.
On macOS the clock is CLOCK_UPTIME_RAW and tracefs markers are unavailable.
On Windows the header identifies `QueryPerformanceCounter`. Timestamps use
the performance counter's origin, converted to nanoseconds with the local
counter frequency. The `tid` is the Windows thread ID of the scan worker.
To compare against another trace, use the same machine, boot and clock.
The values do not represent UTC. Windows ignores `IA2_SCAN_TRACE_MARKER`.
For a device-free check, [compare the trace with the watchdog window](local-regression.md#scan-trace).
Only enable on hardware after a device-free Linux check and a measured overhead
pilot. A native Mac build does not validate Linux tracefs or serve as an edge
binary. Disable tracing and restore the original service environment/build at
the end of the diagnostic experiment through the normal handoff procedure.


### Inspecting an existing bus without replaying startup SDO downloads

Set `IA2_EC_INIT_SDO_VERIFY_ONLY=1` in the runtime service environment when
maintenance must preserve current drive parameters. Only `0`/unset (normal
startup downloads) and `1` are accepted. In verification mode, the existing
master uploads every configured `init_sdo` object's final value and checks its
exact configured width. Repeated assignments use their last value (e.g. PDO
assignment count zero followed by the final count). A mismatch or read failure
fails device initialization; it never corrects the value. The mode applies to
initial connect and automatic re-walks. It does not eliminate the standard
EtherCAT AL/DC/SM/FMMU initialization required to restart the existing master.
Do not restart while motion is active; preserve the project and safe outputs,
verify topology and live state, then use the read-only `/sdo` endpoint. Never
start a second master to obtain a parameter dump. Rollback must retain the
verification-mode runtime if replaying the previous binary's startup downloads
would violate the current maintenance scope.

### Recording an existing synchronized EtherCAT exchange

Use the [edge capture API](api.md#edge-axis-capture) over the existing
monitor connection to arm a bounded recording. Confirm the runtime, bus
generation and axis before starting. Download the frozen archive before
starting another capture. A protective shutdown can stop the process first.
After the bridge drain, check `<state-dir>/axis-capture/last-shutdown.json`
and copy the retained archive with the matching capture ID into the run's
evidence. The journal reports save failures and timeouts. Validate the real
PDO map and compare scan and bus timing with capture on and off as part of
[axis capture field acceptance](axis-tuning.md#v2-bounded-edge-capture).

### Opt-in bus-clocked scans

EtherCAT `scan_sync = true` selects the existing bus as the PLC clock and commits
one complete output image per cycle. Linux deployments can explicitly set
`IA2_SCAN_SYNC_RT_PRIORITY=1..20` for the synchronized PLC producer and
`IA2_EC_SYNC_RT_PRIORITY=1..20` for the bus worker, with the bus priority higher
(for example bus 10, scan 9). Policies are applied only
to their dedicated threads. IA2 verifies the priority and reset-on-fork flag.
A denied request fails startup. Timer-driven projects ignore the two
synchronization options. No priority is raised by
default, and a priority setting does not replace disabled field acceptance.
On Linux, its DC worker uses a per-thread
monotonic deadline wait. It requires a matching task period and one
clock owner. Steady DC slots must remain adjacent; a phase-based host selection
limit rejects stale output frames before the next exchange, and returned DC
discontinuities latch zero output for subsequent exchanges. Failures latch off
until explicit program restart. It defaults to
false and does not change existing project files. Source/offline validation is
not hardware acceptance. Read the [contract and hardware boundary](scan-cycle-handoff.md)
before preparing a synchronized edge deployment; keep initialization SDO policy
and any existing read-only maintenance launcher intact.

For a measured deep-idle wakeup problem, Linux synchronized deployments can
also opt into `IA2_EC_MAX_IDLE_LATENCY_US` (integer microseconds, 0–1000000).
The worker opens `/dev/cpu_dma_latency`, submits the constraint and checks the
effective limit before initialization. It needs read/write access to that
device; denial fails startup rather than silently falling back. The request
persists only while the worker owns the descriptor, including safe shutdown;
closing it releases the request. This is an aggregate system-wide CPU idle
constraint and may increase idle power. It does not alter persistent OS
configuration, scheduling priorities, EtherCAT DC limits or the fault latch.
Validate both its effect on idle states and sustained disabled bus continuity
on the target; setting a value alone is not a real-time guarantee.

Choose the limit from the target's reported idle-state latencies, not from a
state name or an earlier passing run. For example, when C1 reports 1 us, C2
18 us and C3 350 us, a 50 us request still permits C2; a 2 us request excludes
both C2 and C3. These are example values, not a default for every host. Read
each online CPU's `cpuidle/state*/{name,latency,usage,time}` under
`/sys/devices/system/cpu/cpuN/`. Compare usage and time counters over the
qualification window while the worker's lease is held: excluded states must
not accumulate entries or residency. Preserve the online CPU set, effective
QoS readback, process identity and per-thread scheduling policies with the
wire capture. Missing counters or a changed CPU set leave this check unknown.

Keep a passing window's duration and workload explicit. A later recurrence
invalidates acceptance of that deployment profile; it must not be dismissed
because the same settings previously passed. Retain the earlier evidence,
distinguish pre-wakeup delay from run-queue delay, and qualify any revised
profile with the existing DC deadlines and zero-output latch intact.

Qualify kernel preemption separately. A `PREEMPT_DYNAMIC` kernel can still be
running in `voluntary` mode: an ordinary kernel worker can defer an already
runnable `SCHED_RR` bus thread until a voluntary scheduling point. Read the
selected mode from `/sys/kernel/debug/sched/preempt` with sufficient permission;
neither the kernel name nor the thread priority proves it is `full`. When a
captured wakeup-to-dispatch delay requires full preemption, a qualified host
launcher can select `full` through that interface **before** cyclic startup,
verify readback and refuse admission if it later differs. This is an explicit
host-wide policy, remains after the runtime exits, and is distinct from the
descriptor-owned idle latency request. It does not update boot configuration,
provide PREEMPT_RT, or eliminate explicit non-preemptible sections. Keep the
prior/selected mode in deployment evidence and repeat disabled acceptance.
See Linux [scheduler preemption](https://www.kernel.org/doc/html/latest/scheduler/sched-preemption.html).

### Shared operator operations

A project with `[operation]` needs a candidate runtime and panel bundle
that both support the shared API version announced by
`GET /api/runtime/operations`. Validate the PLC handshake, readback,
governance, timing and rollback with the paired artifacts before
moving an existing operator workflow to the native panel. The
device-free example exercises the API. A deployed machine's mechanical stop requires
separate qualified feedback.
[API contract](api.md#shared-operator-operations)

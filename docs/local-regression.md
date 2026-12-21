# Local regression

Use a separate checkout for each validation run. The full gate needs Python
3.8 or later, the system `ps` on macOS or procps on Linux, Rust 1.95 or
newer, Node, and the pnpm version declared in `package.json`. Prepare
locked dependencies before going offline.

```sh
cargo fetch --locked
pnpm install --frozen-lockfile
python3 scripts/offline-regression.py
```

`just ci` invokes the same script. The full suite checks agent adaptation,
the runner's own fixtures, rustfmt and Clippy. It builds the debug server
before workspace tests, which generate the Web types and discover the CLI
and storage integration tests. It then builds the four release binaries, exercises the native compiler,
server and edge on private loopback listeners, type-checks and builds the Web app, runs its tests, and checks the Git diff.

Use `just release-check` or `python3 scripts/offline-regression.py --suite release`
for release validation on macOS or Linux. It adds the scan-trace feature tests, the WebKit operator panel,
engineering workbench, and shared HMI checks to the full suite. Install the
browser for the locked Playwright version before running the offline gate.
The release gate builds the debug LSP launcher beside the debug server for the
engineering editor. Use `--suite browser` to build these debug binaries,
the runtime and Web assets and run the browser checks and diff check.

The workbench opens two project pickers and delays the response to the first
window's Open request. It checks the selected project's URL and language
service and verifies that the second window stays in the picker.

Run `python3 -B scripts/test-macos-link.py` after changing release link flags.
It checks that the default Cargo config works without an executable wrapper.
On macOS it compares signed launcher builds across output paths of different
lengths for default stripping, `strip=symbols`, and direct Apple `ld`.
It also checks the launcher's dSYM for profile, `RUSTFLAGS`,
`CARGO_ENCODED_RUSTFLAGS`, and `cargo rustc` debug overrides.

The offline gate loads `.cargo/macos-release.toml` for its release build on
macOS. Use that config when building reproducible macOS binaries directly with
Cargo. It loads `.cargo/ia2-rustc.sh` to inspect the final compiler options and
strip the debug map at link time for the four release executables. The wrapper
uses `-S` with Apple `ld` and `-Wl,-S` with a C compiler driver. It forwards
unrecognized custom linker settings unchanged. To keep debug information,
override both the debug level and the workspace's `strip = "debuginfo"` with
`CARGO_PROFILE_RELEASE_DEBUG=2 CARGO_PROFILE_RELEASE_STRIP=none`.
The macOS release config requires its own `rustc-workspace-wrapper` setting.

Use `--suite native` to build all four release binaries, run real HTTP and CLI
scenarios and exercise the instrumented scan host. The acceptance script
uses a temporary HOME, an empty project list and loopback ports assigned by
the OS. It runs the scenarios in each listed example plus the process
library scenario, checking after each that the runtime stopped and forces
are clear. Before starting a project it reads back device configurations
through `cs ls devices`. The two Modbus fixtures use a private demo listener and a
reserved port with no listener, respectively. EtherCAT fixtures use only
`_sim`. Other fixtures have no field devices. The simulated cases include
a late bus frame, watchdog latching, an unavailable device, an infinite
loop, and a required checkpoint missing on first start. It checks paused
and failed checkpoint writes, alarm and mapping admission, cache invalidation,
command receipts and history recovery. Two additional IDE processes share
a temporary project. The check compares eight document versions against raw
file hashes and accepts exactly one writer per pair. A busy project can
return 503. Retrying the stale edit must then get 412. The same process
check verifies that creating a project preserves conflicting files.
Three successive IDE starts verify
root identity, same-name collisions and recovery of an empty project list.
A condition true only on scan one must yield both raise and return entries
on each host with 4,096 configured alarms. Another server starts with an
occupied demo port. The check verifies that it reports no demo address,
handles SIGTERM while an SSE client remains connected and saves the last
acknowledged RETAIN value. An edge runtime with both SSE streams open
is stopped separately via `POST /stop` and SIGINT. These checks read the
final checkpoint from the temporary project and confirm clean exit.
Both hosts pause, apply a plain write and a pulse, then register a force
without stepping. The final file must preserve the plain write and save
the pulse as zero even though the force has yet to reach the VM.
[Modbus acceptance](../scripts/acceptance_modbus.py) uses an independent
loopback peer. It checks both hosts for mixed-generation inputs, split
output batches, saturation, read quality on rejected writes, invalid
floating-point input, reconnection and refresh. A delayed write and a
slow multi-span read must both register in the longest interval between
successful polls. The peer also drops the first
read at offset 65535 and waits for several PLC scans before allowing a
reply. ST checks the virtual health flag and both DINT and INT poll ages
on every waiting scan, including after deliberately assigning the INT.
The test checks the original connect failure and stale input flags, then
verifies the transition to the first complete image. Other checks use the real
IDE for multi-instance mapping, range limits and the built-in slave for a
write across the bank boundary. On Linux it also drives the serial adapter
over a private PTY at 9600 and 115200 baud. A PTY cannot verify electrical
timing or transceiver direction. The `release` suite also uses WebKit to
change a range while its response is delayed, navigate with unsaved
changes, and keep a filtered row visible while editing during a save.
The filter refreshes after the last edit is saved. The same test saves an
RTU configuration without opening a serial port. During a pending save it
types the last character of a serial port and edits a register offset.
For each input the test toggles the timing panel during event capture,
forcing a render before the editor handles the change. The edit must
survive both that render and the save reply. It also checks the cursor
position and a newer value saved by a second client. Any HTTP 5xx response
during the browser check fails the run, including a busy project tree.
In a separate stopped project the script pairs each of 160 conditional
device saves with nine concurrent requests covering the tree, device, POU
list, two variable indexes, runtime status, library list, ST check and
project validation. It checks the diagnostics and the reported source of
the runtime configuration even for HTTP 200 responses. A stale save must
return HTTP 412 and leave the last address intact.
A [browser check](../apps/web/scripts/check-modbus-tuning.mjs) also edits six mapped channels in the IDE.
It renames a filtered row, uses Tab and Tune, jumps from duplicate-name
and overlapping-output errors to the affected fields, and checks that
only the corrected configuration is saved. The IDE and edge then run that
saved project in turn. The peer checks
reversed and clamped scaling, a float spanning offsets 65534–65535 in
DCBA order echoed as BADC, and a masked write that preserves adjacent bits.
Run just the wire checks after building the binaries with
`python3 -B scripts/acceptance_modbus.py target/release/server target/release/ia2-runtime`.
Append `apps/web/dist` to include WebKit against a built IDE.

A separate startup check connects one loopback Modbus adapter, holds the
next one's seed read open (30 s timeout) and watches a third listener.
On `POST /stop` and SIGTERM it requires the first simulated coil to
return to zero, no connection to the third listener and prompt exit.
For each host, a local Modbus peer separately acknowledges the final
zero, rejects it and withholds its reply. The check observes the actual
request and socket close. It verifies the edge exit code, the IDE's
pending and final receipts and their removal on replacement.
The watchdog check runs a 50 ms task on each host and injects five
80 ms stalls. A loopback slave records the scan number written to 256
registers. Its last ordinary value must identify the fourth miss. Every
address must receive a zero at inhibition and again at shutdown. Repeat
with `python3 -B scripts/acceptance_watchdog.py target/release/server target/release/ia2-runtime`.

Both hosts also run with an undrained console pipe. The check fills the
logging queue with 288 zero-duration injections, verifies visible loss,
trips the watchdog and confirms the simulated coil returns to zero before
exit. The edge's in-memory log must still contain the watchdog reason.
The document checks also serve both UI entries, verify cache and range
requests, refuse pipes and links in place of files and read repaired
assets on the same live processes.
You can repeat just the lifecycle checks with
`python3 -B scripts/acceptance_shutdown.py target/release/server target/release/ia2-runtime`.

Use `--suite cli` for the real server and CLI sim tests,
`--suite rust` for workspace tests, and `--suite web` for types, Web
build and Web tests. To generate only the TypeScript declarations, run
`cargo test --locked --workspace --lib --bins export_bindings_`.
The [export tests](https://docs.rs/ts-rs/10.1.0/ts_rs/) run in the crate
that defines each type. Selecting just the server leaves out types such
as `CheckDiagnostic` and `FbdBlock` on a clean checkout.

The `fmt` and `clippy` suites run only their named
check. Prepare dependencies separately for these suites as well. Cargo
runs offline using the selected checkout's target directory by default.
Use separate target directories and checkouts for concurrent runs.
`RUST_TEST_THREADS` can limit test concurrency and appears in the report.

### Scan trace

To check the optional recorder on Windows, build a separate diagnostic
runtime in a fresh target directory. From the repository root in PowerShell,
run the following commands with a native Windows Rust toolchain and Python 3.11+.

```powershell
cargo build --locked --target-dir target/diagnostics -p server
if ($LASTEXITCODE) { throw "IDE build failed" }
cargo build --locked --target-dir target/diagnostics -p ia2-runtime --features scan-trace
if ($LASTEXITCODE) { throw "Diagnostic build failed" }
python -B -X utf8 scripts/acceptance_watchdog.py target/diagnostics/debug/server.exe target/diagnostics/debug/ia2-runtime.exe --trace
if ($LASTEXITCODE) { throw "Watchdog trace check failed" }
```

The check matches all five missed scans from the standalone runtime's
watchdog window with the JSONL records, including the start delays and
execution times. It checks the scan thread ID, the final loss counters
and, on Windows, the clock against Python's performance counter. The
loopback station still checks all 256 output registers on both hosts.
On macOS and Linux use the same commands without the PowerShell checks
or `.exe` suffixes. Keep diagnostic builds separate from distribution files.

### Two clocks for the same scenario

The [station pulse](../examples/native_writes/scenarios/pulse.toml)
runs first on the normal clock. During the handover check it also runs
with `--virtual` while a successor owns the live VMs. The check requires
the same live run ID, an idle live enable input and exactly 86 private
invocations through logical time 800 ms. It also rejects a rounded
integer comparison and a virtual stall request.

The [gear rearm scenario](../examples/eg_gear_incycle/scenarios/rearm.toml)
also runs with a private logical clock. Its first travel trip occurs after
ten 2 ms gear ticks. The check requires 117 PLC releases including time zero
and 116 gear ticks by 232 ms. The default clock still runs both gear
scenarios, including the original watchdog assertions.

The pulse also runs from a local project directory with an unreachable
server address. The check compares all 81 HTTP and JSONL samples,
including nulls for the 200 ms task, exact 64-bit values and WSTRING.
The run must reject invalid selections and report a full trace buffer.

[Fault scenarios](../examples/native_faults) check the saved versions,
UTF-16 columns, evaluated operands and the full LD → FBD → SFC → ST
call order on both clocks. The private edge variant traps on its first
scan, with operands and no output sample. WebKit checks
the selected instance, block, action and operator. It also checks draft
protection and changed files. Repeated virtual requests in one project
exercise edits with the same file size and modification time, a new
task period, a changed write policy and a new alarm.

### Linux thread admission

This optional check uses Linux executables built for the container's CPU
and libc. Run from a staging directory with `scripts/`, `examples/` and
the Linux server and runtime binaries. The process refuses to occupy thread slots
outside a disconnected, disposable 20-task container.

```sh
docker run --rm --network none --pull never --pids-limit 20 --cpus 2 \
  --memory 1024m -v "$PWD:/source:ro" -w /source python:3.13-slim \
  python3 -Bu scripts/acceptance_capacity.py target/debug/server target/debug/ia2-runtime
```

The check first abandons a queued open and verifies that a later compile
cannot reopen that project. It then varies the remaining thread count
from zero to three, checking the scan registration, RETAIN writer,
snapshot publisher and subsequent restart. A separate launch with room
only for the scanner must refuse the I/O thread before making even the
first loopback connection. Each restart must advance
scans and produce a final checkpoint. One further check exhausts the thread
allowance after an edge has connected to a loopback demo. Before Stop,
an injected overrun must trip the watchdog, obtain a device acknowledgement
and reset the simulated coil.

### Adapter timing

Run `python3 -B scripts/bench-failsafe.py --binary target/release/ia2-runtime
--devices 64` on a quiet host. It creates one temporary project with
a 50 ms task and one connection per configured Modbus device, all to a
private loopback simulator. It deliberately injects six 65 ms stalls.
It requires one zero per connection on the watchdog pass and another
on Stop. The two Stop latencies end at the first and last request read
by the simulator. They exclude the reply and process exit. This does
not measure physical actuation. The watchdog span starts at its first
observed write and excludes detection.

For large runs, check the process file descriptor limit and leave time
for the OS to recycle TCP ports between pairs. A missing seed or any
missing, repeated or unrecognized write invalidates the sample.

## Binary archives

Use a clean Git checkout of the release commit. The packager reads the
tracked file list, commit and timestamp from Git. A source ZIP is enough to
run the download checks but does not contain this metadata.

For the v0.4.0 r2 packages, use commit
[`1a04822a`](https://github.com/FREEZONEX/ia2/tree/1a04822a0c4d67ab75c274eeac01ce1606617d80).
The macOS build includes the release linker configuration from that revision.

The CLI integration tests at this revision start lease renewal when they
receive a complete grant. They then check every child process exit code.
Nested simulations use the same CLI as the parent. The server still
rejects expired leases. To reproduce the Windows tests, run them with
the source and binaries from the same commit.

Generate the bindings and build the Web IDE once. Set `IA2_BUILD_COMMIT`
to the full commit ID for all four Rust executables. On macOS, use the
release linker config.

```sh
cargo build --release --locked --config .cargo/macos-release.toml \
  -p server -p ia2-runtime -p ia2-cli -p lsp-launcher
```

On Linux, use `cargo build --release --locked -p server -p ia2-runtime -p ia2-cli
-p lsp-launcher`. Stage the tested
executables in `target/bundles/<target>/bin/` for `darwin-arm64`, `linux-arm64`
and `linux-x86_64`.

```sh
python3 scripts/release/package.py target/bundles target/release-assets
```

The packager uses Python 3.11 or newer. It checks executable architectures
and the embedded runtime commit, adds the Web build, library, skill and
device-free examples, and normalizes archive order, permissions and timestamps.
To package the corrected v0.4.0 archives from the revision in their
`BUILD.json`, add `--revision 2`. This keeps the original downloads and
extracted directories separate. Use a new output directory for each run.
Verify the external and internal SHA-256 lists,
check all four `--version` results and repeat acceptance on the extracted binaries.
Run `./start-local.sh` in a fresh writable copy and check that the two example
projects open, the demo listener stays off and edits survive a restart.

### Standalone HMI startup

The status request and the live event stream can finish opening in either
order. When the stream opens, the panel discards readings from the previous
connection and checks status again. A fresh panel can briefly show
`Running — no active faults`, switch to `Waiting for runtime status` and
return to Running. A status badge alone cannot confirm a field output.

We saw this during the macOS Firefox retest of the downloaded r2 edge
runtime. One check found Running, then read Waiting before it injected a
fault. We kept the failure separate from the 24 fault and recovery cycles
completed on the unchanged rerun. In all, the downloaded macOS IDE and edge
packages completed 144 cycles across Chrome, Firefox and WebKit. The longest
measured recovery in those cycles was 222.2 ms.

For the startup check, open a new browser context for each trial and record
the alarm bar text, the EventSource open event, the first frame and both
status replies. Use a loopback peer that keeps acknowledging writes. An
initial transition from Running back to Waiting occurred on 32 of 48 fresh
loads with no added delay (Chrome 2, Firefox 15, WebKit 15) and on 18 of 18
with the event request delayed by 80–350 ms. On each transition the panel
cleared the old reading within 2 ms of opening the stream. Both replies
reported a healthy device with no unconfirmed outputs. The second wait
lasted up to 186 ms. All 66 trials ended in Running without a reload.
Timing on other machines and networks can vary.

### Windows x64

To rebuild, use a clean checkout of the Windows commit recorded in `BUILD.json`.
The Windows supplement was built after the original v0.4.0 tag. The ZIP
records the exact source revision, as does `bin\ia2-runtime.exe --version`.
The original Unix downloads and checksums are unchanged. Revision 2
uses a distinct folder and filename ending in `-r2`. The `archive_revision`
in `BUILD.json` identifies the revised package.

The published r2 ZIP targets `x86_64-pc-windows-gnullvm` and was
cross-compiled on macOS. To test that download, follow the
[Windows verification steps](releases/v0.4.0-windows.md).
The commands below build and test a separate ZIP on Windows. Binary
hashes can differ across toolchains.

Use a fresh PowerShell session and checkout, Rust 1.95 with the selected
target, a standard Python 3.11+ installation, Node 24, the pnpm version
from `package.json`, Edge and Chrome. For embedded Python, verify that
the `._pth` file points to the `scripts` folder of this checkout. The child
processes also need to import modules from that folder. Choose one
toolchain before running the block.

Use `git clone -c core.autocrlf=false` to preserve the source bytes and
check out the commit recorded in `BUILD.json`. Windows keeps a small lock
file when opening an example. The block adds only the pattern
`/examples/*/.ia2-library-lock` to this clone's `.git/info/exclude` so
the packager can still check for unrelated changes after the tests.
Leave lock files in place while any process has the project open.

- **MSVC** uses Visual Studio C++ Build Tools and the default `$triple` below.
- **GNU LLVM** uses LLVM-MinGW. Put its `bin` directory on `PATH` and set
  `$triple` in the block to `"x86_64-pc-windows-gnullvm"`.

```powershell
$env:CARGO_TARGET_DIR = Join-Path (Get-Location) "target"
$env:IA2_BUILD_COMMIT = (git rev-parse HEAD)
if ($LASTEXITCODE) { throw "Run this from a Git checkout" }
$exclude = git rev-parse --git-path info/exclude
if ($LASTEXITCODE) { throw "Cannot locate the Git exclude file" }
$pattern = '/examples/*/.ia2-library-lock'
if (!(Test-Path -LiteralPath $exclude) -or (Get-Content -LiteralPath $exclude) -notcontains $pattern) {
    Add-Content -LiteralPath $exclude -Value ([Environment]::NewLine + $pattern) -Encoding ascii -ErrorAction Stop
}
pnpm install --frozen-lockfile
if ($LASTEXITCODE) { throw "Dependency install failed" }
$triple = "x86_64-pc-windows-msvc"
if ($triple -eq "x86_64-pc-windows-gnullvm") {
    $env:CC_x86_64_pc_windows_gnullvm = "x86_64-w64-mingw32-clang"
    $env:AR_x86_64_pc_windows_gnullvm = "llvm-ar"
    $env:CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_LINKER = "x86_64-w64-mingw32-clang"
    $env:CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_RUSTFLAGS = "-C target-feature=+crt-static -C link-arg=-static"
} else {
    $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS = "-C target-feature=+crt-static"
}
$env:CARGO_PROFILE_RELEASE_STRIP = "symbols"
cargo build --locked --target $triple -p server
if ($LASTEXITCODE) { throw "Test server build failed" }
cargo test --locked --workspace --lib --bins --tests --target $triple
if ($LASTEXITCODE) { throw "Rust tests failed" }
cargo test --locked -p ia2-engine --features scan-trace --target $triple
if ($LASTEXITCODE) { throw "Scan trace failed" }
pnpm --filter '@cs/web' exec tsc --noEmit
if ($LASTEXITCODE) { throw "Web type check failed" }
pnpm --filter '@cs/web' test
if ($LASTEXITCODE) { throw "Web tests failed" }
pnpm --filter '@cs/web' build
if ($LASTEXITCODE) { throw "Web build failed" }
cargo build --release --locked --target $triple -p server -p ia2-runtime -p ia2-cli -p lsp-launcher
if ($LASTEXITCODE) { throw "Rust build failed" }
$bin = New-Item -ItemType Directory -Force target\bundles\windows-x86_64\bin
"server", "cs", "ia2-runtime", "lsp-launcher" | ForEach-Object {
    Copy-Item "target\$triple\release\$_.exe" $bin -ErrorAction Stop
}
python -X utf8 scripts/release/package.py target/bundles target/windows-assets --target windows-x86_64 --revision 2
if ($LASTEXITCODE) { throw "Packaging failed" }
$zip = Get-Item -Path 'target\windows-assets\ia2-*-windows-x86_64-web-r2.zip' -ErrorAction Stop
if (@($zip).Count -ne 1) { throw "Expected one Windows r2 ZIP" }
Expand-Archive -LiteralPath $zip.FullName -DestinationPath target\unpacked -ErrorAction Stop
python -B -X utf8 scripts/acceptance_windows.py "target\unpacked\$($zip.BaseName)" --browser msedge --browser chrome
if ($LASTEXITCODE) { throw "Windows acceptance failed" }
```

To check an existing download, use the [Windows verification
instructions](releases/v0.4.0-windows.md) and a freshly extracted ZIP.
The first Windows archive predates the ST input fixes. Use its original
[verification checkout](https://github.com/FREEZONEX/ia2/tree/f7d3f9b96b6f82b983521b3c59c4ed65036ce17f)
when reproducing those earlier checks.

The verification script requires installed browser channels and the
workspace's Playwright Core. It defaults to Edge. It checks the extracted
files, launches a private copy in a path containing spaces and non-ASCII
characters, exercises second launch, restart and migration to a second
folder with the original still present, then runs the IDE and
edge against a loopback Modbus TCP station. It checks rejected and silent
stop writes, RETAIN conflicts, the language server, browser editing,
concurrent saves, stalled downloads, the HMI and the operator panel.
In each browser it runs the packaged examples on private copies. It
checks exact 64-bit writes, a missed monitor update, a write arriving
after program replacement, and cross-file navigation. It follows a
fault through ST, LD, FBD and SFC and checks that editing the source
invalidates the old location. The standalone HMI checks distinct
instances with similar names while values change.
The watchdog check captures the real writes to 256 loopback registers.
The fifth late scan must withhold ordinary outputs, followed by a reset
at the latch and another at shutdown. A separate monitor check compares
the five delays and execution times with the live API, checks the same
rows after Stop and verifies that restarting clears the table.
A separate private ST copy starts with a UTF-8 BOM, non-ASCII characters
and CRLF line endings. The browser follows a first-line diagnostic,
cancels a composition, commits Chinese and Japanese text, saves and
reopens the file. The check compares every byte with the expected source.
This uses browser input events and does not operate a physical keyboard
or test a specific Windows input method.
At 1024 × 640 the editor check uses the column arrows above the table
to reach tuning and return. It checks that the pinned name leaves the
register area visible when the operator edits an offset.
The separate WebKit monitor layout check includes a 390 px viewport.
It clicks the stale input filter while Pause and Step are visible, verifies
the names in the table and restores the full list. It also checks that
a startup alarm fits, the count is visible and the acknowledgement button
references the correct message.
Offline validation rejects two devices using `COM21` and `\\.\com21`
while keeping `COM22` and distinct Unix paths separate. This check
leaves the project stopped and opens no serial port.
The Modbus editor checks include a read-only save, draft recovery and a
second reader holding the old file open during the retry. On the six-channel
project, the test tries Ctrl+S with a reserved unit ID, zero-width scale,
negative deadband, bit 16, a two-register overrun and overlapping outputs.
Only the corrected configuration may reach disk. The editor also switches
a mapped output to read-only, cancels the save and restores write access.
The saved deadband and stop policy must survive. After running the saved
project in both hosts, the peer must receive the configured stop value
(12.5 engineering units encoded as 2500), including on edge shutdown.
The test uses unit 0 in Edge and 255 in Chrome on a direct loopback TCP connection.

The standalone HMI shows two rows per page while a read of holding
register 65535 raises five alarms. The browser visits the last page,
interrupts alarm refresh, checks that confirmation is disabled and then
restores the connection. It discards the reply to a successful acknowledgement
and checks that the HMI reads it back without repeating it. It lowers the
input and acknowledges the other four after they return to normal. The
runtime must report one occurrence per alarm with no pending acknowledgements.

For each Windows host, a read-only peer counts FC03 requests for 1.5 s
at a 5 ms setting. A range of 100–220 requests per second distinguishes
a coarse 15.6 ms wait from a working 200 Hz target under light load.
Run this check on an otherwise idle machine. Record the measured rate
separately from PLC scan timing.
The loopback peer applies a two-register FC16 write and holds its reply
past the timeout. It then allows reads on the new connection while
rejecting replacement writes. Both hosts must report fresh input and
an unconfirmed output until the next accepted write.

Both hosts also run a stop test with a 30 ms inter-frame delay. A peer
checks all 128 stop registers. An unsigned 32-bit value at offset 119
must stay in one frame. The peer verifies two unchanged neighbors and
rejects the next register group, which must fall back to single writes.
It then checks the two coils ending at offset 65535. The live
`modbus_loopback/scenarios/limits.toml` run also checks the coil and
both register readbacks after a watchdog trip.

To compare scheduling on the same Windows PC, use a fresh, device-free
run for each policy. From the verification checkout, point `$bundle` at
the extracted directory. The check compares the requested policy with
the timer status, verifies live values and checks the final RETAIN file.

```powershell
foreach ($level in 0, 1, 2) {
    python -B scripts/soak-edge.py --binary "$bundle\bin\ia2-runtime.exe" --windows-priority $level --period-ms 5 --scans 10000
    if ($LASTEXITCODE) { throw "Windows scan check failed at priority $level" }
}
```

Level 0 keeps inherited scheduling. Level 2 requests the default relative
priority explicitly. Observe the missed deadlines as well as the exit
code. Repeat with representative workloads in isolation from physical I/O.

The Windows script sets `IA2_NO_BROWSER=1` for the portable launch so
the default profile is untouched. Browser sessions use temporary profiles.
These checks do not exercise an actual COM port, driver, physical PLC or
real-time scheduler.
The Unix release suite still covers its shell deployment fixtures and
the Linux pseudo-terminal exercises.

## Evidence

Each run creates a new evidence directory under `target/offline-regression/`.
Use `--evidence-dir` to select another evidence parent outside tracked
sources. The runner prints each command and captures both output streams in
that step's log. `summary.json` records the actual exit codes, UTC+8
timestamps, ignored or filtered test output, checkout identity, tool
versions and dependency lock hashes. Use `--base COMMIT` to record a fixed
comparison base. The diff step checks against this base, or against HEAD
when no base is available. A dirty run records its Git status, the tracked
diff hash and a second hash that includes non-ignored new files. A temporary
copy of the index marks those files with [intent to add](https://git-scm.com/docs/git-add#Documentation/git-add.txt---intent-to-add)
for both the whitespace check and the second hash. The user's staging area
remains untouched. A change to the checkout identity during the run fails the gate.

A failed step stops the suite and leaves later steps marked `NOT_RUN`.
SIGINT and SIGTERM stop the active command's private session, including
the test servers' process groups. The runner sends SIGTERM first and
escalates to SIGKILL if active processes remain. The interrupted step
records `FAIL`, its end time, the signal, the command's original exit
status (or a `status_error`), and the cleanup attempts and outcome.
Before sending a signal, a failed process listing is retried once.
Escalation checks current group membership again. If the last poll ran
out of time, the runner requests one final listing to confirm exit.
Cleanup passes after the session has no active processes. The runner exits
130 for SIGINT or 143 for SIGTERM. Each invocation runs the selected suite
from the start.

## Language service timing

Run `python3 -B scripts/bench-lsp.py target/release/lsp-launcher` from
the checkout root. Each case starts a private stdio session and verifies
the URI, revision and error codes of every response. The first number
includes sending the project, initialization and opening the document.
After ten warm-up edits the script measures 401 full-text changes, from
writing the ready frame to receiving the complete diagnostic reply.
Edits change a value or an unresolved identifier. The workloads include
the 45-file control library, a dependent caller, a large program and
1,024 separate zone blocks. Browser rendering and WebSocket transport
are outside this measurement.

## CLI integration server

The tests use a sandbox and a kernel-selected loopback port. They wait for
the child's opt-in `IA2_LISTEN_ADDR` announcement and then probe `/health`
within a 10 s readiness budget, with at most 250 ms per probe. Failed
starts and shutdown of a ready server have a separate 1 s budget to reap
the child and finish collecting logs. On macOS and Linux the launcher
signals its own process group, including descendants with inherited log
pipes. The server comes from the same target and profile as `cs`. When
running Cargo directly, build it first.

```sh
cargo build -p server
cargo test -p ia2-cli --test sim_e2e
```

Per-process launch details and separate stdout and stderr logs appear under
the run's `test-servers/` directory, or next to the debug or release
binaries in `ia2-test-server-logs/` for direct Cargo runs. Each stream
retains up to 128 KiB from its start and 128 KiB from its end. The first
part survives interruption while the end is finalized when collection
finishes. `launch.txt` records exit information and any cleanup issues,
including streams that stayed open past the cleanup deadline. Failed
starts identify an unavailable binary, an early exit, or a readiness
deadline and include log tails.

Under full-system x86-64 emulation, a cold Python interpreter and its
child may exceed the 1 s or 2 s limits of the two inherited-pipe tests.
Those tests launch Python without starting IA2. Preserve the first result
and inspect the binary and exit status in the logs. For comparison, run
the suite without other CPU-intensive work, then compare a fresh guest
with one that has already loaded the Python modules. Keep the timeouts
unchanged and record both runs.

Set `IA2_TEST_SERVER_LOG_DIR` to keep the startup fault fixtures' original
`launch.txt`, `stdout.log`, and `stderr.log` alongside the outer test output.

```sh
IA2_TEST_SERVER_LOG_DIR="$PWD/target/startup-fault-evidence" \
  cargo test --locked -p ia2-cli --test sim_e2e test_server_fixtures:: -- --nocapture
```

### Native compiler and VM stress runs

The `native` suite executes the process library and the `native_*` projects
on an isolated server. The `native_data` project checks multidimensional
arrays, open reference parameters, copying nested structures, a lazy
selection and a final out-of-bounds trap. `native_selection` covers
short-circuit operands, powers with negative exponents, MUX over text,
records and side-effecting functions, and both index limits. It also checks
both loop directions, operand evaluation counts, early exits, zero and
out-of-range strides, and a counter that would wrap. `native_bulk` exercises two
captures with independent triggers, changed defaults, wraparound, sparse
edits and full copies. The [transfer scenario](../examples/native_bulk/scenarios/transfer.toml)
checks that temporary arrays restore their explicit prefix and zero tail
on every scan, including a marker between arrays.
The [calibration scenario](../examples/native_bulk/scenarios/calibration.toml)
changes coefficients between scans, rescales in place in reverse order
and checks aliasing, separate REAL and LREAL roundings and the first
out-of-range input.

[`native_math`](../examples/native_math) runs an invalid square root
through the alarm path, then checks a corrected input. The IDE and edge
checks compare the raw words for both zero signs, NaNs, a sine and
constant and dynamic powers. The monitor must expose null numeric
readings for the invalid roots.

`native_labels` follows nested arrays of STRING and WSTRING through
repeated defaults, copies, indexed calls, swapped inputs, output pins,
function returns and the next scan's temporary reset. It also checks
capacity mismatches, an oversized allocation and a live out-of-bounds trap.

`native_strings` checks constant results, indexed Latin-1 values, BMP
characters, empty matches, named arguments, truncation, a bad position
and the budget fault from repeated searches over 65,535 characters.

`native_refs` binds indexed structures and nested fields to mutable
and read-only arguments. It checks aliasing during a call, address
capture across side effects, open arrays, a loop counter passed by
reference, Unicode text and a deliberate bounds fault.
`native_channels` exercises a 2×3 array of blocks. The selector and
one of the inputs modify state. The scenario also checks a dynamic
text output, indirect timer inputs and independent standard counters.
The edge opens a copy of the IDE checkpoint with a new row and column
inserted *before* the original six elements. The gate compares all
twelve saved keys and values.

`native_process` runs 256 channels of scaling and hysteresis without I/O.
It checks the first frame and the cumulative result at scan 256.
On an isolated Linux guest, `scripts/bench-periodic.py` and
`scripts/soak-edge.py` accept `--linux-rt-priority N` (1 through 20).
Compare with the same command and no option. Both check the reported
priority in addition to the program's results. Missing scheduling
permission must yield a fault before the first scan. The [scheduling
notes](edge-deploy.md#experimental-scan-diagnostics-offline-preparation)
describe the kernel limits.

`python3 -B scripts/bench-periodic.py --vectors` generates the expected
values from a separate integer model. Use `--binary target/release/ia2-runtime`
in place of `--vectors` to check live snapshots and record scan timing.
On macOS, `--macos-precedence 0` measures inherited scheduling and
`--macos-precedence 16` requests the default scan thread importance.
The tool checks the effective policy and reports the timer and watchdog
receipt on an unexpected runtime state. Use `--macos-budget-us` separately.

`native_recipes` restores 42 values from an IDE checkpoint into a revised
edge project. It changes both array strides, reorders fields and enlarges
a nested array. The gate verifies all 91 raw values, including a ULINT
above 2^63 and a negative LREAL. Changing a leaf type or adding a string
field must leave the prior checkpoint intact.

`native_instances` schedules two PROGRAMs whose instance names differ
after Unicode lowercasing. A write allowed on one must return 403 on the
other. The gate verifies bare-name ambiguity, force aliases, checkpoint
keys, generated HMI bindings and a failed scenario for a missing owner.
With `--web` a real WebKit panel must keep invalid references unknown
across incremental updates of the adjacent valid rows.

`native_tasks` runs two counters under one 10 ms task. One program also
computes a digest. The scenario delays one release by 17 ms and
checks that both programs continue. The IDE and edge checks independently
compare the two counters within each snapshot and each durable checkpoint
after both instances report a miss.

The two `native_writes` instances run at 10 ms and 200 ms. On both hosts
the gate pauses their tasks and compares each timing count with the
program's own counter after 5, 1 and 3 steps. It checks start-delay
and duration distributions, per-instance misses against the paused
status, the CLI result and the rejection of an old run ID after replacement.

`native_writes` checks exact integer limits, time
and floating-point literals, audit and clamp receipts. When curl is
available the script replaces SSH with a loopback-only fixture to check
the CLI, IDE proxy and edge HTTP service together. No remote host or
SSH session is involved. Separate negative checks send
invalid shapes to the IDE, try to read an old frame after a write and
attempt to control a replacement run with a stale run ID.

Two IDE processes check pathless types, globals and a partial buffer,
then introduce and repair a conflicting declaration used by a caller.
They edit the same eight document types and compete on
the same versions. The run fills all sixteen document download slots
with stalled readers, confirms a save can finish, observes HTTP 429
at capacity, then reads the new bytes. It checks oversized files and,
on Unix, a named pipe where the manifest should be. The IDE and
edge also share temporary HMI files. The gate replaces a title without
changing size or mtime, corrupts the root node, checks the different
index policies, exhausts the screen read budget and verifies recovery.

A separate loopback listener holds forward startup until detach, edge
edits, deletion, project closure and competing attaches take effect.
It checks child exit and stale conditional detaches. When curl is available,
the same isolated IDE connects to a private HTTP listener through the SSH stand-in.
Eight stalled reads exercise admission, an independent command and
recovery. The listener returns exact JSON, whitespace, HTTP errors,
malformed JSON and invalid UTF-8 through real curl. If OpenSSH is
installed, `ssh -G -F /dev/null` parses the captured options without
connecting. The WebKit path receives the scanner's own run ID through
the forwarded stream and checks detachment by a different client.

A private installation exercises the server's tar producer and actual
Bash installer. Only a temporary command directory supplies the service
stand-ins. One packer emits a valid archive and then exits unsuccessfully.
Two simultaneous publishers exercise exclusion and rollback. The observer
sees three stale status replies before switching to a new local process.
The previous process must continue serving its own panel and release name.
These checks make no real SSH connection and do not test systemd.

The optional drivers below use the public Rust compiler and VM interfaces with
reproducible input. The commands below put optimized binaries with debug
assertions and overflow checks in a separate directory.

```sh
CARGO_TARGET_DIR="$PWD/target/stress" \
  RUSTFLAGS="-C overflow-checks=yes -C debug-assertions=yes" \
  cargo build --release --offline --locked -p ia2-st --examples
target/stress/release/examples/mutate 1000000 15384012
target/stress/release/examples/verify_scans 1000000 63864927
target/stress/release/examples/verify_buffers 1000000 125737
target/stress/release/examples/verify_sweeps 100000 2026121304
target/stress/release/examples/verify_blocks 1000000 928447
target/stress/release/examples/verify_text 1000000 20261213
target/stress/release/examples/verify_loops 10000 20261213
```

`verify_blocks` drives the same three-channel [bank](../examples/native_blocks)
as `cs sim run`. An independent model accumulates elapsed time between
calls to each channel and compares 19 raw slots on every simulated scan.
The driver skips calls, changes timers and counter presets mid-cycle,
varies simultaneous inputs and invokes the same instance twice at one
timestamp. The command ticket distinguishes a call from a repeated scan.

`verify_buffers` checks every element of three 513-word arrays against
plain Rust arrays after every simulated scan. It varies the two capture
triggers, fixed header and trailer edits, writes to either buffer, write counts from 0 to 513 and wraparound.

`verify_sweeps` checks seven 367-element arrays, three sums and one
exit counter on each scan. It compiles twelve scalar variants and varies
start, end, stride and capture timing. Ten numeric variants also vary
both coefficients and compare in-place and out-of-place scaling against
scalar arithmetic. Every word is compared exactly, including the raw
payloads of copied NaNs and the fixed encodings of computed NaNs.
The first argument counts scans
**per type**. [ChannelBank](../examples/native_bulk/pous/sweep.st)
also exercises accumulator and counter aliases, invalid bounds and
zero stride through the simulator.
[Interleave](../examples/native_bulk/scenarios/interleave.toml) changes
a rack from every third wire to every fifth, starting one wire later.
It checks an untouched gap, the two exit counters, a load alarm and a
descending REAL sum whose low bit would be lost in ascending order.
The last step sets a zero pitch and requires a `ZeroStep` fault.
The fault acceptance run compares the typed `BY` operand in these loops
with the scalar traversal and the [ramp sum](../examples/native_selection/scenarios/ramp_step.toml).
Optimizing a loop must preserve its step type and fault site.

`verify_text` checks twelve visible outputs against Rust slices, sliding
windows and splices. It first exhausts 2,088,705 pairs of binary strings
over two BMP characters (lengths 0–12 and 0–7). It then generates the
requested number of additional pairs up to 63 characters. The prefix
of alternating characters forces repeated candidate collisions.

`verify_loops` compiles nine loop forms at all eight integer widths.
For each program the first argument gives the number of scans to compare
with a separate model computing one iteration at a time. Check the exit
counter and sum on success or the first trap for invalid operands. The
generator includes empty loops, extrema, wraparound and signed divisors.

`mutate` edits one seed one to three times, then parses, checks, builds,
executes and renders whatever passes each stage. A rejected source or a
retired VM on an invalid operation is expected. A panic fails the run
and prints the one-trial seed. Iterations can repeat inputs. This gives
no coverage estimate. `verify_scans` compares each signal against a
separate Rust implementation of the [fixture](../crates/st/examples/workloads/cycle.st)
using the same input stream and a simulated clock. Increase the first
argument to extend either run. Keep this separate from scheduled edge
tests with real timers, which measure host jitter too.

### Live monitor and language service

After building the Web app and release binaries, run
`python3 -B scripts/ia2_local.py release --web`. The `release` suite includes
this step. It serves the built IDE from the isolated server, starts
`native_writes`, and inspects live SSE data using WebKit. It verifies
read-only and force-only tags, large integers, unit rendering, chart gaps,
unsigned write receipts, governance clamping and a delayed write across a
run replacement. WebSocket LSP edits cover UTF-16 positions, cross-file
references to an array of structures, typed enum values, named parameters,
a local masked by a field of the same spelling, and changes to dependencies.
No HTTP responses or WebSocket messages are mocked.
The runner can save `native-monitor.png` under `IA2_BROWSER_EVIDENCE_DIR`.

### Device-free browser checks in WebKit

After the locked Web dependencies are installed, run
`pnpm --dir apps/web exec playwright-core install webkit` once. On Linux,
install WebKit's system dependencies as needed using Playwright's
`install-deps webkit` command. If you set `PLAYWRIGHT_BROWSERS_PATH` for
installation, use the same path when running the gate.

The gate runs the following scripts against isolated projects and kernel-selected
loopback ports. All three commands use the Web assets in `apps/web/dist`
and debug binaries in `target/debug`. The gate honors `CARGO_TARGET_DIR`.

- `pnpm --dir apps/web test:operator-panel` resizes a setpoint entry,
  cancels it, then confirms one write and reads the value back.
- `pnpm --dir apps/web test:workbench` checks the source editor's LSP
  WebSocket during project opening. It records the matching initialize
  response and the client's initialized notification in `workbench.log`.
  The server loads its sibling `lsp-launcher`. Pressing F12 on the condition
  must move the cursor to its BOOL declaration. A second F12 jumps to a
  sibling with a Unicode name, and double-clicking a reference in Peek
  returns to the caller. The check covers saved and shadowed revisions,
  duplicate declarations, callee errors, oversized updates, a 65th
  document, an external edit during navigation, and the 4001
  refresh after a sibling save. It carries an unsaved draft across the
  navigation breakpoint, saves a renamed task
  instance, and runs, pauses and stops the schedule. A second project
  window checks that the global Stop action names the running project.
- `pnpm --dir apps/web test:hmi-hosts` uses the same screen in the IDE and
  standalone HMI. Its loopback gateway controls snapshot delivery for
  stale feedback, same-stream recovery and connection or run changes. The
  server and runtime still answer status reads and perform writes. It checks navigation,
  mapped-input warning geometry, trend gaps, alarms, write counts and
  independent runtime readback. The IDE journey switches to Arrange and back
  while a status reply is in flight. It also checks that property edits and
  drags retain their drafts on HTTP 412 and can be
  reapplied after a re-read.

The browser version and startup errors appear in each step log.
`browser/hmi-hosts/result.json` records the shared HMI run, including the
asset fingerprints, screen geometry, write requests and readback. Missing
browsers, missing libraries and failed assertions return a nonzero step
status and fail the selected gate. Later steps are marked `NOT_RUN` in
`summary.json` if an earlier step failed.

### Optional MQTT broker check

With `mosquitto`, `mosquitto_pub` and `mosquitto_sub` on PATH, run
`python3 -B scripts/acceptance_mqtt.py target/release/ia2-runtime`.
The script starts a private broker on loopback and copies the device-free
`native_writes` project into a temporary home. It exercises real QoS 1
messages, retained write rejection, run identity, alarm-independent
snapshot loss after a deliberate VM trap, broker restarts before and
after that trap, and the final offline announcement. It checks the
write outcomes through the separate HTTP audit ring. It does not use
an existing broker.

### Optional performance comparisons

After the release build, run on an idle host with the same power settings.
The checks start private loopback processes and use device-free projects.

```sh
python3 scripts/measure-scan.py --binary target/release/ia2-runtime --seconds 5 --period-ms 1 2 5
pnpm --dir apps/web test:monitor-load
python3 scripts/bench-monitor.py --tags 8192 --readers 12 --frames 90 target/release/ia2-runtime
```

The last command opens 12 event streams and 12 independent clients requesting
`/status` every 100 ms. It reports child CPU time (including startup and
shutdown), status response headers (`status_p50_us` and `status_p99_us`),
complete response times (`full_p50_us` and `full_p99_us`), publisher drops,
tap faults and scan overruns. `--samples` also returns `samples_us` in client
and request order. Each pair measures elapsed time to the headers and to
the complete body in whole microseconds. Subtract within each pair to time
the remaining read. JSON decoding is outside both intervals.
It checks status and snapshot agreement in each client's first and last
messages. With `--changing`, all tags advance every scan. This exercises
rendering when no row can be reused. Each reader of full images also
checks every first and last sample's raw DINT and display text against
the scan count plus its row index. To alternate builds, give two binary
paths and `--pairs 5`. Both need bound-address reporting. Older snapshots
without a sequence are checked for order by scan count. Missing sequence or
drop counters are reported as `null`, so those runs cannot prove gap-free
delivery. Use `--panel` to verify and measure compact status, with `--delta`
when measuring the HMI's two transport choices together. The default uses
one process per reader. `--client-mode threads` also measures the Python
interpreter's contention under load. Use `--retain` for a project with
retained values, or `--streams-only --frames 320` to measure just the
event streams. Repeat with `--delta` to measure incremental transmission.
That mode reconstructs all images and checks the tick value in every one.
The `event_bytes` and `status_bytes` fields count decoded JSON.
Use `--gzip` to negotiate compression. The `event_wire_bytes` and
`status_wire_bytes` fields count HTTP body bytes read, including SSE
delimiters and any gzip framing. They exclude HTTP headers, chunk lengths,
TLS, SSH and network overhead. Sampling ends before the stream closes.
Complete status timings include decompression when enabled. Compare
compression on and off with the same reader count, tag count and
subscription. A sparse tick counter favors incremental delivery.

The native acceptance run pairs a plain full stream with a gzip incremental
stream. It checks each row and the exact metadata at common sequence numbers
after a live write, then checks reconnection. WebKit also suppresses one
event during delivery and verifies recovery and the next real write.

For an older package, pass its absolute server and Web paths followed by
`--measure-only` to `test:monitor-load`. The WebKit run scrolls 1,000 changing
variables for 2.5 seconds and reports frame intervals and mounted rows.
The current build also checks a focused draft, filtering and the read-only
stopped frame. Compare like-for-like measurements across repeated runs.
The scan check reports observed cadence and misses. Neither measurement
establishes a real-time guarantee or a fieldbus round-trip budget.

### Shared operator operations in WebKit

After the release gate builds the Web assets and CLI, run
`pnpm --dir apps/web test:shared-operations`. The check uses a device-free
`operation_smoke` project on loopback. It compares native HMI and CLI
receipts for the same target and operation IDs, including a protected
run, Stop with missing feedback, a late Check and a dropped Start
response. Pass the built Web directory and an optional evidence
directory to keep screenshots and wire observations. Set
`IA2_OPERATION_BIN_DIR` to select the runtime and CLI from a release
package.

```sh
pnpm --dir apps/web test:shared-operations "$PWD/apps/web/dist" "$PWD/target/operation-evidence"
```

# Local regression

Use a separate checkout for each validation run. The full gate needs Python
3.8 or later, the system `ps` on macOS or procps on Linux, the Rust
toolchain, Node, and the pnpm version declared in `package.json`. Prepare
locked dependencies before going offline.

```sh
git submodule update --init --recursive
cargo fetch --locked
pnpm install --frozen-lockfile
python3 scripts/offline-regression.py
```

`just ci` invokes the same script. The full suite checks agent adaptation,
the runner's own fixtures, rustfmt and Clippy. It builds the debug server
before workspace tests, which generate the Web types and discover the CLI
and storage integration tests. It then builds the four release binaries,
type-checks and builds the Web app, runs its tests, and checks the Git diff.

Use `just release-check` or `python3 scripts/offline-regression.py --suite release`
for release validation on macOS or Linux. It adds the WebKit operator panel,
engineering workbench, and shared HMI checks to the full suite. Install the
browser for the locked Playwright version before running the offline gate.
Both suites build the debug LSP launcher beside the debug server for the
engineering editor. Use `--suite browser` to build these debug binaries,
the runtime and Web assets and run the browser checks and diff check.

Use `--suite cli` for the real server and CLI sim tests,
`--suite rust` for workspace tests, and `--suite web` for types, Web
build and Web tests. The `fmt` and `clippy` suites run only their named
check. Prepare dependencies separately for these suites as well. Cargo
runs offline using the selected checkout's target directory by default.
Use separate target directories and checkouts for concurrent runs.
`RUST_TEST_THREADS` can limit test concurrency and appears in the report.

## Evidence

Each run creates a new evidence directory under `target/offline-regression/`.
Use `--evidence-dir` to select another evidence parent outside tracked
sources. The runner prints each command and captures both output streams in
that step's log. `summary.json` records the actual exit codes, UTC+8
timestamps, ignored or filtered test output, checkout identity, tool
versions and dependency lock hashes. Use `--base COMMIT` to record a fixed
comparison base. The diff step checks against this base, or against HEAD
when no base is available. A dirty run records its Git status and tracked
diff hash.

A failed step stops the suite and leaves later steps marked `NOT_RUN`.
SIGINT and SIGTERM stop the active command's private session, including
the test servers' process groups. The runner sends SIGTERM first and
escalates to SIGKILL if active processes remain. The interrupted step
records `FAIL`, its end time, the signal, the command's original exit
status (or a `status_error`), and the cleanup attempts and outcome.
Cleanup passes after the session has no active processes. The runner exits
130 for SIGINT or 143 for SIGTERM. Each invocation runs the selected suite
from the start.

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

Set `IA2_TEST_SERVER_LOG_DIR` to keep the startup fault fixtures' original
`launch.txt`, `stdout.log`, and `stderr.log` alongside the outer test output.

```sh
IA2_TEST_SERVER_LOG_DIR="$PWD/target/startup-fault-evidence" \
  cargo test --locked -p ia2-cli --test sim_e2e test_server_fixtures:: -- --nocapture
```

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
  The server loads its sibling `lsp-launcher`. The journey then takes an
  editor draft across the navigation breakpoint, saves a renamed task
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

### Optional performance comparisons

After the release build, run on an idle host with the same power settings.
Both checks start private loopback processes and use device-free projects.

```sh
python3 scripts/measure-scan.py --binary target/release/ia2-runtime --seconds 5 --period-ms 1 2 5
pnpm --dir apps/web test:monitor-load
```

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

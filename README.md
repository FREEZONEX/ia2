# IA2

A simple, agent-first IDE + runtime for IEC 61131-3 PLC programming.

IA2 compiles Structured Text locally in Rust. The IDE server, `cs` and
headless runtime use the same compiler and execution engine. Each scheduled
PROGRAM has its own state. The host controls cadence, pause, step, I/O and
recovery. See the [engine design and limits](docs/adr/0003-native-engine.md),
[local validation guide](docs/local-regression.md) and
[measured results and regressions](docs/benchmarks/native.md).

[Download v0.4.0 · 下载 · ダウンロード](https://github.com/FREEZONEX/ia2/releases/tag/v0.4.0)
or read the [English, Chinese and Japanese release notes](docs/releases/v0.4.0.md).
The binary packages include the Web IDE, CLI, runtime, language server,
library, offline examples and a local launcher.

**Windows x64** · [Download the r2 ZIP](https://github.com/FREEZONEX/ia2/releases/download/v0.4.0/ia2-v0.4.0-windows-x86_64-web-r2.zip),
[check its SHA-256](https://github.com/FREEZONEX/ia2/releases/download/v0.4.0/SHA256SUMS.windows-r2),
choose **Extract All** into a writable folder and double-click **IA2.exe**.
No installer or development tools are required. The console prints the local
URL. Keep it open, select **native_writes → Tasks → Run project**, then
search for **Tick** in Monitor. Choose **Stop project** and press Ctrl+C
in the console to exit. A second launch from the same folder uses the
existing server. Quit before copying the `state` folder into a fresh extraction.
Internal projects move with it. Back up external projects separately.

The Windows ZIP is unsigned. All four r2 packages use
[1a04822a](https://github.com/FREEZONEX/ia2/tree/1a04822a0c4d67ab75c274eeac01ce1606617d80).
The v0.4.0 tag and earlier downloads remain available.

**Before running an existing Modbus project**, compare a copy with your
backup. If a writable channel was switched to read-only and back or its
register type changed, check **Tune** for **Stop / Trip failsafe**, write deadband,
scaling and bit number. Earlier editors could lose these settings on save.
Updating cannot recover lost values.

Check the stop receipt and independent feedback. On a slow link, the old
builds could time out before writing every output. The r2 client groups
adjacent outputs within limits confirmed on the current connection.
Sparse addresses, a new connection and single-write devices can still
exhaust the deadline. Verify every unconfirmed output.

If you reuse the same URL, save your drafts and force a reload of the IDE
and HMI (Ctrl+Shift+R on Windows), or use a new private window. An earlier
version of the editor may still be in the browser cache.

See the [Windows results](docs/releases/v0.4.0-windows.md) and
[verification steps](docs/local-regression.md#windows-x64).

https://github.com/user-attachments/assets/e363937c-cf95-4b37-971d-4bcc532c960f

[Video credits](docs/assets/showreel-credits.md)

## Install it for your coding agent

IA2 is built so a coding agent drives it (Claude Code, Cursor, Codex…). **Two ways to install the skill:**

**A · Just tell your agent** — it runs everything below for you (installs the skill, builds the binaries, starts the server):

> **"Install the industrial-automation-skill from https://github.com/FREEZONEX/ia2"**

**B · Run `npx skills` yourself:**

```bash
npx skills add https://github.com/FREEZONEX/ia2/tree/main/.claude/skills/industrial-automation-skill
```

That's the [vercel-labs/skills](https://github.com/vercel-labs/skills) installer — it drops the skill **and its `references/` + `checklists/`** where your agent looks: `.claude/skills/` for Claude Code, the [Agent Skills](https://agentskills.io) standard `.agents/skills/` for most others (add `-g` for every project; `-a claude-code`, `-a codex`, `-a kimi-code-cli`, `-a cursor`… to pin the agent).

### The binaries — `cs` + `ia2-server`

The skill drives a small Rust CLI and a local server. Both routes need
[Rust](https://rustup.rs) 1.95 or newer. Route **A** builds the binaries
for you. For route **B**, build them once from the checkout.

```bash
git clone https://github.com/FREEZONEX/ia2
cd ia2 && ./scripts/install-skill.sh
```

`scripts/install-skill.sh` builds `cs`, `ia2-server` and the native ST language service `lsp-launcher` using `Cargo.lock`. It installs them together in `~/.local/bin` and installs the skill and function block library.
For Web development, [generate the TypeScript bindings](#run-the-ide) from the Rust workspace as a separate step.

Already have a clone and only want local agent discovery, with no build or network access? Run `./scripts/install-skill.sh --skill-only`. It copies the complete skill and creates the Codex-native `~/.agents/skills/industrial-automation-skill` discovery link without touching binaries or hardware.

For repository work in Codex, open the **IA2 Git root** as the workspace, or launch with `codex --cd /path/to/ia2`. Codex discovers `AGENTS.md` and repository skills by walking from its current directory up to the Git root; launching from a parent folder that merely contains the nested `ia2` checkout will not load IA2's repository contract.

1. **Start the server:** `ia2-server --bind 127.0.0.1:3001 &`
2. **Restart your agent session** so it discovers the skill.

Now just ask your agent to build a PLC program — it will author ST / LD / FBD / SFC, compile, wire Modbus / EtherCAT / OPC UA / CANopen I/O, run and debug the scan loop, and deploy to edge boxes, all through `cs`. Start with `cs --help` and the skill under `.claude/skills/industrial-automation-skill/`.


## Shared HMI and CLI operations

Open the device-free [coordinated cycle example](examples/operation_smoke/README.md)
to check, submit and read back a group of parameters. Start is a separate
action. The panel and `cs get runtime/operations` show the same PLC
versions and receipts. Use `cs api POST /api/runtime/operations/cycle`
for commands. [HTTP contract](docs/api.md#shared-operator-operations)

## Quickstart

### Verify the backend without hardware

From a regular checkout on macOS or Linux with Python 3 and Rust 1.95 or newer,
run the following commands. The compiler, VM, standard function blocks and
editor service all ship in this checkout.

```bash
cargo fetch --locked
python3 scripts/offline-regression.py --suite native
```

The gate builds the release binaries and checks temporary copies of the
[ST examples](examples/native_st), [arrays and structures](examples/native_data),
[bulk copies, reductions and channel calibration](examples/native_bulk), [timers and counters](examples/native_blocks),
[date calculations](examples/native_calendar), [selection and loops](examples/native_selection),
[block arrays](examples/native_channels), [256-channel cyclic processing](examples/native_process),
[alarm precision](examples/native_alarms), [fault locations](examples/native_faults),
[text operations](examples/native_strings), [indexed references](examples/native_refs),
[retained FB state](examples/native_retain), [recipe recovery](examples/native_recipes),
[instance selection](examples/native_instances), [shared task timing](examples/native_tasks),
[write receipts](examples/native_writes)
and the [process library](library/process-control). It uses private loopback
listeners, an empty project registry and no field devices.

`cs check` validates local sources together. `P9002` indicates incomplete
analysis after earlier errors or a compiler limit. Correct the first
errors and repeat the check before running the project.

### Reproduce a scan from a checkout

With a built `cs`, run the same virtual clock as the IDE directly from
disk. These commands open no server or device.

```bash
target/release/cs sim run examples/native_writes/scenarios/pulse.toml --virtual \
  --project-dir examples/native_writes --watch left.Running,right.Tick --trace pulse.jsonl
target/release/cs sim run examples/native_faults/scenarios/diagrams.toml --virtual \
  --project-dir examples/native_faults --watch accepted,windowCount
```

The first recording spans 81 timestamps. An empty cell means the slower
task did not run at that instant. The second scenario expects a divide by
zero and traces it through ST, SFC, FBD and LD. Its fault report shows
the actual operation `DINT#120 / DINT#0`, while the last recorded
`windowCount` is still 4. Choose a regular trace
file separate from the scenario. On either clock, `cs sim run --json` lists
any input limits applied by write governance in `clamps`.
For a live local run, follow the frames in Monitor or read `cs runtime status --json`.
The editor checks the source revision before navigating.

### Run the IDE

```bash
# one-time
. "$HOME/.cargo/env"
cargo fetch --locked
pnpm install --frozen-lockfile
cargo test --locked --workspace --lib --bins export_bindings_

# dev mode — two terminals
pnpm --filter @cs/web dev      # → http://localhost:3000
cargo run -p server            # → http://localhost:3001

# OR single origin: server hosts the built UI itself
pnpm --filter @cs/web build
cargo run -p server --release -- --static-dir apps/web/dist
```

### Drive it from the CLI

```bash
cargo build --locked -p ia2-cli
alias cs=./target/debug/cs

# the mental model is bash-sized: 4 resource verbs + an API escape hatch
cs ls                                   # what resource kinds exist? (start here)
cs ls pous                              # enumerate any collection
cs get devices/plc1 --etag-file plc1.etag > cfg.json   # preserve this read's version
# edit cfg.json, then replace only the version just read:
cs set devices/plc1 --from cfg.json --if-match @plc1.etag
cs rm  hmi/overview                     # delete
cs get edges/pi --etag-file pi.etag
cs api POST /api/edges/pi/attach --if-match @pi.etag  # reject a changed target

# author + validate (offline where possible)
cs check pous/safe_start.ld.json        # validate any language; `cs check P0002` explains a code
cs project check ~/Documents/IA2/demo   # full compile
printf '...' | cs set pous/motor.ld.json --from -   # extension picks the language
cs library import process-control --blocks fb_pid.st

# wiring / scheduling / alarms — single-doc configs, one shape each
cs get iomap --etag-file iomap.etag > iomap.json
cs get tasks --etag-file tasks.etag > tasks.json
cs get alarms --etag-file alarms.etag > alarms.json
# edit these documents, preserving other writers' fields, then:
cs set iomap --from iomap.json --if-match @iomap.etag
cs set tasks --from tasks.json --if-match @tasks.etag
cs set alarms --from alarms.json --if-match @alarms.etag

# run · simulate · debug
cs run                                  # schedule everything in tasks.toml
# Waits for the previous run's device cleanup, including late reconnects.
# A 409 after 10 s starts nothing; retry after cleanup finishes.
cs sim run scenarios/pulse.toml --virtual --json  # logical clock, e.g. examples/native_writes
# This cold run uses a private VM per instance. It leaves the live run alone.
# In examples/eg_gear_incycle, keep the explicit _sim NIC.
cs sim run scenarios/rearm.toml --virtual --json  # 116 gear updates at 2 ms
# Use the default clock for physical I/O, scan_sync, RETAIN and watchdogs.
cs sim run scenarios/fill.toml          # PROVE behaviour against the sim device layer — CI-ready
# Use a matching server. Run IDs guard live commands and cleanup.
# Integer assertions retain 64-bit precision. Quote a ULINT above 2^63-1.
# A momentary command can use set = { var = "start", value = true, pulse_ms = 500 }.
# Terminal-fault scenarios use expect_fault = { contains = "...", within_ms = 5000 }.
# See examples/execution_budget for an ST infinite-loop regression.
cs runtime status                       # compare running_project with the selected project
cs get runtime/status                   # configuration_source=running shows the launch plan
cs get runtime/timing                   # per-instance start delay, duration percentiles and deadline misses
cs get edges/field_pi/timing            # same measurements for a configured edge
cs runtime snapshot --vars level,pump   # live values
cs runtime force pump_pct 50.0          # live type determines encoding
cs runtime write parts 9007199254740993 # exact for a ULINT, even above 2^53
cs runtime write settle LT#1250000ns    # matching typed scalar, here LTIME
cs runtime write gain LREAL#0.5         # decimal point needs digits on both sides
# For --edge NAME use matching IDE and edge builds. Writes and forces
# carry the run ID observed with the target type. Review any 409 before retrying.
cs get runtime/alarms && cs runtime ack level_high
cs get runtime/history --query vars=level   # 1 Hz, up to 7,200 points per tag
cs get runtime/history/previous --query vars=level   # last sampled run of this project
cs get edges/field_pi/history/previous --query vars=level   # previous edge run
cs stop                                 # global local stop, also cancels pending starts

# ship it
cs set edges/field_pi --host pi@plc.local
cs deploy field_pi                      # tar → ssh → versioned swap → systemd restart — and it
                                        # FAILS honestly if the unit didn't restart

# wrap a whole multi-step workflow in one steady takeover session
cs agent run --label "build my_line" -- bash -c 'cs project create my_line; cs set pous/...; cs run'
```

Try the [simulated tank](examples/loop_overview/) to generate a live HMI
and compare commands with feedback without hardware. The
[Modbus TCP loopback](examples/modbus_loopback/) sends a valve command and
simulated flow through the built-in demo slave. Run `track.toml` to check
two setpoints and `limits.toml` to check both limits and recovery.
The latter then trips the scan watchdog and checks the coil and both
registers for zero. Use only the private demo listener for these scenarios.

In **Devices**, save a Modbus connection, use **Read range** on the saved
device and review the offsets before adding the results as read-only
channels. Save the channels before linking them to scheduled instances.
For multiple instances use **Tasks → Run project**. In `cs runtime status`,
check `unconfirmed_outputs` and `output_error` separately from poll age.
A successful read cannot confirm a rejected write.
Use **Monitor → Timing** to compare actual scan rate, missed deadlines and
bus round trips. Check **Longest poll gap** (`max_poll_gap` in
`cs runtime status`) for pauses between successful Modbus reads. A fast
reply can follow a long pause. The last frame after Stop is historical. Verify device
outputs separately. `cs stop` returns on request. Match `run_id` in
`cs runtime status --json` and inspect `teardown.pending`,
`teardown.error` and `teardown.failsafe_status` for the final result.
By default `cs sim run` also checks device cleanup before reporting success.
An unexpected output inhibit fails the scenario even if the VM keeps
scanning. After Stop check `teardown.watchdog_tripped` and `teardown.latch_reason`.
If five consecutive deadlines triggered it, `teardown.timer.watchdog` preserves
each start delay and execution duration. Linux inherits scheduling by default.
When explicitly requested, `cs runtime status` shows the timer thread's
verified `SCHED_RR` priority. Windows uses a high-resolution timer and
requests relative priority +2 on the scan thread in a normal process.
The [Modbus I/O thread](docs/edge-deploy.md#experimental-scan-diagnostics-offline-preparation)
runs separately and normally requests +1. `cs runtime status` shows the
verified **scan** setting. Set `IA2_WINDOWS_SCAN_PRIORITY=0`
before launch to keep the inherited policy. A desktop OS can still miss
deadlines. On macOS the [scan thread](docs/edge-deploy.md#experimental-scan-diagnostics-offline-preparation)
requests higher relative importance under ordinary time sharing. Set
`IA2_MACOS_SCAN_PRECEDENCE=0` before launching IA2 to inherit the launcher policy.
`expect_never` checks consecutive published samples and fails on a gap.
Use `--trace run.jsonl` to inspect the sequence and each observed value.
Both panels accept [incremental monitoring](docs/api.md#incremental-event-streams)
and recover from a complete sample after reconnecting.

Every command's `--help` explains when to call it and
what to call next — written for agent readers.

After an output latch, inspect `cs get runtime/status` or `cs probe <edge>`:
normal output publication is inhibited, while `failsafe_status` separately
reports pending, acknowledged and unconfirmed adapter safe-value attempts.
An adapter acknowledgement does not confirm wire delivery or physical outputs.

Existing documents require the ETag from the original read, or explicit
`cs set --force` for an intentional full replacement. A stale version gets
HTTP 412 / CLI exit 2. Re-read and reapply your edits. A second server
editing the same project can get HTTP 503 during a write. Read the current
version before retrying. New named resources need no flag. See the
[document version contract](docs/api.md#document-versions-and-concurrent-edits).

Capture the screen version with `cs get hmi/overview --etag-file overview.etag`
before authoring layout operations. Submit your edits with
`cs hmi op overview --from ops.json --if-match @overview.etag --etag-file overview.etag`.
The version file advances after success. Raw HTTP HMI edit batches require
`If-Match`. See [the HMI API contract](docs/api.md#hmi-edit-preconditions).

Use `cs api POST /api/axis-replay --from replay.json` to evaluate
recorded axis motion and compare parameter trials offline. See the
[axis tuning milestone and roadmap](docs/axis-tuning.md).

The opt-in [edge axis capture](docs/api.md#edge-axis-capture) records the
existing synchronized EtherCAT exchange and exports that replay format.
Use `cs --server http://127.0.0.1:13001 api GET /axis-capture/<device>`
to read the capture status over the edge's loopback monitor connection.

## Project on disk

```
~/Documents/IA2/
└── my_project/
    ├── project.toml         metadata + version
    ├── tasks.toml           task → program scheduling
    ├── iomap.toml           variable ↔ device-channel wiring
    ├── pous/
    │   ├── cascade_pid.st         IEC Structured Text
    │   ├── motor_seal.ld.json     Ladder Diagram (JSON authored)
    │   ├── click_counter.fbd.json Function Block Diagram
    │   └── batch_sequence.sfc.json Sequential Function Chart
    ├── devices/             Modbus / EtherCAT / OPC UA / CANopen devices
    └── edges/               Deploy targets (Linux edge boxes)
```

JSON for graphical languages (not PLCopen XML) so agents and
`git diff` can read it. LD / FBD / SFC are transpiled to ST before
compilation by `ia2-st`. Inspect the generated source with
`cs transpile foo.ld.json`. `alarms.toml` declares alarm conditions
(limit + deadband + delay + severity) that the runtime's alarm engine
evaluates — with an ISA-18.2-shaped ack/journal lifecycle — and
`scenarios/*.toml` hold `cs sim` scenarios that prove the program's
behaviour against the simulated device layer before deploy.

## Edge deployment

`crates/runtime/` builds the `ia2-runtime` binary — headless, designed
for Linux edge boxes. Install the systemd unit (`infra/ia2.service`);
its `INSTALL_DIR` is the single source of truth for where the runtime
and project live, and the edge's `install_dir` must match it (`cs
deploy` warns on drift). `cs deploy <edge>` then tars the project over
SSH. For an enabled system unit, Deploy stops it, swaps `current`
atomically and restarts it. Grant noninteractive access to both
`systemctl stop ia2` and `systemctl restart ia2` on that host. The
[handover and recovery rules](docs/edge-deploy.md#rollback) cover failed
starts, lost connections and earlier service files.

The server reaches a deployed runtime over `ssh + curl` to its HTTP
monitor: it tries the configured `runtime_port`, then falls back to
systemd — the unit's `--bind` port and `ActiveState` — so a wrong or
changed port (or a stopped service) gives a clear answer instead of a
blind failure. A transient EtherCAT bring-up timeout is retried rather
than left dead until a manual restart. See `docs/edge-deploy.md`.

Proposed product capability: [device parameter state and change tracking](docs/field-state-design.md)
— timestamped observations shared by the API, CLI and UI, with explicit historical
state and evidence references. See the [review and regression plan](docs/field-state-regression.md).

## Agent skill (Claude Code · Codex · Kimi Code · Cursor · …)

The repo ships an [Agent Skills](https://agentskills.io)-format skill at
**`.claude/skills/industrial-automation-skill/`** (canonical copy),
mirrored at **`.agents/skills/industrial-automation-skill`** — the
standard path [Codex](https://developers.openai.com/codex/skills), Kimi Code, Cursor, Gemini CLI and others scan.
The mirror is a committed symlink, so it needs a symlink-capable
checkout (on Windows: `core.symlinks=true` / Developer Mode) —
without one, point your agent at the canonical `.claude/skills/`
copy, which always works.
Repo-root **`AGENTS.md`** (which `CLAUDE.md` imports) is the working
contract for changing this repo and points agents whose harness doesn't
scan skill directories at the skill by hand.

In Claude Code the skill auto-loads on PLC/automation work matching the
skill's description (words like "IEC 61131-3", "PLC", "Modbus",
"EtherCAT", "cs CLI"); in
Codex / Kimi Code it's discovered from `.agents/skills` (implicitly by
description match, or explicitly as `$industrial-automation-skill` in
Codex, or `/skill:industrial-automation-skill` in hosts that use that
syntax). Either way it teaches the agent
the whole `cs` workflow: the meta-primitive mental model (`ls/get/set/rm` + `api`),
the mandatory `cs agent run` session pattern, end-to-end recipes
including scenario simulation and alarms/history, the exact
device/iomap/tasks/alarms JSON shapes, supported ST syntax and limits, and a troubleshooting table. It also carries three
checklists: `first-contact` (find the local server port, see what's
open), `offline-readiness` (separate simulation proof from bench
evidence), and `handoff` (compile clean, release forces, report state)
— so an agent starts and finishes a task the right way.

It's committed (not gitignored) so every contributor and CI agent gets
the same playbook. Skim `SKILL.md` to see what an agent is told. Run
`./scripts/check-agent-adaptation.sh` for an offline contract check of
`AGENTS.md`, skill metadata, repository discovery, and the skill-only
installer; the check never contacts a server, network, or hardware.


The [Tier0 control bridge reference](examples/tier0-control/README.md) demonstrates authenticated local setpoint requests, durable result recovery, and loopback fault-injection tests. It is a laboratory example; event/sample authentication and hardware acceptance remain pending.

## License

IA2 is licensed under [Apache-2.0](LICENSE). Third-party dependencies retain their respective licenses.


### Live SDO upload (read only)

`cs get runtime/sdo/<device>/<slave>/<index>/<subindex>` and
`cs --project <project> get edges/<edge>/sdo/<device>/<slave>/<index>/<subindex>`
read a scalar through the running master. Slave is zero based; hexadecimal indexes
require `0x`. Example: `cs get runtime/sdo/bus/1/0x2008/1`.

Device names may include folders: `runtime/sdo/motion/bus/1/0x2008/1`.
The last three path segments are always slave/index/subindex. For an edge path
with more than one possible `/sdo/` separator, percent-encode the slashes inside
its edge/device names, for example
`edges/plant%2Fsdo%2Fedge-a/sdo/motion%2Fsdo%2Fbus/1/0x2008/1`.
SDO name escapes are decoded once; encode a literal `%` as `%25`.

For edge requests, SDO matching also requires decimal slave/subindex fields and
a decimal or `0x` hexadecimal index. Numeric ranges are checked by the server.
Other suffixes retain normal edge configuration/subread meaning, even under a
folder named `sdo`. If an edge name itself matches the entire SDO grammar, read
its configuration with `cs api GET /api/edges/<percent-encoded-full-name>`.

`cs api GET '/api/runtime/sdo?device=bus&slave=1&index=0x2008&subindex=1'`
is equivalent. There is no SDO set/rm resource.

Opt-in EtherCAT bus-clocked scans and their offline regression fixture are
documented in [the cycle handoff contract](docs/scan-cycle-handoff.md). Inspect
the bounded sequence diagnostics with `cs get runtime/status`.


RETAIN storage and recovery: [identity, compatible layouts, migration and loss
budgets](docs/retain-recovery.md). Inspect a declared persistent run through
`cs get runtime/retain` and `cs get runtime/retain/checkpoint`. The latter
exports the exact file, decoded state and receipt as validated JSON. Fixed
arrays and structures use one key per supported scalar field or element.
The Monitor and edge panel show recovery and storage health. Legacy files require an explicit,
source-preserving transition to schema 3.

### Inspect the engineering state

The EtherCAT device editor includes **Engineering state**: explicit read-only
parameter observations, saved history and position-retention explanations.
The same evidence is available through `cs get runtime/engineering-state` and
`cs get edges/<name>/engineering-state`; refresh with `cs api POST` as documented
in [Engineering state](docs/engineering-state.md). Stored readings carry their
identity, time and errors. A configured absolute mode is not automatically a
verified machine reference.

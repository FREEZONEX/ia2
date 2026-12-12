# IA2

A simple, agent-first IDE + runtime for IEC 61131-3 PLC programming.

> Positioned against Codesys / TwinCAT / Step 7 — same standard,
> 1/50 the complexity. **Agents (Claude Code, Codex, Cursor) are
> first-class users alongside humans.** Every feature reachable via
> GUI is also reachable via the `cs` CLI and the HTTP API.

https://github.com/user-attachments/assets/9538ff38-0967-4cb3-a845-b86e1bba5eeb

[Run the tank simulation](examples/loop_overview/README.md) · [Video credits](docs/assets/showreel-credits.md)

## Install it for your coding agent

IA2 is built so a coding agent drives it (Claude Code, Cursor, Codex…). **Two ways to install the skill:**

**A · Just tell your agent** — it runs everything below for you (installs the skill, builds the binaries, starts the server):

> **"Install the industrial-automation-skill from https://github.com/supcon-international/ia2"**

**B · Run `npx skills` yourself:**

```bash
npx skills add https://github.com/supcon-international/ia2/tree/main/.claude/skills/industrial-automation-skill
```

That's the [vercel-labs/skills](https://github.com/vercel-labs/skills) installer — it drops the skill **and its `references/` + `checklists/`** where your agent looks: `.claude/skills/` for Claude Code, the [Agent Skills](https://agentskills.io) standard `.agents/skills/` for most others (add `-g` for every project; `-a claude-code`, `-a codex`, `-a kimi-code-cli`, `-a cursor`… to pin the agent).

### The binaries — `cs` + `ia2-server`

The skill drives a small Rust CLI and a local server. Route **A** builds them for you; on route **B** (or to do it by hand) build once — needs the Rust toolchain ([rustup.rs](https://rustup.rs)):

```bash
git clone --recursive https://github.com/supcon-international/ia2
cd ia2 && ./scripts/install-skill.sh
```

`scripts/install-skill.sh` builds `cs` + `ia2-server` (plus its `lsp-launcher` sidecar for editor language support) into `~/.local/bin` (it also installs the skill, so it doubles as a no-`npx`, do-everything one-shot). Then:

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

### Run the IDE

```bash
# one-time
. "$HOME/.cargo/env"
pnpm install
cargo test -p server   # populates apps/web/src/types/generated/

# dev mode — two terminals
pnpm --filter @cs/web dev      # → http://localhost:3000
cargo run -p server            # → http://localhost:3001

# OR single origin: server hosts the built UI itself
pnpm --filter @cs/web build
cargo run -p server --release -- --static-dir apps/web/dist
```

### Drive it from the CLI

```bash
cargo build -p ia2-cli
alias cs=./target/debug/cs

# the mental model is bash-sized: 4 resource verbs + an API escape hatch
cs ls                                   # what resource kinds exist? (start here)
cs ls pous                              # enumerate any collection
cs get devices/plc1 --etag-file plc1.etag > cfg.json   # preserve this read's version
# edit cfg.json, then replace only the version just read:
cs set devices/plc1 --from cfg.json --if-match @plc1.etag
cs rm  hmi/overview                     # delete
cs api POST /api/edges/pi/attach        # anything else in docs/api.md — full parity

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
cs sim run scenarios/fill.toml          # PROVE behaviour against the sim device layer — CI-ready
# Terminal-fault scenarios use expect_fault = { contains = "...", within_ms = 5000 }.
# See examples/execution_budget for an ST infinite-loop regression.
cs runtime status                       # compare running_project with the selected project
cs runtime snapshot --vars level,pump   # live values
cs runtime force pump_pct 50.0          # type-aware: REAL bit-packed, BOOL as 0/1
cs get runtime/alarms && cs runtime ack level_high
cs get runtime/history --query vars=level   # 1 Hz historian, ~2 h window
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
simulated flow through the built-in demo slave and tracks two setpoints.
For commissioning, save the device, probe the target and import selected
points before mapping them.
Use **Monitor → Timing** to compare actual scan rate, missed deadlines and
bus round trips. The last frame after Stop is historical. Verify device
outputs separately.

Every command's `--help` explains when to call it and
what to call next — written for agent readers.

After an output latch, inspect `cs get runtime/status` or `cs probe <edge>`:
normal output publication is inhibited, while `failsafe_status` separately
reports pending, acknowledged and unconfirmed adapter safe-value attempts.
An adapter acknowledgement does not confirm wire delivery or physical outputs.

Existing documents require the ETag from the original read, or explicit
`cs set --force` for an intentional full replacement. A stale version gets
HTTP 412 / CLI exit 2: re-read and reapply your edit, without discarding the
other writer's changes. New named resources need no flag. Raw `cs api`
whole-document PUTs are unconditional unless a precondition is sent.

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
reaching ironplc; the intermediate ST is observable via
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
SSH, swaps the `current` symlink atomically, and restarts the unit.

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
device/iomap/tasks/alarms JSON shapes, IEC 61131-3 quirks ironplc
actually accepts, and a troubleshooting table. It also carries three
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

IA2 is licensed under [Apache-2.0](LICENSE). Vendored IronPLC carries its own
[MIT license](vendor/ironplc/LICENSE); other dependencies retain their respective licenses.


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
`cs get runtime/retain` and `cs get runtime/retain/checkpoint`; the same result is
visible in the Monitor and edge panel. Legacy files require an explicit,
source-preserving transition to schema 3.

### Inspect the engineering state

The EtherCAT device editor includes **Engineering state**: explicit read-only
parameter observations, saved history and position-retention explanations.
The same evidence is available through `cs get runtime/engineering-state` and
`cs get edges/<name>/engineering-state`; refresh with `cs api POST` as documented
in [Engineering state](docs/engineering-state.md). Stored readings carry their
identity, time and errors. A configured absolute mode is not automatically a
verified machine reference.

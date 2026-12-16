# ADR-0001: ironplc / IA2 responsibility boundary

> Historical decision from 2026-06-13. Superseded by
> [ADR-0003](0003-native-engine.md) on 2026-12-13. This file records
> the previous build and patch provenance. Use ADR-0003 for current work.

Updated: 2026-09-23 — unpatched upstream v0.244.0, single IA2 scheduler.
Updated: 2026-09-23 — released upstream v0.246.0; SFC state follows step-name encoding.
Updated: 2026-10-08 — released upstream v0.248.0; bounded scans through the public instruction hook.

## Context

IA2 uses ironplc (parser / analyzer / codegen / container / vm / dsl) via a
vendored submodule. Audit findings:

- `crates/ironplc-bridge` is the **only** crate that imports ironplc
  directly (lsp-launcher merely calls `ironplc-cli::lsp::start()`).
  server / cli / runtime see only the bridge's `Container` /
  `ProgramHandle` / `VarSnapshot` types — no leakage.
- The vendored ironplc was previously **unmodified upstream** (pinned
  31c40c69, v0.212.0 line).
- The original bridge covered upstream gaps in four places, and "who owns
  what" was never written down as a decision:
  1. codegen doesn't populate `container.task_table` → the VM's
     `next_due_us()` is always None, so the bridge schedules with its own
     tasks.toml-interval sleep (a single cadence);
  2. the VM's `find_program()` executes only the first PROGRAM in a
     container → the server used to reject multi-PROGRAM `tasks.toml`;
  3. codegen drops the `VAR RETAIN` qualifier → the bridge extracts retain
     variable names from the AST before codegen;
  4. the VM write API was only `write_variable(i32)` → LREAL input mapping
     was skipped and RETAIN truncated 64-bit types.

Upstream v0.244.0 now supplies the task table and full-width write API
(gaps 1 and 4). Separate PROGRAM containers and AST-based RETAIN extraction
remain necessary. A populated cyclic task table creates a new hazard:
IA2 and the VM could both gate execution, counting a paused step without
executing it. IA2 therefore normalizes loaded units to freewheeling tasks;
only its `UnitClock` governs cadence, pause, resume and step.

## Decision: boundary principle

**ironplc owns "the language": IEC 61131-3 text → one scan cycle of an
executable unit.**
**IA2 owns "the engineering": orchestrating N executable units into a
plant's control layer.**

| Capability | Owner | Form |
|---|---|---|
| Parse / semantic analysis / problem codes + RST docs | ironplc | bridge passes `CheckDiagnostic` through |
| Bytecode container + debug section | ironplc | bridge consumes `VariableRenderer`; supplies exact parser sources for hashes/line maps |
| VM: execute one container's one scan (`run_round`), variable read/write | ironplc | bridge holds `VmRunning` |
| LSP server (syntax / symbols / semantic tokens) | ironplc | lsp-launcher starts it; **diagnostics do NOT go through the LSP** (single-file view), they go through IA2's project-aware `/api/check` |
| CONFIGURATION synthesis (tasks.toml → IEC text) | IA2 bridge | `synthesize_configuration` |
| Task scheduling (multi-task cadence, multi-PROGRAM orchestration) | **IA2 bridge** | see "multi-PROGRAM design" below |
| RETAIN extraction + persistence + restore | IA2 bridge | AST extraction + `retain.rs` on-disk format |
| I/O: devices, channels, mappings, failsafe, watchdog | IA2 (iocore / iomap-*) | the VM is unaware of it |
| Engineering model: projects / libraries / Edge / deploy / IDE / HTTP API | IA2 | — |

Criterion: anything the IEC 61131-3 standard text defines (syntax, types,
single-POU execution) belongs to ironplc; anything that "makes it a
product beyond the standard" (scheduling policy, persistence format,
hardware, multi-project, IDE) belongs to IA2. **Don't push engineering
concepts into the vendor, and don't reimplement the language in IA2.**

## Decision: vendor strategy (released upstream pin, no active patches)

The submodule points directly at `https://github.com/ironplc/ironplc.git`,
tag [v0.248.0](https://github.com/ironplc/ironplc/releases/tag/v0.248.0),
commit `80a1aa8bdaa8c1da948f0ff56c7b6f35913e9524` — an upstream **release**
(not a pre-release). There are no IA2 source patches in the submodule.

v0.248.0 over v0.246.0:

- Integer `LIMIT` with MN > MX returns MX instead of panicking; unsigned
  `ABS` preserves its value and LINT powers use the full exponent (upstream
  [#1859](https://github.com/ironplc/ironplc/pull/1859), first released in
  v0.247.0). Bridge regressions execute all four integer LIMIT lanes and
  the unsigned ABS / large-exponent cases.
- Code generation takes `CleanAnalysis`, enforcing the diagnostic gate
  already used by IA2. `Vm::load` now returns a Result and rejects invalid
  call-depth metadata before initialization. Bridge callers handle both
  API changes; the existing start-failure fault remains visible.
- Upstream codegen invariant panics are converted to internal diagnostics
  ([#2080](https://github.com/ironplc/ironplc/pull/2080)). This does not prove
  every possible compiler input or hand-built container is panic-free.
- The later upstream uptime/scope/scheduler fixes #2152/#2142/#2153 are
  outside this release. Upgrading to it does not itself interrupt ST loops.

Historical v0.246.0 changes over the v0.244.0 pre-release that IA2 #61 surveyed:

- A `STRING` literal holding a character outside Latin-1 is rejected
  (P4052, ironplc [#1733](https://github.com/ironplc/ironplc/issues/1733))
  instead of silently keeping each character's low byte. The SFC
  transpiler therefore lowers a chart whose step names are not all
  Latin-1 to `WSTRING` state and literals; Latin-1 charts keep the
  historical `STRING` lowering unchanged.
- New analysis errors, some for programs that used to compile into
  silently wrong code: a name declared twice in one scope, including
  names that differ only in case (P4014); the same function block or type
  declared in two POU files, where the last one used to win (P4013,
  P2007); a `FUNCTION` holding a function block instance (P4054); a
  `CASE` selector that is not an integer or enumeration, bit strings
  included (P4053); an inverted `CASE` range (P4051). Every project under
  `examples/` and the process-control library validate with identical
  diagnostics on both versions.
- A configuration and a type of the same name are now a duplicate
  declaration, so the synthesized CONFIGURATION is named
  `__ia2_configuration` (it was `config`, which rejected a project's own
  `TYPE Config`).
- P9999 diagnostics carry the source span of the construct
  (ironplc [#1734](https://github.com/ironplc/ironplc/issues/1734)).
- No bridge API change.

Historical fork patches (the old fork/ref is not rewritten, so prior IA2
commits remain reproducible):

| # | Patch | Motivation | Disposition |
|---|---|---|---|
| 1 | `vm: write_variable_raw(VarIndex, u64)` (d06a646c) | Lossless RETAIN restore and 64-bit I/O | Dropped: upstream [#1387](https://github.com/ironplc/ironplc/pull/1387) provides it |
| 2 | `codegen: keep user FUNCTION ids clear of user FB function ids` (f8f135b1) | Prevent FUNCTION/FB function-id collision | Dropped: upstream [#1100](https://github.com/ironplc/ironplc/pull/1100) fixes it |
| 3 | `codegen: pointed diagnostic for nested FB instances in FB bodies` (72d6ac42) | More specific wording for an unsupported construct | Dropped: upstream still rejects it with P9999; retain regression coverage, not a fork solely for wording |

Upgrade flow: select and inspect an upstream release tag, update the
submodule gitlink, adapt only the bridge and run the repository gates.
Do not edit vendor sources or force-push historical fork refs. Any future
patch must be a narrow upstream-worthy API/fix, registered here and
submitted upstream; no IA2 engineering semantics belong in the vendor.

One `parser_options()` constructor preserves IA2's existing allowances:
empty VAR blocks, top-level VAR_GLOBAL and untyped integer literals in
bit-string expressions. Every check and compile entry point uses it.
The bridge passes the actual parser inputs to `SourceLookup`, including
generated/transformed ST; hashes for generated sources identify that ST,
not the original graphical JSON. Anonymous isolated-run compilation hashes
the assembled source. Snapshots use upstream `VariableRenderer` for
STRING/WSTRING, enum and aggregate display, retaining raw VM bits unchanged.

## Decision: multi-PROGRAM / multi-task implemented on the IA2 side

The bridge runs **one
Container + one VM per PROGRAM instance, round-robin scheduled on a single
scan thread**. This is implemented (commit fc4addd):

- **Compile**: each `tasks.toml` program entry gets its own container,
  assembled at the AST level — the target `ProgramDeclaration` hoisted to
  the front (ironplc supports one PROGRAM per container) + every
  non-PROGRAM declaration from all POU files (cross-file FBs resolve) + a
  synthesized single-task CONFIGURATION. Foreign PROGRAM declarations are
  excluded, so each unit's debug map stays free of other programs'
  variables (this also dissolves the "debug_section only names the first
  instance" problem) and a second PROGRAM in one file becomes schedulable.
- **Schedule**: before VM load, every unit's container task is made
  `Freewheeling` with zero interval, including direct-compile callers.
  Each unit has its own `next_due` anchor from its task
  interval; the thread runs every unit whose deadline is due, then sleeps
  to the nearest. Priority then declaration order breaks same-tick ties.
- **I/O routing**: `Mapping.application` selects the target unit
  (case-insensitive instance match); a bare/unknown application falls back
  to the first owning unit, warning only when N > 1. Devices stay
  thread-owned and units share them sequentially — no concurrency.
- **Snapshots** merge across units; a name colliding between units renders
  as `instance.variable`, while single-unit projects keep bare names.
- **RETAIN** keys gain the instance prefix when N > 1. Load accepts both
  spellings for the unit's own instance, so adding *or removing* a PROGRAM
  carries the values across; a bare key never adopts another instance's
  value. Only `PROGRAM` and `VAR_GLOBAL` retain vars are persisted — an
  FB-internal one has no debug-map slot to address.
- **Constraint**: cross-PROGRAM `VAR_GLOBAL` sharing is not supported
  (separate containers isolate the address spaces); `/api/run` and
  `/api/project/validate` detect it and return a clear error.
- Hardware authority is unchanged: the server runs one project at a time.

If upstream later lands multi-PROGRAM container semantics, the
bridge can collapse "round-robin many VMs" back to "one container, many
tasks" with no change to the layers above.

## Decision: interrupt an unfinished scan before publishing outputs

IA2 uses the public `DebugHook` with `run_round_debug` to interrupt the
single program instance in each unit. A hook pause terminates that run; it
is never resumed as an operator debug pause. The same dispatcher executes
IEC instructions, so the bridge does not duplicate language semantics.
Foreign containers with other than one instance are rejected explicitly.
The bridge preserves task enable flags and enforces an explicit container
watchdog when it is shorter than the hard ceiling.

Each unit-scan has a ceiling of 10,000,000 opcodes and one second. Wall
time is sampled before the first opcode and every 256 opcodes, plus at scan
completion; an individual opcode is not preempted. These are termination
ceilings, not a real-time delivery guarantee. The opcode ceiling is a
property of the program, identical on every host, and is the one a runaway
meets first (tens of milliseconds on a fast CPU in a release build); the
wall-clock ceiling is the host-dependent backstop. Both are constants, so a
legitimately heavy scan has to be split. Budget exhaustion records
`VM execution budget exceeded in <instance>: <ceiling and its value>`,
terminates all units, and runs failsafe/shutdown. The interrupted scan's outputs and snapshots are not
published; final RETAIN flush is skipped so the last saved checkpoint
remains intact. The existing five-overrun watchdog for scans that complete
still latches outputs off while letting the logic compute.

Operator Stop is honoured at the next scan boundary, as it was before scans
were bounded: a healthy scan in flight finishes and publishes, and the final
RETAIN checkpoint is written. Aborting the scan on Stop would discard that
checkpoint with a probability proportional to the share of time spent inside
scans, breaking the documented preservation of RETAIN state across deploys.
Only a scan still running 250 ms (`STOP_GRACE`) after Stop was first sampled
is treated as hung: it takes the same exit as an exhausted budget (nothing
published, no final RETAIN flush) without recording a fault.

Initialization continues through upstream `start`; this hook bounds scan
bodies and their calls, not compilation, arbitrary container initialization,
allocation or field-protocol calls. Normal ST initializers must be constant
expressions. Keep untrusted bytecode validation an upstream concern.

Scan exit atomically closes the reconnect handoff and includes queued
adapters in failsafe. An in-flight connection completes and is shut down if
delivery is closed. The worker's I/O runtime remains alive until handed-off
adapters drain. The scan thread then waits at most 2 s
(`RECONNECT_JOIN_GRACE`) for the worker to report, so `shutdown()` is not held
for an adapter's whole connect time (a connect is not cancelled: an adapter can
own a bus worker before it returns). A worker still connecting after the grace
is left to finish alone and failsafes/shuts down any late adapter on its own
runtime. The exit summary reports the worker honestly: failed late-adapter
cleanup and a worker panic count as device failures, and a worker that did not
report in time makes the summary say its outcome is unconfirmed instead of
"cleanly". Cancelling `shutdown()` keeps the scan join handle available and
creates no detached blocking join.

That bounded `shutdown()` is not the server's handover barrier.
`wait_for_teardown()` also waits for the reconnect worker's completion
channel to close, after its adapters and runtime drop. The server keeps the
old run in its drain list until this completes. A start times out after 10 s
with 409; cancellation or timeout never releases ownership to a new run.
Fault retirement registers the drain while still holding the program-slot
lock, so a concurrent start cannot miss it.

## Follow-ups (upstream candidates)

1. Multi-PROGRAM containers and per-instance debug names:
   [ironplc #1613](https://github.com/ironplc/ironplc/issues/1613).
2. Preserve RETAIN qualifiers in compiler metadata.
3. Nested FB instances inside FUNCTION_BLOCK bodies:
   [ironplc #1553](https://github.com/ironplc/ironplc/issues/1553).
   Until supported, hoist those instances into the PROGRAM.

IA2-side follow-up from the v0.246.0 upgrade, since done (#72): the LD/FBD
transpilers compare generated instance and temporary names
case-insensitively and against the POU's own variables, as IEC names
require. A clash is a pointed error on the diagram element rather than
P4014 on generated ST.

Offline compile, VM, pause/step/resume and simulation tests are upgrade
evidence, not real fieldbus or timing acceptance. Rebuild and test hardware
artifacts separately before deployment.

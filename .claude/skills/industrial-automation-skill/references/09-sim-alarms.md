# Simulation, alarms, and history

These three close the loop that matters most for an agent: after you
WRITE control logic, you can PROVE it behaves (sim), declare what
counts as abnormal (alarms), and answer "what happened at 03:00"
(history) — all before and after hardware, all through the same API.

## `cs sim run` — prove behaviour before hardware

For a terminal fault, use
`expect_fault = { contains = "VM execution budget exceeded", within_ms = 5000 }`.
`contains` must be nonempty; `within_ms` defaults to 5000. On the live clock this step polls
`/api/runtime/status` and requires both `running=false` and a matching
`last_error`. It does not accept a stale snapshot, a healthy run or an
unrelated fault. With `--no-run`, the caller is responsible for starting the
intended run first, as a previous matching fault may still be present.

The device-free `examples/execution_budget/scenarios/bounded.toml` first
proves finite scans and an arming alarm, then triggers an ST infinite loop
and requires the terminal budget fault. Each invocation, including callees,
has 10,000,000 work units or one second (an explicit VM watchdog can
shorten this). The diagnostic retains `instruction limit (10000000 opcodes per
scan)`. A block move costs one unit per word and text operations charge
by length. Time checks occur every 256 units, around a bulk operation
crossing that boundary and at completion. A single instruction cannot
be preempted.
Stop takes effect at the scan boundary; only a scan still running 250 ms
after Stop is discarded as hung. Unlike the five-overrun latch, this fault
ends execution and triggers the device failsafe/shutdown pass. Partial
output/RETAIN state is not committed.

For a timer-driven instance, `watchdog_latch/scenarios/acknowledgement.toml`
uses exactly five delayed scans. A fifth start past its deadline suppresses
that scan's ordinary channel writes. A deadline reached during output
suppresses the remaining calls. Check `timer.watchdog.misses` and
`failsafe_status` separately. A latch alone cannot establish delivery.

Use the normal clock to run the program on the server with simulated devices (the
demo Modbus slave, `_sim` EtherCAT/CANopen NICs, the fake OPC UA
server); a scenario file plays the plant. This is the step between
"`cs project check` compiles" and "deploy": generate → check → **sim**
→ deploy.

```bash
cs sim run scenarios/fill.toml                 # runs tasks.toml, plays the scenario, stops
cs sim run s.toml --program main               # one PROGRAM instead of the schedule
cs sim run s.toml --trace target/task-tmp/trace.jsonl     # record every polled snapshot
cs sim run s.toml --no-run                     # attach to a run you already started
```

For fast device-free checks, open `examples/native_writes` and run
`cs sim run scenarios/pulse.toml --virtual --json` from that project.
This creates fresh VMs in the server without disturbing any live run.
The first scans occur at zero after leading writes. Assertions check the
last completed state and every scheduled release through the deadline.
After a write, its instance must complete a scan before a reading counts.
The pulse resets before the release at 800 ms. The 10 ms and 200 ms
tasks together make 86 invocations across 81 timestamps.

For mapped I/O, the logical clock accepts only EtherCAT with explicit
`nic = "_sim"`, valid PDO widths and alignment, and `scan_sync = false`.
Gear axes need at least 100 µs per tick. From an open `eg_gear_incycle`
example run `cs sim run scenarios/rearm.toml --virtual --json`.
Expect 117 scans and 116 gear updates in 232 ms. Each bus advances
from the previous outputs before the next PLC release. The first scan
runs at zero, the first gear tick one period later. The limit is
1,000,000 axis updates in total. The drive model assumes ideal feedback.

To run without a server add `--project-dir DIR` to `--virtual`. Pass the
scenario path from the working directory. Both virtual modes support
`--watch left.Running,right.Tick`. With `--json` read `trace.columns` and
`trace.rows`. Adding `--trace FILE` writes a JSONL column header followed
by timestamped rows instead. A null means that task was not due. The
recorder reports a failed run if it exceeds 65,536 cells or 4 MiB of
string values. Choose up to 32 distinct public scalars or enums.
Use a separate regular file for the trace. Both clocks reject pipes
and aliases of the input scenario. A live trace replaces earlier samples only after a
confirmed start or successful attachment.

A passing scenario may have exercised a different input from the one
requested. Check `clamps` on either clock. Its `step` starts at one.
Compare `requested` and `applied` as engineering strings and preserve
IEC literals such as `ULINT#18446744073709551614`. The array is
omitted when no input was limited.

Try `examples/native_faults/scenarios/diagrams.toml` for a stack across
four languages. Its frames go from the ST division to the SFC action,
the FBD block and the calling rung's FB instance.

`examples/native_faults/scenarios/action.toml` expects an arithmetic trap.
Read `fault_trace.frames` from the failed operation to the caller. For
a diagram use its element location. For ST check the quoted `version`
against the POU ETag before following the one-based UTF-16 coordinates.
When present, `fault_trace.operation` shows the failing instruction's
operands, including on a first-scan trap. A prior sample can differ.
The trace never publishes the interrupted variable image.

Use `--virtual` with waits, governed writes, variable comparisons,
process alarms and a final VM fault expectation. It cannot attach,
leave a run open, drive hardware, restore RETAIN, apply
operation contracts, inject delays or verify watchdogs.
The server admits one such request at a time (429 when busy), up to
1 MiB of JSON, 4,096 steps, 1,000,000 invocations, 365 logical days and
five seconds of host execution. Check `ok` even after HTTP 200.
Use the default clock to verify runtime timing and shutdown behaviour.

A `set` step can include `pulse_ms` (unsigned 32-bit milliseconds), for
example `set = { var = "start", value = true, pulse_ms = 500 }`. The timer
starts on application in the VM. A paused timer-driven runtime continues
to process writes and pulse resets without advancing program counters or
consuming a step. Pausing does not extend a pulse. Pulses shorter than the
observation interval may be missed.
For a retained slot, periodic and final samples taken during a pending
pulse store its reset value (zero). A later accepted plain write cancels
the reset and is sampled normally. A force takes over when applied on
a scan. Registering or canceling a force while paused leaves the pending
reset intact. An earlier durable checkpoint remains unchanged.

Scenario TOML — steps execute top to bottom, one key per step:

```toml
description = "inlet fills the tank; high alarm raises; no overflow"

[[steps]]
wait_ms = 300                                   # settle time

[[steps]]                                       # play the plant: write an input
set = { var = "inlet_cmd", value = true }       # bool/number/string; encoded by IEC type

[[steps]]                                       # assertion with a deadline
expect = { var = "level", op = "gt", value = 20.0, within_ms = 6000 }

[[steps]]                                       # safety property over a window
expect_never = { var = "overflow", op = "is_true", during_ms = 1500 }

[[steps]]                                       # alarms are first-class assertables
expect_alarm = { id = "level_high", active = true, within_ms = 5000 }

[[steps]]                                       # fault injection: stall N scans so the
inject = { scan_stall_ms = 25 }                 # watchdog trips via its REAL overrun path

[[steps]]                                       # assert on the watchdog latch itself
expect_watchdog = { tripped = true, within_ms = 3000 }
```

`gt ge lt le eq ne` require `value`. `is_true is_false` take none.
Use TOML integers for exact comparison, or a quoted unsigned decimal for
ULINT above 9223372036854775807. Comparisons preserve the raw 64-bit
integer. Float literals use IEEE binary64. Stale inputs and non-finite
or non-numeric values cannot prove a predicate.
To exercise an invalid reading, assert on the program's validity flag,
alarm and recovery value. See `examples/native_math/scenarios/calibrate.toml`.

A `set` step accepts exact integer text as well. Quote an unsigned value
above the TOML signed range or use a typed literal matching the tag, e.g.
`set = { var = "right.Outside", value = "ULINT#18446744073709551615" }`.
Use ST syntax for typed values in either simulation mode, e.g.
`LREAL#-1.25e-1` or `LT#1d_2h_3m_4s_5ms_6us_7ns`.
Use `expect` with the quoted decimal digits only. See
`examples/native_writes/scenarios/wide.toml` for complete scenarios.

Each scenario follows one `run_id`. A write invalidates cached samples
up to the receipt's `sample_after`. `expect_never` waits up to five seconds
for its first usable sample. It starts on the latest eligible frame and
reads every subsequent sequence in order through the first frame at or
beyond `during_ms` on the run clock. A delayed client can catch up while
the frames are still available in the IDE's bounded window. Inspect
`--trace run.jsonl` for the actual sequence numbers and values.
A sequence gap fails the step, including a frame dropped before broadcast
by a full publishing queue. The wall clock allows up to five extra
seconds for publication. These checks only cover sampled values. A
transient between samples can escape detection. A replacement causes HTTP 409 and is left untouched.
Use a matching server with guarded observations, Stop and `teardown`.
An unexpected output inhibit fails even a scenario whose variable checks
all passed. For a deliberate latch, assert `expect_watchdog = { tripped = true }`.
When `expect_fault` observes a terminal fault that itself inhibited outputs,
that fault covers the same latch. It cannot excuse an earlier, different
inhibition. After Stop inspect `teardown.watchdog_tripped` and
`teardown.latch_reason` once `teardown.pending` is false. The top-level
watchdog fields refer to the live slot.
For a deadline trip the CLI includes the number of dispatches that
started after their deadline. Inspect `teardown.timer.watchdog.misses`
for the five consecutive scan counts, start delays and durations in ns.
A dispatch delay can include earlier units and injected stalls.
Linux hosts inherit scheduling by default. For a timer-driven run
with an explicit `IA2_SCAN_TIMER_RT_PRIORITY` (1–20), check
`timer.linux_rt_priority` and `scan_overruns`. A refused request faults
before dispatch. Virtual time never requests a thread priority.
Start the macOS host with `IA2_MACOS_SCAN_PRECEDENCE=0` to compare inherited
scheduling with the default ordinary thread importance of 16.
By default the CLI checks the final device cleanup result for the same
run, including after an expected VM fault. A missing, failed or still
pending result after the ten-second poll budget cannot pass. Review
`teardown.failsafe_status` and `last_error` before starting another run.
`--keep-running` and `--no-run` leave cleanup to the operator.
Defaults: `within_ms`/`during_ms` 5000, `expect_alarm.active` true,
`inject.scans` threshold+1 (enough to trip), `expect_watchdog.tripped`
true. `expect_watchdog` takes `within_ms` (state REACHED by deadline) or
`during_ms` (state HOLDS for the whole window) — same split as expect vs
expect_never. A negative control before inject must use `during_ms`:
`{ tripped = false, during_ms = 800 }` — with within-semantics it would
pass on the first poll and guard nothing. `inject` is the only
vocabulary that can drive a TIMING fault deterministically — a CPU-burn
program depends on host speed and proves nothing on a fast machine
(reference scenario: `examples/watchdog_latch/scenarios/latch.toml`).
After a trip the VM keeps computing and scan_count keeps climbing —
that is exactly why a health gate must read `watchdog_tripped`, not
liveness.
Exit 0 = all held · 1 = a step failed, and the report names the step,
the deadline, and the LAST OBSERVED value ("expected level > 20 within
6000ms — last observed 3.5", or hints the available snapshot variable names
when the requested variable is absent) — fix the logic, re-run. Execution stops
at the first failed step (later steps depend on earlier state).

The [axis capture fixture](../../../../examples/axis_capture_sim/) uses the
`_sim` EtherCAT clock. Its `pre_enable_abort.toml` verifies the PLC evidence
for a consumed request with no motion start. Run the same fixture with the
local edge binary to exercise capture and V1 export.

The reference example lives at `examples/sim_smoke/` (tank integrator +
alarm + scenario); it also runs as a cargo e2e test.

`examples/write_governance/scenarios/clamp.toml` proves governed writes
above, below and inside the allowed range against a device-free program.
Scenario `set` uses the governed write path; assert the applied value,
which may differ from the requested value after clamping.

Pattern for closed-loop plants: the scenario IS the plant for simple
cases (set inputs, watch outputs). For richer dynamics, add a second
PROGRAM that computes sensor values from actuator state and schedule it
in tasks.toml alongside the program under test.

Scenario expectations can use `instance.variable` to check a specific
owner even for a unique variable. `cs sim run` uses the full frame's
`instances` layout. A misspelled instance fails the assertion. See
`examples/native_instances` for a schedule with distinct Unicode names.
`examples/native_tasks/scenarios/late.toml` delays one release of a shared
task. The local native suite also compares the two program counters in
each observed snapshot and checkpoint after the delay.

## Alarm names follow the scheduled snapshot

Both hosts subscribe before scan one. Process alarms consume published
snapshots, normally at about 10 Hz. Latch short-lived conditions in the
program if they must survive until the next sample.

Project validation and scheduled startup check the compiled symbols.
Use the exact case-sensitive snapshot name. Use `instance.variable` only
when that variable is shared by several scheduled instances. A private FB
field, an unscheduled PROGRAM or a misspelled name cannot supply an alarm.
Check `alarms-validate` after renaming tags or changing the schedule.
An isolated `--program` run may omit tags from other instances. Test the
whole schedule to establish alarm coverage.

## Alarms — declared in the project, evaluated by the runtime

Keep counts integral in `limit` and `deadband`. For exact integers
outside ±9,007,199,254,740,991 use quoted decimal text in JSON or TOML.
Those values are strings in `value_at_raise` and the alarm journal too.
Alarm comparisons use the slot even when its chart point is null. On
return, `gt` clears at `limit - deadband` and `ge` clears only below it.
Acknowledging a never-raised or already acknowledged alarm leaves the
journal unchanged. A new raise always requires a fresh acknowledgement.
See [the boundary scenario](../../../../examples/native_alarms/scenarios/boundaries.toml).

Device loss also has a zero-config alarm: `__device/<device-name>` raises at
high severity after 1 s continuously unhealthy, including a device that never
connected. For Modbus, the alarm distinguishes a failed startup from
a later disconnect. Check the device's first error in `modbus.last_error`
while the successful poll count is zero. The alarm uses the usual journal
and acknowledgement commands. Recovery alone does not dismiss an unacknowledged occurrence. Do not define
ids beginning `__device/` or `__supervision/` in `alarms.toml` (reserved). These alerts do not change
the scan program or failsafe policy.

The edge runtime also raises `__supervision/snapshot_tap` (Critical, at once) when ITS OWN alarm
evaluation is lost: the task behind the alarm list, history and live feed stopped, stuck or failing. A
quiet alarm list is then not an all-clear, and this alarm says so in the list itself. It counts in
`alarms_standing`, is journalled, and stays standing after it returns until acknowledged.

Inspect `snapshot.vars[].input` for mapped field inputs: `{device, channel,
stale}`. A stale value is last-known, not live; a link recovering while paused
does not clear it until input is read again. `snapshot.device_health` includes
all configured devices. Internal/output values do not inherit this metadata.
For Modbus, `device_health[].modbus.unconfirmed_outputs` can be positive
while input samples are current. The built-in device alarm keeps the
cause seen at raise time through return and acknowledgement. A successful poll alone cannot resolve
a failed write. The private `examples/modbus_loopback` scenarios check
normal tracking and both ends of the accepted range using actual
readbacks. At the end of `limits.toml`, five delayed scans trip the
watchdog with both registers nonzero. The scenario checks that C0 turns
off and HR0 and HR1 both read back zero while the watchdog stays latched.
Use the real-time simulation clock and a fresh private demo slave.
Process alarms neither raise nor clear on stale inputs; debounce restarts on
valid input. History buckets containing stale samples carry `stale: true`,
including persisted edge history: graph them as gaps, not healthy flat lines.

**`[supervision]` (edge only) is a hazard decision, not a tuning knob.** The
edge runtime's alarm evaluation can stop (its snapshot task ends, sticks or
keeps failing); a quiet alarm list then means nothing is looking. `alarms.toml`
may declare what the runtime does about it:

```toml
[supervision]
on_loss = "report"        # default: report it, keep running
# on_loss = "safe_state"  # latch the outputs off after grace_secs of lost alarm evaluation
grace_secs = 30
```

Leave it at `report` unless you know the plant: an unplanned stop can be the
more dangerous direction. `safe_state` latches like a scan-watchdog trip and only
a person restarting the program re-arms it. A body for `cs set alarms` that
omits `supervision` KEEPS the declared one; say `report` explicitly to drop it.
A misspelt key or bad value fails the deploy, and an `alarms.toml` the runtime cannot read also stops `ia2-runtime` from starting (it no longer runs without alarms). See `docs/edge-deploy.md`.

Definitions are project config (`alarms.toml`), authored like any other
doc — and YOU should author them alongside the control logic; a program
that can misbehave silently is only half-delivered:

```bash
cs get alarms --etag-file alarms.etag       # current definitions + their version
cs set alarms --from - --if-match @alarms.etag  # replace (applies on the NEXT run)
```

```json
{ "alarms": [ {
    "id": "level_high",              // unique — the ack/journal key
    "variable": "tank_level",        // snapshot variable
    "condition": "gt",               // gt|ge|lt|le|eq|ne|is_true|is_false
    "limit": 90.0,                   // numeric conditions only
    "deadband": 2.0,                 // hysteresis on CLEARING (stops chatter)
    "delay_ms": 500,                 // must hold this long before raising
    "severity": "high",              // info|warn|high|critical
    "message": "Tank level high — check outlet valve"   // actionable, not a restatement
} ] }
```

The server rejects duplicate ids and numeric conditions without a
`limit` (422 — the reason prints on stderr).

State machine (ISA-18.2 shaped): raise → `active,unacked`; `cs runtime
ack` → `active,acked`; condition clears (through the deadband) →
`returned`. **Cleared-but-unacked stays standing** — an alarm that
fired at 03:00 and self-cleared remains visible until a human (or you,
deliberately) acks it.

```bash
cs get runtime/alarms               # live states, standing-first
cs runtime ack level_high           # acknowledge
cs get runtime/alarms-journal       # raised/acked/returned, most recent first
```

A pending delay continues on scan time while the input stays unchanged.
Within a sample, the engine appends process events in definition order,
then device events in first-seen order. The journal lists newest first,
so equal timestamps can appear in reverse registration order.

On the edge the same surface is `/alarms`, `/alarms/{id}/ack`,
`/alarms-journal`, and `/status` carries `alarms_standing`. The HMI has
an `alarmlist` node with per-row ACK and pagination. Both Monitor and
the alarm list distinguish active and returned alarms from their
acknowledgement status. After a failed poll, treat the visible rows as
historical and wait for fresh states before acknowledging. See 08-hmi.md.

## Query a recorded time window

The historian samples finite `numeric` readings at 1 Hz
with up to 7,200 frames per run and 2,097,152 cells across both runs.
Each tag counts once per retained frame, including gaps. Unchanged
values still receive a timestamp when their storage is shared. A missing or
non-finite reading has no numeric point. Large schedules shorten the
window. Use `oldest_us` to check coverage.
The edge also appends JSONL segments under its state directory. Watch
`history_persist_dropped` for disk or queue failures, `snapshot_dropped` for
missed publications and `snapshot_tap` for a stalled or stopped consumer.
An explicit `vars` filter accepts up to 256 distinct names. Duplicates are
ignored and a longer list returns HTTP 400. A response can contain
4,096 series and 131,072 buckets overall. On HTTP 422, select fewer tags,
narrow the time range or increase `step_ms`. Let a preceding read finish
on HTTP 429. Both hosts admit four simultaneous history responses.

```bash
cs get runtime/history --query vars=level,flow --query step_ms=1000
cs get runtime/history --query vars=level --query from_us=0 --query to_us=0
cs get runtime/history/previous --query vars=level
cs get edges/field_pi/history --query vars=level
cs get edges/field_pi/history/previous --query vars=level
```

The response gives per-variable buckets `{t_us, min, max, v}` with
the last value in `v` and the start of coverage in `oldest_us`. The
snapshot clock is run-relative. The alarm journal uses wall time.
Match the returned `run_id` to the active recording or its
`previous_run_id`. The previous recording can hold up to half the
point budget. Runs without samples leave it intact. A missing recording
returns 404. The edge reloads only rows tagged with the same manifest
name and RETAIN identity. Older untagged files can be inspected on disk.

Post-event drill: `cs get runtime/alarms-journal` for WHEN and WHAT →
`cs get runtime/history --query vars=<alarm variable>` around it for
WHY → read the POU → fix → `cs sim run` to prove the fix.

---

## Write governance — who may write what, within which bounds

Declared in `project.toml` (no new config file), enforced in the scan thread so **every** write path is covered — IDE server, edge runtime HTTP, IDE→edge proxy, and MQTT northbound writes alike:

```toml
[governance]
write_mode = "allowlist"    # default "open" = legacy: everything writable

[[governance.rules]]
variable = "level_sp"       # monitor name: bare or instance.variable
min = 0.0
max = 100.0
```

- `open` (default, and what old projects parse to) applies no checks.
- `allowlist` rejects writes to any variable no rule names. HTTP writes (the IDE's `/api/runtime/variables/{name}`, the edge's `/write`, the HMI panel) get a **403** with the reason in the body; a denied MQTT northbound write is dropped and logged, with the denial recorded in the edge audit ring (`GET /audit`) — MQTT is a data path with no reply channel, so there is no 403 to receive. A rule without `min`/`max` allows any value; with them, out-of-range values are **clamped to the bound** and the response echoes the clamped value — nothing silent: clamps are logged everywhere, and on a deployed edge they land in the audit ring (the IDE server keeps no ring; its record is the takeover overlay plus the server log).
- Use integers for exact `min` and `max`. Above TOML's signed range, use quoted decimal digits, for example `max = "18446744073709551614"`. A decimal point or exponent selects binary64. Unsigned and bit-string values keep their full unsigned ranges. TIME uses milliseconds and LTIME nanoseconds.
- The runtime rounds limits inward for the target type, including REAL and LREAL. If no representable value is in range (e.g. `min = 10.2` and `max = 10.8` on INT), or a packed REAL with a limit is non-finite, the write is denied.
- The table is **validated at project load** (server and deployed edge alike): unknown keys (`writemode`, `mim`), empty or duplicate `variable`s, non-finite bounds, and `min > max` fail the load with an error naming the offending rule. The one typo TOML can't catch is the *section name itself* — `[governence]` parses as an unrelated table and governance silently stays at its default `open`, so eyeball the section header after editing.
- **`force` bypasses governance by explicit decision** (ADR-0002): it stays the pure debug override and is never exported on any northbound surface. Mechanically, force only sticks on variables the program *reads* — which includes setpoints (see 02's force-precedence note) — but in a governed project, drive governed setpoints through writes so the clamps apply. Forcing a governed variable is a deliberate ungoverned override: it is attributed on the takeover overlay like any other mutating call, recorded in the edge audit ring, and belongs to commissioning/debug, not to normal operation.
- Sim scenarios can assert governance directly: a `set` step to an unlisted variable fails the step with the 403 reason, and a `set` past a rule's bound followed by an `expect` reads back the clamped bound (`set` reports any clamp from the receipt) — both deterministic offline proofs.
- Variable `unit`/`min`/`max`/`description` **metadata** (iomap.toml `[[mappings]]`, see `06-devices-iomap-tasks.md`) is documentation for generated surfaces; the `[governance]` rules here are the enforcement. Keep them consistent when both exist.

## Cycle handoff regression

`examples/cycle_handoff/scenarios/continuity.toml` verifies normal progress on an
independent `_sim` bus thread. `late_frame.toml` injects one late scan and requires
the watchdog to stay latched. Run in an isolated local server and one agent
session. Use `--keep-running` for the first scenario and `--no-run` for the second
when inspecting status between them, then stop explicitly. These 50 ms scenarios
do not establish 2 ms hardware scheduling performance. The deterministic 2 ms
state-machine and actual PDO staging checks live in Rust tests.


Runtime output-latch status carries `failsafe_status` separately from
`watchdog_tripped`: pending attempts, adapter acknowledgements, and unconfirmed
device/error rows. Panels show these results alongside the latch cause; a
healthy transport or latch flag is not proof of physical safety. Simulated
acknowledgement verifies the software contract only. An omitted/null report
means acknowledgement is unavailable, not that every device was confirmed.


## RETAIN recovery scenarios

`examples/native_retain` exercises two independent nested FB instances.
Run its scenarios in filename order on one temporary project. For full
process checks use `python3 scripts/ia2_local.py release` from a built tree.

Use fresh project-local copies of `examples/retain_recovery` and
`examples/retain_required`: run `cs project check` and `cs sim run` with the
selected `--project` and loopback `--server`, inside `cs agent run`. The first
asserts allowed initializer startup; the second expects a terminal RETAIN fault
when required state is absent. Do not reuse a previously initialized required
fixture. Create `target/task-tmp` before using it for traces.

The built-in `__supervision/retain` alarm reports the same `attention` shown in
runtime RETAIN status: denied recovery, an abnormal policy-approved cold start,
a storage error or an exceeded data-loss budget. An acknowledged alarm does not
waive admission or clear an output latch. Process/fsync failure and abrupt exit
need `scripts/retain-process-regression.py` and Rust storage tests; simulation
alone does not establish physical power-loss durability.

## Operation handshake fixture

[`operation_smoke`](../../../../examples/operation_smoke/README.md)
runs a device-free PLC with grouped Commit, Start and Stop. The
`idle_interlocks.toml` scenario checks idle feedback and simple writes.
Use the CLI API regression to exercise controller expiry, stale checks
and PLC readback, and the operator-panel WebKit regression to exercise
the same running-project receipts from the panel and CLI.

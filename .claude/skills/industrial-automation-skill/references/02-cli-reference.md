# `cs` CLI reference

The surface is bash-sized on purpose: **five meta-primitives** cover
every resource (present and future), and a short list of **domain
verbs** carries the semantics a generic verb shouldn't blur. If you
remember one thing: *resources are slash-paths, and `ls/get/set/rm`
work on all of them the same way.*

Global flags (valid on every command):

- `--server URL` — default `IA2_SERVER` env var, else `http://127.0.0.1:3001`.
- `--project NAME` — target one open project on a multi-project server
  (falls back to `IA2_PROJECT` env var; adds `X-IA2-Project` to every request, no exceptions).
- `--json` — machine output. Commands whose output is inherently JSON
  (`get`, `api`, `runtime snapshot`, …) emit JSON regardless.

Project selection over HTTP: the IDE and CLI send UTF-8 percent-encoded
`X-IA2-Project` with `X-IA2-Project-Encoding: percent`, including for
Chinese names. Raw HTTP clients can use the same pair. Without the
encoding header, values remain literal (`a%20b` is that exact project
name); malformed explicit encoding returns 400, never the active-project
fallback. The CLI encodes `--project` names automatically, preserving
Unicode and literal percent signs.

Browser access: `cs` and the IDE server's SSH/curl proxy send neither HTTP
`Origin` nor Fetch Metadata and remain supported. The servers validate Origin
when present; otherwise cross-site/same-site browser API requests are refused
using `Sec-Fetch-Site`, even on GET. Only named HTML entry pages accept
top-level navigation from another site. Loopback Host checks include mapped
IPv6 listeners, and equivalent IPv6 Origin spellings compare equally.
`--allow-origin` / `IA2_ALLOWED_ORIGINS` names a separate front-end; invalid
runtime values fail before project compilation or device/scan startup. Older
browsers sending neither header remain a blind-GET limitation, not authenticated
clients. Full contract: `docs/api.md`, **Auth**.

The IDE and HMI serve their entry pages with `Cache-Control: no-cache`.
When reusing an older installation's URL, reload once with the cache
bypassed or open a new private window before checking the new UI.

Exit codes (uniform, enforced): `0` success · `1` problems in YOUR
content (check diagnostics, failed probe, remote deploy failure, sim
expectation failed) · `2` bad request — usage errors AND HTTP 4xx, with
the server's reason printed verbatim on stderr · `≥3` infrastructure
(server down, 5xx). A 422 like ``missing field `application` `` reaches
you word-for-word — read stderr before retrying anything.

Heartbeat rule: MUTATING commands announce to the IDE overlay
(`set`, `rm`, `api` non-GET, `run`, `stop`, `deploy`, `runtime`
pause/step/force/write/ack, `hmi op/generate`, `library import`,
`project create/open/close`, `sim run`). Reads (`ls`, `get`, `check`,
`probe`, `runtime status/snapshot`, …) stay silent — querying isn't
operating.

An IDE 503 can also mean no worker could start a queued change. A
transport failure alone cannot tell you whether work started. Read
back the resource before retrying a mutation.

## The quartet — any resource, four verbs

```
cs ls                          # resource-kind overview (start here)
cs ls pous|devices|edges|hmi|library|projects|device-catalog
cs get <path> --etag-file version    # read document + this read's version
cs set <path> --from f|- --if-match @version [--etag-file version]  # replace only that version (and save new ETag)
cs set <new-path> [--from f|-]       # create a named resource
cs rm  <path>                  # delete (trailing / = folder)
```

Path grammar: first segment = resource kind; the rest is the resource's
own slash-path (the same one it has on disk and in the API). Nested
names are fine (`pous/lib/pid/fb_pid`).

**Preserve other writers:** `get --etag-file FILE` leaves stdout unchanged
(raw POU source or JSON) and writes the quoted ETag separately. Keep a
different version file for each edited document/task. Edit the content you
read, then pass `set --if-match @FILE` (or the literal quoted ETag). There is
no implicit cache. Existing targets require this version or explicit
`--force`, which deliberately discards any intervening changes. A new named
POU/device/edge/HMI needs neither flag; its creation response protects its
initial write. Config resources (`iomap`, `tasks`, `alarms`, `northbound`)
always have a readable default, so capture their version first.

On Windows, a **409 / exit 2** reporting a locked or read-only file means
the save failed. Resolve the file access problem, keep the draft and retry
with the same ETag.

On **412 / exit 2**, re-read and reapply your edit; do not just fetch a newer
ETag and retry the old body. `cs api` sends this guard only with an explicit `--if-match`.
Use `--force` only for a deliberate full replacement, not to silence a
conflict. Files read directly from disk carry no API version. Put and creation
receipts identify the bytes saved by that request. An independent process can
hold the project lock and cause HTTP 503. Re-read before retrying. If a
failed rollback reports a preserved temporary file, inspect both versions
and keep the file until you have reconciled the edits. Documents must
be regular files no larger than 16 MiB on disk. The compiler has a
separate limit of 4 MiB per ST source. A 429 on a document GET means
reader capacity was busy. Finish outstanding downloads before retrying.

| Path | get | set | notes |
|---|---|---|---|
| `pous/<slug>[.st\|.ld.json\|.fbd.json\|.sfc.json]` | prints RAW SOURCE (redirect to a file) | body = raw source via `--from f\|-`; creating a NEW POU needs the extension (that's where the language comes from) + optional `--type function_block` | `cs get pous/motor --json` for the parsed `{path, source, declarations}` |
| `pous/<slug>/variables` | declared variables of one POU | — | |
| `devices/<name>` | full JSON config | `--from cfg.json`; create needs `--protocol modbus\|ethercat\|opcua\|canopen` (or `protocol` in the body) | get → edit → set is THE device workflow |
| `edges/<name>` | edge config | `--from cfg.json`; create needs `--host user@box` | |
| `edges/<n>/probe·status·timing·logs·scan·system·audit` | sub-reads over ssh | — | `--query tail=500` on logs; `audit` = the edge's write-audit ring (who claimed to write what — see 03) |
| `devices/<n>/describe` | deterministic agent reference file: config (passwords redacted), bindings + metadata, related alarms, governance rules | — | read-only; invalid on-disk config returns an error, never cached rules or empty data |
| `hmi/<slug>` | full screen document | `--from doc.json`; create takes `--title` | incremental edits: `cs hmi op` (below) |
| `iomap` · `tasks` · `northbound` · `alarms` | the single config doc | `--from f\|-` (whole-doc replace) | shapes in 06 / 09 |
| `library` | — (`cs ls library`) | — | `cs rm library/<name>` removes an import |
| `project` · `project/variables` · `project/pous` | tree / cross-POU indexes | — | |
| `runtime/status·timing·snapshot·forces·history·alarms·alarms-journal` | live runtime reads | — | `--query vars=a,b`, `--query step_ms=500` on history |
| `runtime/history/previous` · `edges/<n>/history` · `edges/<n>/history/previous` | local previous or remote current and previous recordings | — | match the returned `run_id` before comparing samples |
| `hmi-symbols` | the HMI palette contract | — | |
| `pous/<dir>/` etc. (trailing slash) | — | creates a folder | `cs rm pous/<dir>/` deletes one |

The project tree and variable indexes use the files captured during their
read. The IDE also coordinates the file reads for status, library listings,
ST checks and project validation with saves in the same open project.
Parsing and diagnostics can finish after a later edit. When you need the
results of a particular save, start the read after the save returns.

## `cs api` — the escape hatch

Use `cs api` for any endpoint in `docs/api.md`. Unknown IDE `/api`
paths return 404 even when the Web UI is served from the same port.

```
cs api GET  /api/edges/pi/probe
cs get edges/pi --etag-file pi.etag
cs api POST /api/edges/pi/attach --if-match @pi.etag
cs api POST /api/devices/rio/esi-assemble --from -    # {"detected":[16,17]} on stdin (decimal idents)
cs api POST /api/devices/dcs/opcua-browse --from -    # {"node_id":"ns=2;s=Line1"} (null = ObjectsFolder)
cs api POST /api/devices/plc1/modbus-probe --from -   # {} to probe configured channels (or {"kind":"holding_register","address":0,"count":2})
cs api POST /api/project/migrate-tasks
cs api GET  /api/edges/pi/logs --query tail=500
cs api POST /api/axis-replay --from replay.json      # offline axis captures and parameter comparisons
```

Full API parity is guaranteed by construction — if the GUI can do it,
`cs api` can. Prefer porcelain when it exists (better output + exit
semantics).

Axis replay needs no open project. Submit normalized PDO samples with
measured DC timestamps and archived PLC evidence; see the [request
contract](../../../../docs/api.md#offline-axis-replay). A successful HTTP
request can include excluded runs and comparisons. Check each run's
`status` and each comparison's `exclusion_reason`.

For a synchronized edge, use
`cs --server http://127.0.0.1:13001 api GET /axis-capture/<device>` over
the monitor connection. Start and stop recordings by the runtime ID,
bus generation and capture ID. Save the frozen archive before another start.
After protective shutdown, check the run's capture ID and scope in
`<state-dir>/axis-capture/last-shutdown.json`. Confirm PLC execution and
parameter readbacks from independent evidence before
[exporting a capture](../../../../docs/api.md#edge-axis-capture) as a V1 request. During recording, read ordered batches with `GET /axis-capture/<device>/<id>/samples/<offset>` and advance by the number of returned samples.

## Domain verbs

### Validate / inspect (offline where possible)

```
cs check pous/*.st motor.ld.json     # files check TOGETHER (cross-file FBs resolve)
cs check hmi/overview                # server-side screen check (structure + variables)
cs check P0002                       # a problem code prints its full explanation
cs check bad.st --explain            # human mode + explanations (JSON always carries them)
cs transpile motor.ld.json [--with-map]   # the ST a graphical POU compiles to
cs symbols motor.fbd.json [--name pid]    # declared variables / FB instances (nothing if the file can't be parsed — `cs check` says why)
cs project check [dir]               # strongest offline gate: full project compile
cs project info  [dir]               # offline orientation (POUs/devices/edges)
```

`project check` is the compile gate, not I/O-map validation. Open the project
on a local server, then use `cs api POST /api/project/validate` for compile
diagnostics **and** static device/channel/access checks, without starting
devices. This recognizes configured gear routes, including parameter Input
echoes, and rejects Output bindings to gear feedback (see 06).

For an editor buffer send the text to `POST /api/check?path=controls%2Fpump`
using the extensionless slug to replace its complete disk copy. Without
`path` a partial buffer can still use other declarations from its file.
The server reads saved sources on every request, including changes that
preserve file size and modification time. Independent ST declarations
can be reused after an edit. Errors refer to the current buffer.
A duplicate dependency reports its declaration sites, even across calls.
Check, symbol extraction and POU saves accept 4 MiB of UTF-8 per HTTP
request. A 413 response means the input was too large. Retry a 429 after
other uploads or checks finish. A 408 indicates an upload exceeded 30 seconds.
Run the project check to include unrelated files.

`P9002` means the compiler could not finish a check. Fix the earlier
errors, then check again. After 64 semantic diagnostics the compiler
still reports a first error for each additional affected file.

The [language service](../../../../docs/api.md#language-service) indexes
open ST buffers on `/api/lsp`. Select an open project with
`?project=NAME` to include saved ST siblings. Open buffers take precedence.
A saved location carries its quoted ETag in `ia2Version`. Check it before
using the location. Check `relatedInformation` on a duplicate or failed
dependency. A workspace-wide `P9001` clears navigation until the source
group fits again. Use short request IDs. A `-32803` reply means the query
exceeded a location or reply limit. Narrow the query in the same
session. On close code 4001 reconnect and send open buffers
again. Reconnect after direct disk edits too. Use the project checks
above to validate the schedule and dependencies, including diagrams.

### Run / debug (online)

For a private local Modbus demonstration start the IDE server with
`--demo-modbus-addr 127.0.0.1:0`. Use the actual port in `demo_modbus_addr`
from that server's `/health`, only on a temporary loopback project.
An empty address means the demo is disabled or unavailable. Earlier
versions echoed the configured value even when binding failed.

`cs api POST /api/devices/<name>/modbus-probe --from -` uses the saved
configuration. Send `{}` for configured channels, or send both `kind` and
zero-based `address` with an optional `count` (default 1, maximum 125
registers or 2000 bits). Do not send null fields. HTTP 400/422 means
correct the input, 412 means re-read the saved version and 409 on RTU
means wait for exclusive access. Read `ok` and channel errors on HTTP 200.
Use only an authorized target. For the local example use the private port.

Get the `program` from `cs get project/variables` and match it to an
instance in `cs get tasks`. A POU file may contain multiple PROGRAMs.
Use the full schedule when configuring I/O for multiple instances.
Isolated runs with ambiguous I/O are rejected before a device opens.
`cs runtime status` shows RTT after the first successful poll and
`max_poll_gap` after the second. The gap includes any outage between
successful reads. Compare it with `last_good_age` and nonzero poll
overruns. Read current `unconfirmed_outputs` and `output_error`
separately from the last error.
Only a successful replacement on the affected channel clears a write
failure. Check the input's `stale` flag independently.

Pin `IA2_PROJECT` or use `cs --project NAME`. In local status, compare
`running_project` with the selected `project` before acting. The IDE has one
global run slot. A mismatched explicit project gets HTTP 409 on debug
commands, snapshots, forces, history and alarms (including ack). After Stop
the last frame is historical. A new run clears it. Local SSE snapshots have a
top-level `project` next to `type` and `data`. Filter before consuming.

Use `cs get runtime/timing` during a run to identify the instance missing
deadlines. Compare `start_delay_ns` with `duration_ns`. The former
includes waiting for higher-priority work. The latter includes I/O and
logic. Percentiles are nearest ranks over the latest 1,024 completed
invocations per instance, including steps. The `completed` and
`deadline_misses` counters are cumulative within the returned `run_id`.
Programs on one task share a release time. Each timing row is sampled
independently, possibly partway through the task. Compare values from
one snapshot to check a complete round.
A missing distribution is `null`. Use `cs get edges/<name>/timing` for
a configured edge. The direct edge endpoint is `GET /timing`.
See `docs/api.md` under “Scan timing by instance”.

For `cs get runtime/status`, `configuration_source` tells you what the
selected project's `program_instances` and `devices` describe. `running`
reflects the exact launch plan even after edits. `project` reads the files of
an idle or sibling project. `unavailable` means the read failed. Inspect
`configuration_error` before interpreting empty lists. Both fields are
absent if no project is selected or if the server predates this distinction.

Edge `GET /status?view=panel` (or `GET /api/edges/{name}/status?view=panel`
through the IDE) keeps health, alarm counts, `run_id` and `retain.attention`,
omitting `last_snapshot`, `forces` and recovery details. Use plain `/status`
to inspect values or forces. REST snapshots and ordinary SSE deliver full frames. `?delta=true` on the IDE's
`/api/events` or edge `/events` opts in to indexed row replacements.
Apply each complete row only to the immediately preceding sample of
the same project and run, matching `base_sequence` and row count.
On a mismatch discard the base and reconnect. Consult `docs/api.md`
for the complete contract. The CLI uses ordinary full snapshots.
Direct HTTP clients can negotiate gzip for either event stream, IDE
`/api/runtime/snapshot` and edge `/status`. Read `Content-Encoding` before
decoding. Use a streaming decoder or use `Accept-Encoding: identity`
when reading SSE with line tools.

Server and edge snapshots include `run_id`. Use the originating ID in
`X-IA2-Run-Id` for dependent requests. The guard covers local runtime
actions and direct edge HTTP, including Stop. Matching IDE proxies
forward it on edge debug commands and alarm acknowledgments. A stale
ID returns 409. Do not retry against a replacement. Use an empty body
for commands with no payload. If the connection closes without a reply,
check the run and its state before deciding whether to repeat a command.

A direct IDE HTTP client may send `X-IA2-Run-Id` with
`GET /api/runtime/snapshot?after=N&wait_ms=1000` to wait up to one
second for the latest sample with `sequence > N`. Add `&next=true` to
get the earliest retained match. Only one to eight frames are available
per run. Check for `sequence == N + 1` when continuity matters.
Timeout returns `null`.
The maximum wait is 5000 ms. A stopped or replaced run returns 409.

`cs stop` targets the global local slot across windows, including pending
starts. A Run cancelled by a later Stop returns 409. Do not automatically
retry it. The IDE returns 503 if it cannot start the scan thread. A
successful `cs run` acknowledges registration. Verify `run_id`, advancing
scans, `last_error`, RETAIN admission and device health. During startup a
Stop skips later devices and can interrupt initial Modbus TCP seed reads.
After Stop use `cs runtime status --json`. Match `run_id` and
`teardown.project`. Wait for `teardown.pending` to become false and
inspect `teardown.watchdog_tripped`, `teardown.latch_reason`,
`teardown.error` and `teardown.failsafe_status`. These belong
to the last stopped run until its project closes or a new run starts.
The error includes failed or unconfirmed final RETAIN attempts. Check
`persistence.final_save` for skipped writes and check device feedback
separately after shutdown. For Modbus, check the reported starting
channel and offset on a failed stop write. Long frame gaps or per-channel
fallback can leave a stop incomplete even when normal polling works.

```
cs run [--program NAME [--file path.st]]  # tasks.toml schedule, or one PROGRAM
                                           # waits for device teardown, including late reconnects;
                                           # exit 2 + "still shutting down" after 10 s, retry
cs stop                                    # returns when the stop is requested, not when devices are safe
cs runtime status [--edge NAME]      # mode + forces (no variable values)
cs runtime snapshot [--vars a,b] [--edge NAME]   # LIVE VALUES — the read you want
cs runtime pause | resume | step [N] [--edge NAME]   # timer-driven pause may hold last outputs;
                                     # bus-clocked pause/step latches outputs off until restart
cs runtime force <var> <value> [--edge NAME]     # pinned every scan; type-aware encoding
cs runtime unforce <var> [--edge NAME]
cs runtime write <var> <value> [--edge NAME]     # one-shot (program may overwrite)
cs runtime ack <alarm-id> [--edge NAME]          # acknowledge an alarm (see 09-sim-alarms.md)
```

Use `instance.variable` to address a particular PROGRAM. The CLI checks
its owner in `snapshot.instances` before encoding a command, even when
the row is published bare. On older hosts that omit `instances`, use
the exact published name. Never guess the owner of a missing target.

Value encoding for force/write: human notation — `TRUE`/`FALSE`/`1`/`0`
for BOOL, `50.0` for REAL (the CLI bit-packs by the variable's live
type). Place negative numbers after `--` as in `cs runtime force setpoint -- -5`.
For LINT, ULINT, LWORD and LREAL the CLI sends a typed IEC literal.
Use `cs runtime write parts 9007199254740993` for a ULINT or
`cs runtime write delay LT#1250000ns` for an LTIME. Supply units for
durations. A direct JSON client must quote the entire typed scalar,
e.g. `{"value":"ULINT#18446744073709551615"}`. A JSON number uses
the older signed 32-bit wire format. Receipt and force-list values keep
the input encoding. A typed literal may be normalized in the reply.
Write a fractional value as `LREAL#0.5` and a signed integer as `LINT#-7`.
Use unsigned digits after a radix prefix, as in `LWORD#16#AB_CD`.

HTTP variable writes also accept `pulse_ms` via `cs api` or HMI. The duration
starts when the VM applies the write. The runtime services due resets on
the first eligible scan round at or after expiry, including while paused,
with a separate budget of 16 due resets per round, earliest deadline first.
A later pulse, plain write (including MQTT) or force replaces the reset
when it reaches the VM, including through a bare or qualified alias. A rejected write leaves the reset active. A reset writes zero
outside governance bounds and logs unconfirmed device delivery. The VM's
current value is sent on normal link recovery. Once enqueued, the pulse
write and reset survive a caller disconnect.
For a retained slot, periodic and final samples taken during a pending
pulse store its reset value (zero). A later accepted plain write cancels
the reset and is sampled normally. A force takes over when applied on
a scan. Registering or canceling a force while paused leaves the pending
reset intact. An earlier durable checkpoint remains unchanged.

On a timer clock, `step N` executes **each scheduled instance** once per
round, then pauses. The first round is due immediately and subsequent
rounds use the shortest task period. Timers still measure elapsed time.
A new step request replaces the remaining count, even for the same N.
Zero requests pause. The response reports mode at dispatch, not completion.
Check mode and the resulting values before relying on the outcome.

A timed-out or cancelled `cs run` does not abandon the previous run's
cleanup. Retry waits for the same teardown before starting anything.

The IA2 compiler supplies the symbol type used to render snapshot `value`.
STRING is a single-quoted Latin-1 IEC literal; WSTRING is double-quoted
with UTF-16 `$XXXX` escapes; enums show `NAME (ordinal)`; aggregates
show `<TYPE>`, not a fake numeric value. TIME remains `T#1500ms`.
`bits` holds the raw slot. Its full 64-bit integer may not survive a
JavaScript JSON parse. Read `numeric` for a chart and `value` for exact
display. A null `numeric` includes unsupported types, non-finite values
and integers outside the safe JSON range. `access` is `read_only`,
`force_only` or `write`. The running host still checks each command.
A paused step executes one scan of every scheduled unit.

For floating-point diagnostics, `MIN` prefers negative zero and `MAX`
prefers positive zero. Both select the numeric operand when only one
operand is NaN. New NaNs from arithmetic use `0x7fc00000` (REAL) or
`0x7ff8000000000000` (LREAL). Direct copies keep the source payload.

When fetching `runtime/history`, use up to 256 distinct `vars`. Queries
over 4,096 series or 131,072 points return 422. Narrow the window or
increase `step_ms`. A busy historian returns 429.
Use the separate `history/previous` path for the latest sampled
predecessor. A current response names it in `previous_run_id` when
available. A missing recording returns 404. Only `vars`, `from_us`,
`to_us` and `step_ms` are accepted.

The value must FIT that type: `40000` on an `INT` exits 2 naming the
range, rather than arriving as -25536. `UDINT`/`DWORD` may exceed
`i32::MAX` and ride the wire as their bit pattern, which is lossless
precisely because the range is checked first. A non-finite `REAL`
(`1e40` parses as +inf, `nan` as NaN) is refused for the same reason.
The CLI refuses writes and forces without an observed IEC type. Local
commands bind type lookup and mutation to the same `run_id` and wait up
to five seconds for the first snapshot. For `--edge` the CLI requires
a matching snapshot in the edge status and sends its run ID through the
IDE proxy. Use matching binaries. Older proxies may ignore the header.
The IDE allows eight edge reads and eight edge commands independently.
A busy proxy returns 429. JSON and error bodies preserve their original
bytes. Replies over 32 MiB for reads or 1 MiB for commands and invalid
success JSON are transport failures. A failed transport does not establish
that a command failed. Check the run and audit before trying again.
A 503 on a local snapshot or an edge status read can mean the snapshot
encoder ran out of capacity. Read `/health` on the edge, verify the run
and resume observations with a fresh frame. An SSE disconnect or a
sequence gap invalidates any continuous observation window.
A 429 can also signal status or RETAIN response pressure. Release stalled
reads before retrying. Monitor `console_dropped` on `/health`. The edge's
`/logs` tail reports its own `dropped` counter. The SSE `lag` event counts
lines missed by a slow reader. Use the run's typed receipts even when the
log looks complete.

A write receipt's `sample_after` is the last capture attempt before
application. Wait for a strictly greater `sequence` on that same run.
The optional `timer` object reports the latest and peak start delay plus
`late_starts` (at least one period late at dispatch). On Linux
`linux_rt_priority` reports the timer scan thread's verified `SCHED_RR`
priority after an explicit request. Status omits it when scheduling is
inherited. On Windows `windows_priority` reports a verified relative
priority on the timer-driven scan thread. In a normal process IA2
requests +2. Set `IA2_WINDOWS_SCAN_PRIORITY=0` before launching the host
to leave scheduling unchanged. An explicit `1` or `2` must verify at
startup. Device I/O and background reconnect threads handling Modbus
request +1 by default and inherit priority with scan setting 0 or 1. Check start delays and missed
deadlines on the target machine.
On macOS an optional `macos_budget_us` reports the Mach computation budget verified at
startup. On the ordinary macOS path `macos_precedence` reports verified
relative thread importance. Neither guarantees deadlines. Check
`timer.watchdog` on live status or probe and `teardown.timer.watchdog`
after Stop for the five misses behind a deadline latch. CLI status and
probe summarize how many were already late at input dispatch.
On a late fifth start that instance skips all its ordinary writes. A
deadline crossed during output can leave earlier adapter calls in flight.
Read `failsafe_status` for the separate safe-value attempts.

Governed projects (`[governance]` in `project.toml` — see 09): in
`allowlist` mode a write to an unlisted variable exits 2 with the
server's 403 reason on stderr, and a rule's `min`/`max` **clamp** the
value — the echoed value is the applied bound, which may differ from
what you asked for. A write that can't be honestly clamped (NaN to a
min/max-ruled REAL, or a rule range containing no representable value
of the variable's type) is denied like an unlisted one — exit 2, 403
reason on stderr (see 09). `force` is not governed (deliberate debug
bypass — 09 again).

Force precedence: the force is applied after the input read and before
the program runs, so it beats the bus but loses to the program — a
variable the program assigns every scan (most outputs) is overwritten by
that assignment and the forced value never reaches the field, while the
CLI still reports success. Force variables the program only *reads*
(setpoints, mode requests, jog commands); to override a program-written
output, give the program an override input it applies last. In a
governed project, remember force bypasses `[governance]` by design (see
09) — drive governed setpoints with `cs runtime write` so the clamps
apply, and keep force for commissioning/debug overrides.

### Simulate (prove behaviour before hardware)

```
cs sim run scenarios/fill.toml [--program NAME] [--trace out.jsonl] [--keep-running] [--no-run]
cs sim run scenarios/pulse.toml --virtual [--program NAME] [--json]
cs sim run examples/native_writes/scenarios/pulse.toml --virtual --project-dir examples/native_writes --watch left.Running,right.Tick --trace pulse.jsonl
```

With `--project-dir DIR`, `--virtual` runs the project on disk in the CLI.
Omit `--server` and `--project` in this mode. The scenario path is relative
to the current directory. Use `--watch NAME,...` to record each release
with a watched instance. `--json` includes the columns and rows. With
`--trace FILE` the CLI saves JSONL and reports the path and row count.
A terminal VM failure can return `fault_trace` even for a passing
`expect_fault`. Read the innermost frame first. The same field appears
on `cs runtime status --json` for a live-clock fault. If present,
`fault_trace.range` gives the rejected integer and inclusive limits
as decimal strings in `value`, `low` and `high`.
For arithmetic traps, `fault_trace.operation` can show actual operands
such as `DINT#120 / DINT#0`. Use `kind` for decisions. A published
snapshot predates the fault and can contain different values.
Both clocks include `clamps` in JSON when write governance changes
a requested value. Each entry gives the step, variable, requested
value and applied value. Inspect these even on success.

Without a directory, `--virtual` posts the file contents to
`/api/sim/run` for an isolated cold start. It leaves the live run alone.
Its JSON adds `clock`, `simulated_us`, `releases`, `invocations` and
`completed_steps`. Explicit non-synchronized EtherCAT `_sim` plans also
report `simulated_devices` and `gear_ticks`. See reference 09 for the
timing model, supported steps and limits.

With the default clock, `cs sim run` checks for `run_id` before it starts,
then guards observations, writes and cleanup with `X-IA2-Run-Id`. A
trace must use a regular file distinct from the scenario, including
hard links. Both clocks follow symlinks to existing regular files and
reject pipes. A rejected start leaves an existing trace intact. A
replacement aborts the scenario with 409 and remains running. Unconfirmed
cleanup cannot pass. The CLI polls the guarded teardown receipt for up
to ten seconds after its Stop. Missing results, timeouts and device
cleanup failures return exit 3. `--no-run` attaches to a live run and
never stops it.
Manual `cs stop` remains global.

Exit 0 = every expectation held; 1 = a step failed (the report names
the step, the deadline, and the last observed value). Scenario
vocabulary + alarm/history workflow: `references/09-sim-alarms.md`.
Use `expect_fault = { contains = "VM execution budget exceeded", within_ms = 5000 }`
to assert a terminal fault. On the live clock it requires `running=false` and a matching
`last_error`; a stopped program without that error does not pass.

### Deploy / edge

```
cs deploy <edge> [--if-match @edge.etag]  # tar → ssh → versioned extract → atomic swap → systemd restart
cs probe <edge>         # reachability; exit 0/1
```

`probe` distinguishes *reachable* from *working*. A runtime with an I/O failure can still answer `/health`.
The CLI prints `⚠ … reachable` and `fieldbus DEGRADED — N affected · <names>`.
Check for a rejected output as well as a lost connection. **Exit code stays 0** — the edge IS reachable — so scripts that
gate on health must read `fieldbus_healthy` / `unhealthy_devices` from
`cs probe --json`, not the exit status. Same data on
`/api/runtime/status`'s `device_health` for a locally-running program.

`watchdog_tripped` is the third field such a gate must read, and the
nastiest: a latched runtime is reachable AND fieldbus-healthy AND its scan
count keeps climbing, while normal output publication is inhibited. `probe` prints
`WATCHDOG LATCHED` for it, or `OUTPUT PHASE INHIBITED — <reason>` when the runtime says
something else latched them (the project's `[supervision] safe_state` policy, an
execution-budget trap): `latch_reason` in `cs probe --json`. Only a restart clears it.

`fault` is the fourth: the edge's program stopped (a VM trap, say), and the
runtime answers while running nothing. `probe` prints `PROGRAM FAULTED —
<reason>`; the edge's `/status` carries the same `fault`. An edge build
predating the field reports `fault: null` here even when faulted, so check
`cs get edges/<n>/status` on an old edge.

`snapshot_tap` is the fifth: the task that feeds history and process alarms
from the scan loop can end (or fail on every snapshot) while the program runs
fine, so the edge is reachable, fieldbus-healthy and scanning while it records
no history and evaluates no alarms — `alarms_standing: 0` then means "nothing
is evaluating", not "no alarms". `probe` prints `SNAPSHOT TAP STOPPED` when
`snapshot_tap.running` is `false` (only a restart clears it),
`SNAPSHOT TAP STALLED` when `stalled_for_ms` is set (a stage blocked inside one
snapshot, usually a write that does not return: `running` stays true and
`faults` stays 0) and `snapshot tap FAULTED N×` when `faults` is above zero, each followed by a `policy:` line (the `supervision` the runtime is enforcing; "not reported" means an older runtime that IGNORES a declared `[supervision]`); a count that climbs
between two probes is failing now. It is `null` for an edge build that
predates the field.

Check `snapshot_dropped` for missed publications and `history_persist_dropped`
for lost disk rows on the edge. A working live view alone does not establish
durable history. Older probes may omit these fields. `last_scan_us` and
`max_scan_us` on runtime status measure active rounds, excluding the sleep
between deadlines. See `09-sim-alarms.md` for window and query limits.

Deploy first freezes regular project files into a private temporary snapshot.
Preflight and upload use the same copy; later saves cannot alter the upload.
Symlinks and special files are refused before upload; replace them with regular
files. The snapshot is removed after completion or cancellation. The shared
runtime loader validates governance, tasks, devices/iomap, the multi-PROGRAM
shared-globals rule and compilation. Refusal is `ok:false`, empty `version`,
`health:null` and the reason in `log`; nothing on the edge changes. This uses
the server compiler; a carried-forward edge binary may differ. Runtime faults
remain the responsibility of the post-restart check.

A configured server-side `IA2_RUNTIME_BIN` must name a readable ELF executable.
IA2 checks native image class, byte order and machine against the edge shell
before stopping the service. Under systemd the unit must be inactive
without a queued job before switching, even after a successful stop.
See [workflows](04-workflows.md).

A failed stop, failed restart, broken tar stream or missing version stamp
fails deploy (`ok:false` + log). An enabled system unit requires noninteractive
`sudo -n systemctl stop ia2` before the switch and `sudo -n systemctl restart ia2`
after it. A failed restart triggers another stop to cancel retries before
restoring the prior link. If that stop also fails, the installer removes
its own current link, retaining both version directories. It leaves a
detected outside selection alone. The user manager is never a fallback.
Check the journal and plant state before choosing manual recovery. The installer withholds publication
on incomplete transfer or an occupied publish lock. Check the outcome of
the active deployment before retrying a conflict. After restart the server requires
the installed version's `deployment_version`, continuous mode and advancing
positive scans in consecutive `/status?view=panel` reads. A runtime without
this version field cannot confirm a new deployment. Check its loaded
project and software before retrying.
A changed `runtime_id` or reset counter/uptime restarts that observation; older
runtimes without an identity use the weaker counter/uptime evidence. Equal
counts are waited for (long-cycle tasks). The entire check, including SSH
reads and sleeps, is bounded to 30 s. `health.state` is `faulted` for a fault
or watchdog, `not_running` for paused/step, `unprotected` when the project declares a `[supervision]` the edge's runtime does not enforce (an older runtime ignores it), `unmonitored` when the runtime's
snapshot task (history, process alarms, the scan counter) has stopped, is stuck
on one snapshot or its `snapshot_tap.faults` is rising — the program may scan but no alarm can be
raised, and the deploy says so instead of "program not running" — or `unknown`
when progress cannot be confirmed by the deadline; all are `ok:false` (exit 1). **Unknown does not
prove stopped or safe.** A task longer than the window can remain unknown.
After a failed health check the new version stays current. Inspect runtime
and plant state before manual rollback or restart. There is no automatic restart of the old program. The log's
`PREV=` names the previous version. `not_checked` (no restart / install_dir
drift) keeps `ok:true` for installation only; the IDE marks operation
unconfirmed. Drift also has a structured `warning`.
The attach and deploy HTTP routes accept the saved edge document's
`If-Match`. The IDE supplies it automatically. Pass the quoted ETag or `@FILE`
to `cs api ... --if-match` or `cs deploy ... --if-match` to request it. On 412, re-read the target
and check the host and ports before trying again. Deployment rejects
a changed target during preflight even without a caller condition.

`cs api POST /api/edges/<n>/attach` replaces the previous tunnel. Keep
`attachment_id` with `local_port`. Use
`cs api POST "/api/edges/<n>/detach?attachment_id=$id"` to close only
that connection. A 409 means a replacement exists. An unconditional
`detach` also cancels an in-flight attach. Recheck `GET /api/edges/<n>/attachment`
after reconnects or endpoint edits. A forwarding port alone does not
confirm that the runtime is healthy.

### Shared operator operations

On an opted-in project, discover the running target with
`cs --server "$SRV" --project "$PROJECT" ls runtime/operations`. Read
receipts using `cs --server "$SRV" --project "$PROJECT" get
runtime/operations/<group>/receipts/<operation-id>`. Send action bodies
using the existing escape hatch.

```sh
cs --server "$SRV" --project "$PROJECT" --json api POST   /api/runtime/operations/cycle --from "$IA2_OPERATION_REQUEST"
```

The request file holds the exact `target` from discovery and a
`command` object. Acquire a UUID lease, renew it while controlling,
and use decimal strings in engineering units for Check. Commit references
the returned `check_id` and its own operation UUID. Read back
`accepted` and its correlated PLC evidence before starting that
version with a fresh UUID. A retry uses the original UUID. On connection
loss, query its receipt first and acquire a fresh lease once conditions
permit. Stop references the target and a UUID, and works without taking
control. Interpret its confirmation separately from the run receipt.
Commands on the IDE use the usual `cs agent run` wrapper. The direct
edge operation API has its own lease and origin attribution.
[Shared HTTP contract](../../../../docs/api.md#shared-operator-operations)

### HMI authoring actions

```
cs hmi generate <slug> [--title T] [--force]
cs get hmi/overview --etag-file screen.etag > screen.json
# Author ops.json from screen.json.
cs hmi op overview --from ops.json --if-match @screen.etag --etag-file screen.etag
```

Generated overviews pair equipment commands and feedback within each
PROGRAM instance. Signal arrows do not imply physical flow. Check the
suggested bindings and confirmed writes before using a generated screen.
CLI `--force` replaces unconditionally. For guarded replacement, the HTTP
`POST /api/hmi/{path}/generate` endpoint accepts `If-Match` with the original
screen ETag and `{"force":true}`. A changed screen returns 412.

CRUD is the quartet (`cs ls hmi`, `cs get/set/rm hmi/<slug>`); palette
contract is `cs get hmi-symbols`. See `references/08-hmi.md`.
Pass the original quoted ETag or `@FILE` to `--if-match`. Both a bare
operation array and `{"ops":[...]}` are accepted. `--etag-file` writes
the resulting version after success while stdout keeps `{touched, issues}`.
HTTP 412 prints the server's error and exits 2. Keep your local ops,
re-read the screen and reconcile before resubmitting. `cs hmi op --force`
explicitly requests `If-Match: *`, which checks only that the screen
exists. On a lost reply or an exit 3 after submission, inspect the saved
screen before a retry.

### Libraries

```
cs ls library                        # registry + import state
cs library import process-control [--blocks fb_pid.st,fb_ramp.st]
cs rm library/process-control
```

An import commits the selected files and the version entry together. If
`cs` prints a recovery or commit-unconfirmed message (exit 3), or the
response is lost, reopen the project if needed and inspect `cs ls library`
and the imported POU sources before retrying. A transient busy message
during a read means the project is currently being updated. A library path
or permission conflict (HTTP 409, exit 2) means the project needs attention
before the import or removal can proceed. Preserve the existing files and
inspect the reported library name or access permissions.

### Projects & sessions

```
cs ls projects                       # open projects; * marks the active fallback
cs project create <name>             # → ~/Documents/IA2/<name>/
cs project open <path> | close
cs agent run --label "..." -- bash -c '...'    # REQUIRED wrapper for multi-step work
cs agent enter --label "..." / cs agent leave  # script-managed session variant
```


The portable Windows ZIP starts with `IA2.exe` and prints a loopback URL.
Set `$env:IA2_SERVER` to that URL in PowerShell and run `.\bin\cs.exe ls projects`.
Do not assume port 3001. A nonempty `IA2_HOME` on the server anchors `~`
and relative paths, with new projects in `projects/` and settings in `config/`.
The Windows launcher sets this to its own `state/`. Use Windows paths such
as `D:\PLC\demo` or `~\projects\demo` on a Windows server. Open and browse also accept the surrounding
double quotes from the File Explorer **Copy as path** command.

The IDE resolves the project root when opening it. A different directory
with the same name, or the same directory under a different name, returns
409. Check `cs ls projects` before closing anything. Closing a live project
stops its run, and closing the last one leaves the next session empty.
A reopen cancels any start still compiling for that project.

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
is equivalent. There is no SDO set/rm resource. Preserve the returned raw bytes,
identity and timestamp as evidence; apply the drive dictionary's signedness and
scale. Do not label old startup configuration as current readback. Busy/unsupported
returns 409, unavailable 503, timeout 504, and drive abort/protocol failure 502;
errors propagate through the edge proxy. `_sim` explicitly rejects live uploads.
See `docs/api.md` for bounds and `docs/edge-deploy.md` for startup verification.

## EtherCAT cycle handoff status

`cs get runtime/status` exposes optional `device_health[].cycle` for a device
with `scan_sync = true`: ticket/frame counters, first latched fault and the last
32 sequence events, including `dc_send_expired` when output selection misses its
DC-slot limit. Steady DC discontinuities include raw previous/current DC
nanoseconds in the first fault reason. `consumed` means selected for bus exchange, not proven drive
application. Pause/step or a missed cycle latches `watchdog_tripped`; resume and
bus recovery cannot re-arm it. The option defaults off and requires one SYNC0
clock source, no gear, and matching PLC task periods. A full runtime debug
command queue returns HTTP 429. Cycle diagnostics distinguish a missing
begin, missing commit and late bus selection. Optional `handoff_timing`
reports maximum issue-to-begin and begin-to-commit times and minimum deadline
margins at begin and commit for every accepted commit since gate creation.
Use `committed` for coverage and the bounded event ring for recent sequence
details. Linux cycle status can include a monotonic origin for correlation
with scan traces. See
[the contract](../../../../docs/scan-cycle-handoff.md).

### Output latch confirmation

When reading runtime status or `cs probe`, distinguish `watchdog_tripped`
(normal output publication inhibited) from `failsafe_status` (per-adapter
safe-value attempts). Its `pending` names and `unconfirmed` device/error rows
require attention even when transport health is good. `acknowledged` has the
adapter's scope, not physical readback; `null` is no report. Check device health
for configured adapters that never connected. Ready adapters can complete
failsafe and shutdown while another still owns its transport. A timed-out
acknowledgement remains unconfirmed until the owner returns a result. The
IDE waits for actual EtherCAT worker exit before a replacement run. Restart
creates a fresh gate after teardown. Establish physical output state with
independent feedback.


## Engineering-state evidence (read-only device observations)

```bash
cs --project demo get runtime/engineering-state
cs --project demo get edges/edge-a/engineering-state
printf '%s' '{"device":"bus","slave":1}' | cs --project demo api POST /api/runtime/engineering-state/refresh --from -
# For the selected edge use /api/edges/edge-a/engineering-state/refresh.
```

GET reads a bounded archive without contacting hardware. POST explicitly uploads
parameters through the existing master; it cannot start a stopped service or
write drive parameters. Use `cs agent run` for multi-step work as usual. Inspect
`observation.parameters[*].error`, `saved`, `storage_error`, `runtime_session`,
identity strength and timestamps; HTTP 200 does not mean every read succeeded.
Read failures are unknown, not zero, and prior observations remain historical.

For position discrepancies, inspect `absolute_mode` (SV660N H02-01), `retention`
and findings before asking the operator. `disabled_incremental` explains why a
coordinate cannot be compared across drive power cycles; it does not prove a
battery fault or actual physical movement. `configured_absolute_unverified`
means configured only, not retention acceptance. `mechanical_reference` and
`bus_continuity` remain `not_verified`; no record grants motion authority.

Reuse applicable operator facts from the operation record with their original
source and scope. A new chat, PID or reconnect alone does not invalidate those
facts. Automatically re-read observable conditions; ask one focused question
only when a fact needed for the authorized action is genuinely missing or
contradicted. A stationary drift observation can use a new local sample interval;
a move relying on old machine coordinates needs an established reference and
travel budget. Never restore an offset by adding the previous position to zero,
or reset the cumulative budget on each new session. This feature supplies the
read evidence; it does not yet persist operator confirmations or implement a
machine-coordinate admission gate. Details: `docs/engineering-state.md`.

## RETAIN recovery

Schema 3 identifies each scalar by a case-insensitive path. An internal
`VAR RETAIN` in a nested FB belongs to its own instance, e.g.
`main_inst.line1.totalizer.count`. Fixed arrays and nonempty structures
may nest if every leaf is Boolean, numeric or bit-string. Use a full scalar
key such as `main.bank[-1,2].points[-1]` in `required` and migration rules.
Indices are the signed source coordinates in declaration order. Whole FBs,
text, enum, subrange and time/date fields disqualify the declaration.
Check `final_save` and the checkpoint receipt after
stopping. A previous checkpoint at the same generation can still exist
when the final write failed.

`cs get runtime/retain --project NAME --server URL` returns the shared recovery
conclusion and persistence health for that project's last run, even after a
startup fault. `cs get runtime/retain/checkpoint --project NAME --server URL`
exports only a durability-confirmed checkpoint and its receipt; 409 means none
exists yet. Edge `/retain` and `/retain/checkpoint` have the same contract.
Only direct successful checkpoint reads (`cs get` and `cs api GET`) allow
up to 192 MiB for the original JSON, the decoded state and the receipt.
The CLI validates and prints this JSON without pretty-printing it. Hash
the UTF-8 content of `checkpoint_json`, with no added newline. Other CLI
responses remain limited to 32 MiB.

Persistent projects declare `[retain].project_id` and `instance_id`, required
qualified keys, cold-start conditions and optional loss budget in project.toml.
Undeclared IDE runs remain ephemeral. Persistent edge runs do not silently adopt
schema 1/2 or same-name values. Compare identity and scalar layout before any
VM restoration. Read `recovery.admitted`, `attention`, `last_durable`,
`pending_age_ms` and `final_save`; Running and a 5-second sampling cadence do not
prove recovery or a maximum loss window.

Use the existing `cs api` JSON-body mechanism for
`POST /api/runtime/retain/resolve` (edge: `/retain/resolve`) only after the run's
writer stops. Supply an expected source SHA256 and an explicit cold_start,
discard or complete migration mapping. During migration use exact checkpoint
keys (the task instance is lowercased separately) and always map every required
key. `initialize_required=true` permits defaults for **optional** unmapped keys
during migration and for required data during cold start or discard.
Source bytes are archived first. A stopped edge can use
`ia2-runtime --project-dir PROJECT --state-dir STATE --retain-resolve REQUEST`.
REQUEST must be a regular JSON file up to 16 MiB. Read the JSON receipt
from stdout. Diagnostics go to stderr. The command compiles
and locks storage without connecting devices. Keep REQUEST,
verification copies and evidence inside the active project. The result requires
restart and does not reset a latch. Never delete the whole state directory or
replay failed motion to initialize RETAIN. See docs/retain-recovery.md for the
supported type/transition matrix and downgrade restrictions.

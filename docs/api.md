# IA2 HTTP API

**Audience:** AI agents (Claude Code, Cursor, Codex) and humans curling for diagnosis.

**Address:** `http://127.0.0.1:3001` (the IDE backend). The edge runtime binary
serves a smaller subset on its own port — see `docs/edge-deploy.md`.

**Auth:** none (localhost-only). Remote access via SSH port-forward.

For actions without a documented payload, send an empty body. Both hosts
also consume small legacy payloads such as `{}` before applying the action.
This preserves [HTTP/1.1 connection reuse](https://www.rfc-editor.org/rfc/rfc9112.html#section-9.3)
when the body arrives after the headers. For requests admitted by the
browser guard but rejected before the handler reads the body, both
hosts discard up to 64 KiB for at most 500 ms. An unfinished request,
an oversized remainder or a pending `Expect: 100-continue` closes
that connection. A disconnect does not prove that an action was
rejected. Check the resulting state before retrying.

**Browser access guard.** A loopback port is reachable by pages open in the
user's browser, so both HTTP services enforce these rules:

- A request with `Origin` must match the request's `Host` name and effective
  port, or an explicitly allowed origin. This covers reads, CORS preflights
  and WebSocket handshakes. Refusals return `403` with a reason and no CORS
  headers. The hosted UI and `vite dev` (which forwards `Host` and `Origin`
  unchanged) work without configuration. The Host comparison deliberately
  does not compare schemes, because a proxy may terminate TLS; this is a
  host/port check, not the browser's strict scheme/host/port origin comparison.
- Without `Origin`, a present `Sec-Fetch-Site` must be `same-origin` or `none`.
  `cross-site` and `same-site` requests are refused even for GET/HEAD: edge
  reads can launch SSH commands. Only GET/HEAD top-level HTML navigations
  (`Sec-Fetch-Mode: navigate`, `Sec-Fetch-Dest: document`) may open the IDE's
  `/`, `/index.html` or `/hmi.html`. API navigations, frames and cross-origin
  subresources are refused. Responses vary by the three Fetch Metadata headers.
- The IDE frontend treats `/index.html` as an alias for `/` on both the
  static server and Vite. It replaces the browser history entry, preserving
  query parameters (including `project`) and the URL fragment. This is a
  client-side redirect after the HTML request passes the guard; it does not
  widen the list of allowed HTML entries or API access.
- Tools with neither `Origin` nor Fetch Metadata (`cs`, curl, the SSH/curl
  proxy) still work. Legacy browsers that send neither header cannot be
  distinguished from these tools: their blind GET requests remain a residual
  exposure. This guard is not authentication.
- While bound to loopback, including IPv4-mapped IPv6 loopback, `Host` must
  also name loopback: `localhost`, `*.localhost`, `127.0.0.0/8`, `[::1]` or a
  mapped loopback literal. This stops DNS rebinding. IPv6 literals in Host,
  Origin and the allowed-origin configuration are normalized before comparison.

Name a separately hosted front-end with `--allow-origin http://host:port`
(repeatable) or `IA2_ALLOWED_ORIGINS` (comma-separated; flags take precedence).
These explicit origins include their scheme, host and port; wildcards and
`null` are refused. On the runtime, invalid configuration fails **before
project loading, compilation or device/scan startup**. A named front-end must
use CORS requests so its Origin identifies it; an originless cross-site GET
does not inherit this permission.

Binding beyond loopback (`--bind 0.0.0.0:…`) disables the Host restriction and
logs a warning: the API still has no authentication. Browser local-network
permissions are an additional client-side check, independent of this guard.
Chrome's Local Network Access permission mechanism supersedes the former PNA
preflight proposal; absence of `Access-Control-Allow-Private-Network` alone
does not mean a named public origin cannot connect. See the
[Chrome 142 release notes](https://developer.chrome.com/release-notes/142#local_network_access_restrictions)
and [LNA proposal](https://wicg.github.io/local-network-access/).

**Conventions:**
- Resources are plural nouns under `/api/<resource>`.
- Names with `/` (folder-nested POUs, devices, edges) are URL-encoded — the
  `%2F`-encoded form decodes back to `/` inside the path param. E.g.,
  `GET /api/pous/pid_loops%2Ftemperature`.
- All bodies are JSON unless noted. POU sources are `text/plain`.
- Select an open project with `X-IA2-Project`. To send Unicode names,
  percent-encode the UTF-8 bytes and add `X-IA2-Project-Encoding: percent`
  (for example, `demo%20line` selects `demo line`). The IDE and CLI apply
  this encoding automatically. Without the encoding header, legacy values
  remain literal: `a%20b` selects the name `a%20b`. Unsupported encodings
  and malformed encoded values return HTTP 400 instead of falling back
  to the active project.
- Errors are HTTP status + a human-readable body. 4xx for client errors,
  5xx for server bugs. A panic inside a request handler is one of those
  bugs: it is answered `500` with the panic text in the body and logged at
  ERROR, not with a closed connection. The handler may have got part of the
  way first, so after such a `500` on a write, re-read the resource before
  retrying.
- A queued project edit, registry change or run preparation that cannot
  start on a blocking worker within one second returns 503. This limit
  starts at dispatch to the worker queue. It excludes lock waits and
  execution time. An abandoned queued operation cannot run on a later
  request. Once a worker claims a change, it finishes even if the client
  disappears. After an ambiguous transport failure, check state before
  retrying. `POST /api/check` uses its existing `check-aborted` diagnostic.
- Generated TypeScript types live under `apps/web/src/types/generated/` and
  are the source of truth for request/response shapes.

---

## Document versions and concurrent edits

`GET /api/pous/{path}`, `/api/hmi/{path}`, `/api/devices/{name}`,
`/api/edges/{name}`, `/api/iomap`, `/api/tasks`, `/api/alarms`, and
`/api/northbound` return a quoted strong `ETag`, derived from backing-file
bytes (including whether an optional config file exists). Keep that version
with the document you read. On the corresponding whole-document `PUT`, send
`If-Match: "<version>"`. If another writer has changed the file, the server
returns **412 Precondition Failed** without writing; re-read the document
and reapply the edit. Weak `If-Match` tags never authorize a write.
`If-None-Match: *` allows creation only when the backing file is absent.

On Windows a sharing reader can keep reading the previous bytes after a
save. If Windows refuses replacement because the destination is locked
or read-only, document `PUT` returns **409**. Keep the working copy,
resolve the file access problem and retry with the same version. A `412`
still requires re-reading the document.

Manifest and document reads require regular files. The project store
accepts up to 16 MiB per document on disk, counting actual bytes read.
The same byte budget and a 4,096-file ceiling apply independently to the
POU set, the device listing, the edge listing and each FB library. The
compiler's per-source and HTTP request-body limits still apply. A direct
document GET over the store limit returns **413**.

`POST /api/check`, `POST /api/symbols` and `PUT /api/pous/{path}` take
up to 4 MiB of UTF-8 per request, including chunked uploads. An invalid
encoding returns **400**, an oversized body **413** and an upload taking
more than 30 seconds **408**. Admission reserves the announced size
(256 KiB minimum) or 4 MiB for an unknown length. The IDE shares a 64 MiB
reservation pool for these three operations and returns **429** when it
is full. A rejected upload never reaches the document writer.

Document GETs share four file readers/encoders and up to sixteen
responses in flight per IDE process. Requests waiting more than three
seconds for these permits return **429**. Writes serialize within one
open project. Closing or reopening waits for edits already committing.
The project tree, POU list and variable indexes take a shared document
permit while reading their inputs. A concurrent save in the same server
waits for that read, then can proceed while the server parses the captured
sources. A response describes that read even if a later save has finished.
Within one open project, runtime status, the library list, ST checks and
project validation also coordinate their file reads with document writes.
The server releases the read lock before compiling the captured sources.

The GET body and tag come from one read. A guarded replacement checks
the selected path and original bytes under the project writer lock after
staging and syncing the new file. Independent IA2 processes sharing a
directory can see **503** while another process holds the lock. Library
imports and removals also take an exclusive transaction lock. Re-read
before retrying. A missing version uses a create-only publish.

On Linux and macOS the store also checks the file displaced by the
[atomic exchange](https://man7.org/linux/man-pages/man2/rename.2.html).
If another writer won the race, IA2 attempts to put its file back. If
another change prevents rollback, the error identifies the preserved
temporary file. Inspect both files before retrying. This is a single-file
protocol on a filesystem supporting the required rename operations.
A non-cooperating editor may observe a transient replacement or change
a file again. Other platforms rely on cooperative locking during the last
rename. Separate reads of multiple files do not form one transaction.

Successful whole-document PUTs return the resulting document version in
`X-IA2-Version`; named-document creation POSTs return `ETag`. The separate
PUT header follows [RFC 9110 section 9.3.4](https://www.rfc-editor.org/rfc/rfc9110.html#section-9.3.4)
because JSON writes can be normalized into TOML. Both receipts hash the
bytes submitted to the atomic writer. Use the result as the next `If-Match`.
An intervening edit cannot silently donate its tag to an earlier response.
Raw HTTP and `cs api` whole-document PUTs without precondition headers
are unconditional. When an alarms PUT inherits the existing supervision
policy, that merge checks its input version even without a header. HMI edit batches have the separate contract below.
`cs set` replacements require the
original `--if-match <ETag|@FILE>` or explicit `--force`. `cs get --etag-file
FILE` preserves stdout and saves that read's version separately. Named
resources created by `cs set` need neither flag; the CLI uses the creation
response's version for its initial write. Single-document configs always
have a GET representation (defaults when absent), so read their version
before setting them. HTTP 412 remains CLI exit **2**.

Clients must associate versions with individual edit buffers, not a global
latest-version cache: another agent/tab's new GET must never validate an
older buffer. A conflict must preserve the local edits and stop Save/Run.

## Offline axis replay

| Method | Path | Purpose |
|---|---|---|
| `POST` | `/api/axis-replay` | Analyze captured axis samples and compare matched parameter trials. Stateless, usable without an open project. Accepts normalized JSON samples and returns per-run evidence and comparison results. |

Use `cs api POST /api/axis-replay --from replay.json`. The server analyzes
the request in memory. Source paths are labels carried into the response.
The importer verifies archive hashes and attests PLC events and parameter
readbacks before submission.

### Request schema v1

| Field | Shape |
|---|---|
| `schema_version` | `1` |
| `sampling` | `{cycle_ns, counts_per_revolution, expected_wkc}`. Positive integers. The cycle must divide 20 ms exactly. All runs in a request use this sampling configuration. |
| `runs[]` | `{id, source, evidence, cohort?, profile?, parameter_readback?, samples}`. Run IDs must be unique. |
| `source` | `{path, sha256}`. Capture label and 64-hex-digit digest. |
| `evidence` | `{zero_capture_drops, request_consumed, plc_started?, normal_completion, terminal_reason?}`. The first four fields are booleans. Omit or send `null` for unverified `plc_started`. |
| `samples[]` | `{dc_ns, position_counts, target_counts, following_error_counts, torque_permille, controlword, statusword, error_code, wkc}`. One row per PDO return in capture order. Position and target are unwrapped motor encoder counts in the same coordinate frame, with magnitude at most 2⁵². Torque is in tenths of a percent of rated torque. CiA 402 control and status words are unsigned. |
| `profile` | Single move or a continuous reversal profile as defined below. Supply a profile for normally completed runs. |
| `cohort` | An importer-provided identity for comparable runs. Use the same value only when the axis, load, runtime, and preceding conditions match. |
| `parameter_readback` | Object mapping parameter IDs to their independently read byte arrays. Use stable IDs and byte order across runs. |
| `comparisons[]` | Optional `{id, parameter, max_start_span_counts, max_relative_target_delta_counts, design}`. `design` is `{kind:"pair", reference, candidate}` or `{kind:"aba", before, candidate, after}`, referring to run IDs. Send the A/B/A captures in their measured roles. |

- A single move uses `{kind:"single", command_rpm, steady_slots, settle_ns, encoder_span?}`.
  The sign of `command_rpm` sets direction. Target-position increments identify
  the plateau on the nominal clock. After `settle_ns`, the optional
  `[low, high]` encoder span restricts the evaluation to a complete traversal
  of the specified range.
- Continuous reversal uses `{kind:"reversal", command_rpm, endpoints, ramp_slots,
  steady_slots, decel_slots, hold_slots, legs, steady_tail_slots}`. Supply a
  positive speed, `[low, high]` endpoints, and an even leg count of at least
  two. Legs start from the low endpoint and alternate direction. The
  analyzer anchors the sequence at the recorded disable command and checks
  every target against the declared trapezoid and endpoint holds.

Each request may contain up to 24 MiB, 100,000 samples total, 32 runs,
32 comparisons, and 256 parameter readbacks of up to 1 KiB each per run.
Use separate requests for separate experiments. Invalid schema, oversized
readbacks, duplicate IDs, and unknown comparison references
return HTTP 400.
A body over the byte limit returns HTTP 413. When two replays are already
being processed, a further request returns HTTP 503; retry after a replay finishes.

### Results

- A run has `status`, `reason`, `terminal_reason`, `capture`, and `metrics`.
  `analyzed` requires a consumed request, confirmed PLC start and normal
  completion, and one continuous enable command with matching feedback.
  It includes a two-second startup window, enabled speed/torque peaks,
  and per-leg steady statistics. Feedback speed uses the measured DC time
  over 20 ms or 100 ms of nominal slots. Steady RMS is the population RMS
  after subtracting mean speed. Reversals include overshoot, hold-end
  error, and turnaround torque.
- An excluded run has `metrics:null`. `dc_discontinuity` includes counts of
  discontinuities and missing slots, and the first pair of DC timestamps.
  `pre_enable_abort` requires a consumed request, verified absence of a PLC
  start, and zero enable commands and feedback. Other exclusions cover
  insufficient capture or a missing (zero) DC reference time, WKC mismatch,
  drive fault, incomplete execution,
  and invalid profiles. Counts with magnitude above 2⁵² exclude that run
  with `status: "invalid_profile"` and `metrics:null`; the request still
  returns HTTP 200 so other runs can be evaluated.
- A comparison returns either `result` or `exclusion_reason`. It requires
  analyzed, distinct captures in the same cohort and profile, starts inside
  the declared span, and readbacks differing only for the selected
  parameter. The recorded target intervals must have the same slot count.
  Subtract each capture's target at enable before checking the per-slot
  difference between the candidate and each reference. Metrics use the
  median of each group and direction. An A/B/A comparison reports both
  reference medians, their spread, and the change
  relative to their mean. `assessment` indicates where the candidate falls
  relative to the observed references. These are descriptive comparisons
  scoped to the measured conditions.

See the [axis tuning milestone and roadmap](axis-tuning.md) for acceptance
coverage and the next integration stages.

## Edge axis capture

These routes belong to the edge runtime. Use `cs --server <edge-loopback-url> api`
on the existing monitor connection. Percent-encode a device name that contains
slashes. Capture observes one axis on the existing `scan_sync` EtherCAT DC
session. The capture API never sends a PDO or an SDO.

| Method | Path | Purpose |
|---|---|---|
| GET | `/axis-capture/{device}` | Return `runtime_id`, the current `bus` (or `null`), and the latest capture's progress (or `null`). |
| POST | `/axis-capture/{device}` | Start one bounded capture. Return HTTP 201 and its ID and scope. |
| GET | `/axis-capture/{device}/{id}/samples/{offset}` | Read up to 256 stored exchanges starting at a zero-based offset during or after recording, with capture progress and drop counts. Advance by the returned row count. An empty page is caught up. A replaced capture returns 404. |
| GET | `/axis-capture/{device}/{id}` | Download the frozen raw archive as JSON. |
| POST | `/axis-capture/{device}/{id}/stop` | Stop recording and return its final progress. Repeating the request for the same retained ID returns the same reason. |
| POST | `/axis-capture/{device}/{id}/replay` | Supply independent evidence and download a one-run [V1 request](#offline-axis-replay). |

Start with `{runtime_id, bus_generation, slave, counts_per_revolution,
max_samples, duration_ms}`. Read the runtime and bus identities first.
`slave` is a bus index from `bus.capturable_slaves`. Supply the verified
motor encoder counts per revolution. The cycle period must divide 20 ms
exactly. Both bounds are mandatory: 1–100,000 samples and 1–120,000 ms
from acceptance. Each adapter keeps one recording. A new start replaces
its previous frozen capture, so download the archive before starting again.

The archive records the runtime, bus session generation, slave identity,
configured PDO widths, signedness and byte offsets, encoder scale,
whether the source is simulated, and the final reason. Each row describes an
exchange attempt. TX and RX timestamps are in host monotonic nanoseconds
relative to the start of that bus session. The output ticket is the one
selected by the scan gate, or `null` if the gate selected its zero image.
DC and WKC are reported from the returned exchange when available.
`dc_gap` is the number of missed DC slots between adjacent recorded attempts,
with `0` marking a discontinuity such as a repeat or reversal in the clock.
`null` means the pair is consecutive or its clock evidence is incomplete.
A transport failure, WKC mismatch, non-OP response or missing PDO
cannot provide fresh feedback. A missed recorder lock is counted in
`dropped_samples` and leaves a gap in attempt numbers.

The sample limit, duration limit, explicit stop, or end of the bus session
freezes the record. Only exchanges completed within the recording window
are included. A reconnect creates a new generation and keeps the previous
frozen capture until a new recording is started. Capture IDs in these routes
refer to in-memory records of the current process.

On graceful process shutdown, the runtime first drains the engine. It then
atomically saves any retained archive to
`<state-dir>/axis-capture/last-shutdown.json`, using time left in the existing
shutdown budget. An already frozen archive keeps its original end reason and
JSON bytes. An active capture is finalized with the worker's end reason.
The file is one slot per state directory. A subsequent shutdown with a capture
can replace it, so copy the file to the operation's evidence directory.
A shutdown with no capture leaves it alone. Check its capture ID and scope
against the run receipt before use. This file is diagnostic evidence and is
available even after the process exits. A drain timeout, forced termination or
failed save can leave only an older file or no file.

The export body contains `{run_id, plc, profile?, cohort?, parameter_readback?}`.
`plc` contains `capture_id`, the raw archive's `scope` plus
`request_consumed`, `plc_started` (boolean or null), `normal_completion`,
and optional `terminal_reason`, `scan_count_before` and `scan_count_after`.
Provide an ordered pair if supplying scan counts. `parameter_readback`
contains `{scope, values}`, with byte arrays using the V1 readback format.
For normal completion the exporter requires a consumed request, a confirmed
PLC start, increasing scan counts, a motion profile and a nonempty readback.
Use separately recorded PLC evidence and independent parameter readbacks
from the same runtime and bus generation. The export hashes the exact raw
archive JSON bytes for the V1 source identity. Save the raw GET response
with an HTTP client that preserves the bytes, such as `curl -fsS -o`.
The JSON printed by `cs api` is formatted. Keep the raw archive and
independent evidence with the exported request.

V1 export unwraps signed 32-bit positions using the shortest modular steps.
This assumes the initial target-to-feedback difference and each position
increment fit inside half the encoder word. V1 requires numeric samples,
so missing values are encoded as zero placeholders. Missing clocks,
invalid PDO data, recorder drops and bus-session termination exclude the
run from metrics. An OP exchange with the wrong WKC keeps that counter for
V1 to flag. The raw archive retains the actual quality and end reason.

An unsupported device or evicted capture returns 404. A changed runtime or
generation, unavailable session, active recording on start, or download before
freeze returns 409. Invalid bounds, axis selection or evidence are rejected.
The runtime serves one raw or replay download at a time. A busy download
returns 503. Save the archive before stopping the runtime.

## Health & lifecycle

With `--static-dir` the IDE streams regular files and falls back to
`index.html` for extensionless page routes. Unknown `/api` paths, missing
`/assets` and missing filenames with extensions return 404. Failure to
read the editor shell for a page route returns 500. Both hosts serve
`HEAD`, byte ranges and conditional requests. Outside `/assets/`, the
static file service sets `Cache-Control: no-cache` even on 304 responses.
This lets browsers check the IDE and HMI entry pages against the current
bundle before reusing them. Place regular files inside
the selected asset directory. Named pipes and internal symbolic links
are unsupported.

| Method | Path | Purpose | Notes |
|---|---|---|---|
| `GET` | `/health` | Liveness. Returns `HealthStatus`. `console_dropped` counts diagnostic events dropped by the process console writer. `demo_modbus_addr` is the bound address of this server’s running demo listener, including the assigned port for `127.0.0.1:0`. It is empty when disabled, unavailable or stopped. | Convenience root path |
| `GET` | `/api/health` | Same as `/health` under the `/api` namespace | For agents that scope to `/api` |
| `GET` | `/api/projects` | List discoverable projects. Returns `ProjectListing[]`. | |
| `POST` | `/api/projects` | Create a new project with `CreateProjectRequest`. Windows rejects reserved file names, trailing dots and spaces, and invalid path characters with 400. | Conflicting template files or an existing manifest return `409`. Exact defaults can be reused after an interruption. The manifest is published last. |
| `POST` | `/api/projects/open` | Open an existing project with `OpenProjectRequest { path }`. | The response uses the canonical root. Ordinary Windows paths use Explorer notation. Both open and browse accept the enclosing double quotes from Copy as path on Windows. A conflicting open name or directory returns `409`. |
| `POST` | `/api/projects/close` | Close the selected project. | Also stops its run. Closing the last one persists an empty selection for the next startup. |
| `GET` | `/api/projects/open-list` | Every project the server currently has open + which is the active fallback. Returns `OpenProjectsList`. | Multi-window IDE picker |
| `GET` | `/api/fs/browse?path=` | List the sub-directories of `path` (default projects directory). As for project open, relative paths and `~` start at the server home. A nonempty `IA2_HOME` overrides that home and places projects under `projects/` and settings under `config/`. The portable Windows launcher sets it to `state/` beside the executable. Returns directories for the Open-project folder picker, dotfiles hidden, each flagged `is_project` (has a `project.toml`). Returns `FsListing`. | A browser has no native OS folder dialog |
| `GET` | `/api/project` | Returns `ProjectTree` (applications, devices, edges, iomap, tasks, folder lists). | With no active project, an unscoped request returns 409. An explicit project that is no longer open returns 400. |
| `POST` | `/api/project/migrate-tasks` | One-shot migrate inline-CONFIGURATION blocks in POU files into `tasks.toml`. Idempotent. Returns `MigrationResponse`. | Legacy projects only |
| `POST` | `/api/project/validate` | Compile and statically validate the I/O map without starting devices. Returns `Vec<CheckDiagnostic>` (empty = ok). Recognizes configured EtherCAT gear routes: seven read/write parameters and two read-only feedback channels; unknown names, feedback writes, gear/PDO name collisions on referenced devices, and an Output mapping onto the PDO bytes an in-cycle gear engine writes each scan are errors (collisions previously surfaced only when the device connected; the engine-owned bytes were previously accepted and then silently discarded every cycle). Unreferenced devices still need connect-time validation. | Pre-flight check before Run/Deploy |

Each open project has a unique name and resolved root directory. A root
link is resolved at open time. Reopening the same project refreshes its
manifest. To switch to a copy with the same name, close the original first.
The server rejects a new project with an already open name before creating
files. An in-flight start is cancelled with `409` if the project was reopened
during compilation, even at the same path. There is no lock on edits from
other applications outside IA2.

The IDE validator, scheduled startup and edge preflight use the same
compiled variable layout. An `alarms-validate` error means that the alarm
cannot see the named tag. Use the exact spelling of the numeric or Boolean
snapshot name, including case. The name is bare when unique and
`instance.variable` only for a name repeated across instances. Private FB
cells, strings, dates, unscheduled PROGRAMs and function locals do not
produce alarm inputs. Validation also checks channel direction, mapping
targets and ownership. A variable accepts one input source. One output
may feed distinct channels, but two variables cannot drive one channel.
An isolated PROGRAM can omit other instances in a device-free project.
With devices or bindings present, the IDE refuses an isolated run with
multiple scheduled instances, a different scheduled PROGRAM, or multiple
mapping owners (HTTP 400 before device access). Run the project schedule
with `POST /api/run` and `{}` or use a device-free copy. Validate the
complete schedule for alarms and I/O.

It also lints each **device document against itself** (`device-validate`, all
errors). Two findings, both of which used to pass silently on Modbus, OPC UA
and CANopen (EtherCAT already refused the first at connect): a channel name
declared more than once — every adapter keys its channel table by name, so the
repeat overwrites and the earlier channel stops existing while mappings onto
that name move to the survivor, and `iomap-validate` compounds it by resolving
the same name to the *first* match while the adapter keeps the *last*; and an
OPC UA or CANopen `failsafe` on a channel whose `access` is not `write`, which
the failsafe sweep skips, so a configured safe state can never be applied. The
duplicate-name half is also refused by the adapters themselves at connect,
in addition to the preflight shared with the edge runtime.

A third finding applies to EtherCAT devices on a real NIC only (the simulator
ignores PDI offsets, so a `_sim` or empty `nic` is not checked): a channel whose
`pdi_bit_offset` is 8 or more. The field is the bit position *inside* the byte
at `pdi_byte_offset` (valid `0..=7`); the PDI range check passes a larger value
because that bit exists in a long enough image, and a real-bus accessor then
addresses the wrong byte. The adapter refuses it at connect too, but a device
that fails its connect only retries in the background while the program runs,
so without this the author learns of it from a device that never comes up.
Deploy preflight does not run this lint.

## POUs

A POU is one IEC declaration (PROGRAM / FUNCTION_BLOCK / FUNCTION). A
single `.st` file may declare multiple POUs; the file is the unit on
disk, and the tree (in `/api/project`) shows each declaration as its
own node. The URL identifier in these routes is the **file path** —
slash-separated under `pous/`, no `.st` extension.

Declarations and variables are read with the compiler's parser and are
best-effort listings: a file that does not parse lists none, and it is
still shown in the tree and still readable, so it can be opened and fixed.
The same holds when the compiler itself panics on a source (an internal
compiler bug): the panic is logged at ERROR and that file lists nothing,
while `GET /api/project`, `GET /api/pous/{path}` (its `source` is always
returned), `GET /api/pous/{path}/variables`, `GET /api/project/pous`,
`GET /api/project/variables` and `POST /api/symbols` keep answering. An
empty listing therefore never means "this source is valid": that is what
`POST /api/check` answers (a `compiler-panic` diagnostic in this case), and
`POST /api/project/validate` and `POST /api/run` answer `500` with the
panic text.

| Method | Path | Purpose |
|---|---|---|
| `POST` | `/api/pous` | Create a POU file. Body: `CreatePouRequest { path, type, language }`. `type` is `program` / `function_block` / `function`; `language` is `st` / `ld` / `fbd` / `sfc` (picks the on-disk extension). |
| `POST` | `/api/pous/folders` | Create a folder under `pous/`. Body: `CreateFolderRequest { path }`. |
| `DELETE` | `/api/pous/folders/{path}` | Delete an empty folder. |
| `GET` | `/api/pous/{path}` | Read a POU file. Returns `Pou { path, source, declarations: PouDecl[] }`. `declarations` is empty when the source cannot be parsed; `source` is returned regardless. |
| `PUT` | `/api/pous/{path}` | Write POU source. Body is raw `text/plain`. |
| `DELETE` | `/api/pous/{path}` | Delete a POU file (and every declaration inside it). |
| `GET` | `/api/pous/{path}/variables` | Variables declared in the file. Returns `VariableInfo[]` (`[]` when the source cannot be parsed). |

## Libraries & device catalog

First-class FB libraries (vendored into `pous/lib/<name>/`) and the
read-only device-template catalog used to pre-fill devices from a bus scan.

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/api/hmi` | List `HmiListEntry[] { path, title, level }`. An unreadable screen remains editable by slug with level 0. Listing and project validation admit up to 4,096 paths and 64 MiB of screen files per request. An over-budget collection fails with 413. |
| `POST` | `/api/hmi` | Create an empty screen. Body `{ path, title? }`; returns the fresh `HmiDoc`. Emits SSE `hmi` mutation. |
| `GET` | `/api/hmi/{path}` | Read one screen as `HmiDoc` (slug percent-encoded into one segment, like `/api/pous/{path}`). Trend nodes accept an optional boolean `shared_scale` in PUT and `update_node`. True starts with a common Y axis. Omitted or false retains per-series scaling. |
| `PUT` | `/api/hmi/{path}` | Replace the whole document (`cs set hmi/…`), with optional `If-Match` / `If-None-Match` preconditions described above. No header means a blind overwrite; the IDE canvas, drags included, uses incremental `/ops` instead. Rejects structural errors; returns remaining warnings as `HmiIssue[]`. Emits SSE `hmi` mutation with empty `touched`. |
| `DELETE` | `/api/hmi/{path}` | Delete the screen. Emits SSE `hmi` mutation (`hmi_deleted`). |
| `POST` | `/api/hmi/{path}/ops` | Apply a nonempty `{ ops: HmiOp[] }` batch (`add_node` / `update_node` / `remove_node` / `set_meta`). Requires the screen read's `If-Match` or explicit `*`. Returns `{ touched, issues }` and `X-IA2-Version`. One successful SSE mutation carries the project, screen path and the same `touched` ids. |
| `GET` | `/api/hmi/{path}/check` | Structural validation and warnings for unknown or ambiguous PROGRAM bindings, actions on declared inputs and missing navigation targets. Returns `HmiIssue[]`. |
| `POST` | `/api/hmi/{path}/generate` | Build an editable [signal overview](hmi-design.md#generated-overviews) from PROGRAM instances, I/O metadata and alarms. Command and feedback paths use separate bindings. Declared and mapped inputs remain read-only. Optional `If-Match` guards regeneration against a changed screen (HTTP 412). Body `{ force?, title? }`; 409 if the screen exists and `force` is absent. Returns the generated `HmiDoc`. |
| `GET` | `/api/hmi-symbols` | The built-in symbol catalog (`HmiSymbolInfo[]`: name, bindable keys, props, default size) — an agent's palette reference. |
| `GET` | `/api/library` | Registry libraries and the selected project's import state. Returns `LibrarySummary[]` (name, version, `imported_version`, `imported_files`). With no project open and no selector, returns the registry alone. An explicit unknown project returns 400. |
| `POST` | `/api/library/import` | Commit the selected block files and their version entry together. Body `ImportLibraryRequest { library, blocks?[] }`. Empty `blocks` selects all. Re-import overwrites selected files and preserves the rest. A repeated selector appears in order in the receipt but commits once. Ambiguous registry library names return 409. Returns `ImportLibraryResponse { library, version, imported[] }` after commit. |
| `DELETE` | `/api/library/{name}` | Drop `pous/lib/<name>/` and the project.toml entry. Idempotent. |
| `GET` | `/api/device-catalog` | Validated device templates from `<library-dir>/devices/`. Returns `CatalogEntry[]`. |
| `GET` | `/api/device-catalog/match?vendor_id=&product_id=` | Resolve a discovered slave's identity to a catalog template (pre-fill a device from an EtherCAT scan instead of hand-typing PDI offsets). Returns `CatalogEntry`; 404 when the identity isn't catalogued. |

### HMI edit preconditions

Read the screen, retain its `ETag` with the edit, then send a single strong
`If-Match` to `/ops`. A well-formed nonempty batch without `If-Match`
gets **428 Precondition Required**, including a request with only
`If-None-Match`. A stale or weak tag gets **412 Precondition Failed**.
Malformed tags, lists and duplicate `If-Match` fields get **400**.
`If-Match: *` explicitly checks only that the screen exists. An additional
`If-None-Match` is still evaluated. Clients that previously omitted the
version must upgrade their request.

Within one server process, HMI ops and PUT use the same project lock for
version comparison and persistence. One or more invalid operations reject
the entire batch with **400**. If the operations produce structural errors,
the entire batch gets **422**. Precondition, operation and structural
validation failures leave the file and mutation stream unchanged. A
successful response carries the saved document's
`X-IA2-Version`. A lost response or post-save error can leave the outcome
uncertain. Read the screen before retrying.

The version represents the entire screen's file bytes, including existence.
Successful no-op writes and delete/recreate cycles that restore identical
bytes can reuse a version. Unconditional PUT, DELETE and forced generation
retain their own rules. Their content changes invalidate earlier ops tokens.
An HMI batch applies to the same bytes used for the version comparison.
The [shared document rules](#document-versions-and-concurrent-edits)
apply to concurrent editors and recovery. There is no post-save readback.

Library import publishes the existing project mutation after commit.
Import and removal return 409 for aliases on the project filesystem or
when a required replacement cannot preserve file access permissions.
A failure before commit rolls back the selected files and version entry.
If rollback needs intervention or the commit result cannot be confirmed,
the API returns 503 with a recovery or commit message. Library state reads
also return 503 while the selected project is busy or blocked on recovery.
A committed import can return success while removal of its recovery files
is pending. After losing an import response, reopen or read the project to
determine the imported version and contents before deciding whether to retry.
[Library import recovery](library-import.md)

## Devices

Modbus channel `access` is `read` or `write` (default `write` for existing
configs). `read` blocks both normal writes and failsafe zeroing, including
holding registers used for measurements. `input_register` and
`discrete_input` are always read-only regardless of `access`. Mark input-only
holding registers/coils explicitly `read`; register kind alone is not permission.

Use a tagged `transport` object. Legacy top-level TCP `host` and `port`
are accepted together only when `transport` is absent. TCP port, poll
interval, explicit timeout, RTU baud rate and `unhealthy_after_failures`
must be positive. The effective poll interval has a floor of 5 ms for
TCP and 10 ms for RTU. A positive `output_refresh_ms` periodically
clears output deduplication. The next scan must still submit a valid
command. A delayed scan or a busy connection can shift the actual write.
Zero disables periodic refresh. To require a minimum pause between
requests, set `inter_frame_delay_ms`. Use `slave_id` 1–247 for RTU
and gateways. Direct TCP also accepts 0 and 255.
The RTU driver waits at least 3.5 character times through 19,200 baud and
1.75 ms above that, or a longer `inter_frame_delay_ms` when configured.
Each RTU device needs its own serial port. Project validation treats
`COM21`, `com21`, `\\.\COM21` and `\\?\COM21` as the same port even when
editing on another OS. On Windows the driver gets the bare `COM21` name.
Unix paths retain their case.
The IDE can save a Linux target's `transport.rs485` setting on Windows.
A Windows host refuses to open a local port with this setting. A probe
returns `ok: false` with the reason. Omit the setting for an adapter
that handles direction automatically.

Channel offsets are zero-based. A 32-bit value occupies two consecutive
registers. The last offset must fit in 0–65535. Readback aliases may
overlap outputs. Two configured writers on the same device cannot own
overlapping bits, even in an unused channel. A register bit requires a
16-bit register and a bit number in 0–15. Use finite, non-zero spans for
both sides of a numeric scale. Descending spans are supported. Deadbands
are finite and non-negative. Bit channels accept only a zero deadband
and no scale. Configure a stop value only on writable channels.

For a read-only Modbus probe, use an empty body or `{}` for configured
channels. An empty configuration reads holding register 0. An explicit
range requires both `kind` and `address`. The default count is 1, the
maximum is 125 registers or 2000 bits. A partial range, zero count or
overflow returns 400. Malformed JSON, unknown fields, nulls and fields
of the wrong type return 422. A mismatched `If-Match` returns 412 before
connecting. RTU probes return 409 during a local run, device teardown or
another serial operation holding the run gate. A 200 response can still
report `ok: false`. Check `error` and per-channel results. The total
probe budget is 15 s, including connection and read retries.
`decoded` is display text. Floating-point readings may use scientific
notation to preserve small values. Use `raw_hex` for the exact wire words.

For Modbus TCP, DNS and connection attempts share one `timeout_ms` budget.
If a name resolves to both IPv6 and IPv4, the other family can connect
while the preferred one is still pending. Only one connection carries
Modbus requests. IPv4-mapped IPv6 addresses use IPv4 sockets.

| Method | Path | Purpose |
|---|---|---|
| `POST` | `/api/devices` | Create a device. Body: `CreateDeviceRequest { name, protocol }`. |
| `POST` | `/api/devices/folders` | Create a folder under `devices/`. |
| `DELETE` | `/api/devices/folders/{path}` | Delete an empty folder. |
| `GET` | `/api/devices/{name}` | Read a device. Returns `Device`. |
| `PUT` | `/api/devices/{name}` | Update full device config. Body: `Device`. |
| `DELETE` | `/api/devices/{name}` | Delete. |
| `GET` | `/api/devices/{name}/describe` | Deterministic per-device agent reference file (ADR-0002), derived from project truth — no timestamps, identical state → identical output. Returns `DeviceDescription { device, protocol, config, bindings, alarms, write_mode, write_rules }`: the device config as JSON with every credential-bearing key (case-insensitive pattern set: `password`, `passwd`, `secret`, `token`, `api_key`/`apikey`, `credential`, `private_key`) redacted to `***`, the iomap bindings onto this device sorted by variable (with their `unit`/`min`/`max`/`description` metadata), the alarm definitions reading those variables, and the project's write mode plus the governance rules naming them. CLI: `cs get devices/<n>/describe`. |
| `POST` | `/api/devices/{name}/esi-assemble` | Assemble a modular EtherCAT coupler's channels from its ESI file + the modules it reports. Body: `EsiAssembleRequest { detected: u32[] }` (module idents in slot order). Requires the device to be EtherCAT with `bringup = esi_modular`; the assembled channels **replace** the device's channel list. Returns the updated `Device`. |
| `POST` | `/api/devices/{name}/opcua-browse` | Live-browse one level of an OPC UA device's address space using its own endpoint/auth config. Body: `OpcuaBrowseRequest { node_id? }` (omitted = ObjectsFolder). Returns `OpcuaBrowseNode[]` — NodeId, display name, node class, and for Variables the UA data type plus the channel `data_type` that fits. Backs the editor's NodeId picker; CLI: `cs api POST /api/devices/<n>/opcua-browse`. |
| `POST` | `/api/devices/{name}/modbus-probe` | Read the saved device using the rules above. Returns `ModbusProbeApiResponse { ok, rtt_ms, error?, channels }` with raw hex, decoded values and alternative word orders. Configured reads use the runtime span plan and keep configuration order. |

`describe` returns an error if an existing iomap, alarms, or governance
configuration cannot be read or parsed; it never substitutes empty data
or cached governance. Absent optional iomap/alarms files still mean none.

## Edges (deploy targets)

The SSH proxy preserves the HTTP status and UTF-8 body of edge reads
and control commands, including error whitespace and JSON number spelling.
A non-UTF-8 reply, an invalid status marker, invalid success JSON or an
oversized stream is a transport error (500). Limits are 32 MiB per GET,
1 MiB per command response and 128 KiB for SSH diagnostics. The IDE
allows eight reads and eight commands concurrently, including responses
still in the HTTP transport. An exhausted group returns 429. The probe
route instead reports `reachable:false` and the reason. A transport error
after a mutation leaves its outcome unknown. Read the state before
considering another command.

`POST /attach` and `POST /deploy` under `/api/edges/{name}` accept the
edge document's `If-Match` condition. The IDE sends the version that
the user opened or saved. A stale version returns 412 before starting
SSH. Deployment also checks that the chosen configuration matches
the file in the private snapshot and the live file at the end of
preflight. This applies even if a caller omits `If-Match`. A mismatch
returns 412 without uploading. The check describes the chosen target
at preflight, not a lock on later changes during an upload.

The installer requires the producer's transfer trailer, then serializes
version selection, restart and rollback for the install directory. An
incomplete stream or concurrent publication fails before this request
changes `current`. With systemd the installer requires an inactive
unit with no pending job before switching. This check includes enabled
units after a successful stop command. A failed service keeps the old
selection. See [deployment limits and recovery](edge-deploy.md#in-the-ide).

| Method | Path | Purpose |
|---|---|---|
| `POST` | `/api/edges` | Create an edge. Body: `CreateEdgeRequest { name, host }`. |
| `POST` | `/api/edges/folders` | Create a folder under `edges/`. |
| `DELETE` | `/api/edges/folders/{path}` | Delete an empty folder. |
| `GET` | `/api/edges/{name}` | Read an edge. Returns `Edge`. |
| `PUT` | `/api/edges/{name}` | Update an edge. Body: `Edge`. |
| `DELETE` | `/api/edges/{name}` | Delete. Cancels pending and open tunnels for this edge. |
| `GET` | `/api/edges/{name}/probe` | SSH+curl the edge's runtime `/health`. Returns `EdgeProbe { reachable, scan_count, uptime_secs, runtime_version, fieldbus_healthy, unhealthy_devices, watchdog_tripped, latch_reason, failsafe_status, fault, snapshot_tap, supervision, error }`. `reachable` only means the runtime answered — check `fieldbus_healthy` for aggregate adapter health and `unhealthy_devices` for affected names. `fieldbus_healthy` is `null` when unreachable or when the edge runs a build predating per-device health. `watchdog_tripped: true` means the edge latched its outputs off — after losing the scan deadline, or because the project's alarm-supervision policy asked for it; `latch_reason` says which (`null` when not latched or when the edge predates the field) — it can stay reachable and fieldbus-healthy while normal output publication is inhibited, so a health gate must read this too. `fault` carries why the edge's program stopped (a VM trap, say): such an edge is reachable while running nothing, so a gate must read it as well. It is `null` while the program runs, when unreachable, or when the edge's `/health` predates the field (its `/status` still reports `fault`). `supervision` is the edge's own `/health` object (the policy it is enforcing; `null` when unreachable or when the runtime predates it). `snapshot_tap` (`{ running, faults, last_fault, stalled_for_ms, last_fault_age_ms }`, the edge's own `/health` object) says whether the edge's history, process alarms and `scan_count` are still being fed from its scan loop: an edge whose feeding task has ended is reachable, fieldbus-healthy and running its program while it records no history and evaluates no alarms, so a gate must read this too. `running: false` is the persistent state; a `faults` count that climbs between two probes means it is failing now. It is `null` when unreachable or when the edge's `/health` predates the field. |
| `GET` | `/api/edges/{name}/logs?tail=N` | Read the edge runtime's in-memory log over SSH (`tail` clamped to 2000, default 200). Returns `{lines,dropped}`. |
| `GET` | `/api/edges/{name}/discover` | Per-device connect status + discovered EtherCAT topology from the edge, so PDO maps can be authored against the real bus. Returns JSON. |
| `GET` | `/api/edges/{name}/system` | Edge interfaces / serial ports / arch — for authoring device configs against real edge facts. Returns JSON. |
| `GET` | `/api/edges/{name}/timing` | Proxy [per-instance timing](#scan-timing-by-instance) from `GET /timing`. Forward a valid optional `X-IA2-Run-Id` and preserve the edge response status. |
| `GET` | `/api/edges/{name}/history` | Proxy the active edge history with the same query fields as `/api/runtime/history`. |
| `GET` | `/api/edges/{name}/history/previous` | Proxy `/history/previous`. A supplied `X-IA2-Run-Id` guards the current edge run. Match the returned `run_id` to the recording you need. |
| `GET` | `/api/edges/{name}/status` | Proxy the edge runtime's [status view](#edge-status-views), including `?view=panel`. Preserve non-success HTTP status and body. An older edge may return the full object for either view. |
| `GET` | `/api/edges/{name}/audit` | Proxy the edge runtime's `/audit` write ring (who claimed to write what: self-declared origin, op, requested/applied values, outcome — see the edge table below). Backs `cs get edges/<n>/audit`. Returns JSON. |
| `POST` | `/api/edges/{name}/runtime/{op}` | Proxy an online-debug op to the *deployed* edge runtime over ssh. `op` ∈ {`pause`,`resume`,`step`,`write`,`force`,`unforce`}; body forwarded as the remote payload (e.g. `{cycles}` for step, `{name,value}` for write/force). The edge's own answer passes through with its original status and body verbatim — a governance denial on the edge is a 403 here too, a stopped runtime a 409; only ssh/transport faults are this server's own 500s. |
| `POST` | `/api/edges/{name}/runtime/alarms/{id}/ack` | Proxy an alarm acknowledgement (`POST /alarms/{id}/ack`) to the *deployed* edge runtime over ssh, passing status and body through verbatim. |
| `POST` | `/api/edges/{name}/deploy` | Freeze regular project files into a private temporary snapshot, run `load_edge_project` on that copy (governance, tasks, devices/iomap, shared-globals rule, compile), and upload the same copy. Symlinks and special files are refused before upload. Any preparation/preflight refusal returns `ok:false`, `version:""`, `health:null` and a reason, without touching the edge. The preflight uses the server compiler. A carried-forward edge binary may differ. A configured `IA2_RUNTIME_BIN` must supply a readable executable ELF. A binary is copied under a fixed name. After SSH transfer the installer checks native ELF class, byte order and machine against the target shell before stopping the service or switching the link. When systemd is running, a disabled unit must be inactive with no pending job to stage a selection. For an enabled system unit, stop before switching. A stop refusal fails before activation. Restart only the system unit. On restart failure, stop its pending retries before restoring the prior link. A failed cancellation removes the newly selected link while keeping both versions for inspection. An externally changed link is left alone. See [edge recovery](edge-deploy.md#rollback). Observe `/status?view=panel` within a hard 30 s deadline including reads and polling. Only observations of the installed `deployment_version` count. A persistent mismatch or missing version yields `unknown`. `running` requires continuous mode and advancing positive scan counts across consecutive reads, without a counter/uptime reset or changed `runtime_id`; unchanged counters are waited for (long-cycle tasks). New runtimes expose a stable per-process `runtime_id`; older ones fall back to counter/uptime evidence, which cannot exclude every fast restart. Returns `DeployReport { ok, version, log, warning, health }`; `health` is `{ state: running \| faulted \| not_running \| unmonitored \| unprotected \| unknown \| not_checked, detail, unhealthy_devices }`, or null before a restart. `unprotected` means the alarm-supervision policy the project declares (`alarms.toml` `[supervision]`) is not the one the edge's runtime reports it is enforcing — most often a runtime built before the setting, which ignores it (a deploy that ships no binary keeps the edge's own); the deploy fails (`ok:false`) because the declared protection does not exist, even though the program runs. A missing runtime policy is accepted for `report` (the project default); if the runtime reports a policy, its mode must match, and `safe_state` also requires the declared grace period. `unmonitored` means the runtime's snapshot task (the one feeding history, process alarms and the `scan_count` this check reads) has stopped, or its `snapshot_tap.faults` rose between two reads: nothing is recorded, no alarm can be raised, and the program's progress cannot be confirmed, so the deploy fails (`ok:false`) and the version stays current, with no rollback. A fault count that is steady does not fail the deploy but is named in `detail`. Fault/watchdog = `faulted`; paused/step = `not_running`; deadline, no confirmed progress, unavailable/missing status = `unknown` (not proof of a stopped or safe plant). These three fail with `ok:false`. No automatic rollback or restart of the previous program; inspect runtime and plant state before manual recovery. `not_checked` (no restart / install_dir drift) retains `ok:true` for file installation, but UI shows operation unconfirmed. Down devices on a running program remain a warning. |
| `POST` | `/api/edges/{name}/attach` | Open a new `ssh -N -L` tunnel. Returns `{ local_port, attachment_id }`. Superseded handshakes return 409. |
| `POST` | `/api/edges/{name}/detach` | Cancel pending or live attachment. Optional `?attachment_id=<id>` prevents a late caller from closing a replacement (409). Already absent is a success. |
| `GET` | `/api/edges/{name}/attachment` | Returns `{ attached, local_port, attachment_id }`. Both fields after `attached` are null until the forwarder accepts connections. |

## IO Mapping

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/api/iomap` | Read iomap.toml. Returns `IoMap`. |
| `PUT` | `/api/iomap` | Replace iomap.toml. Body: `IoMap`. |

## Tasks (project-level scheduling)

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/api/tasks` | Read tasks.toml. Returns `Tasks { tasks: [], programs: [] }`. |
| `PUT` | `/api/tasks` | Replace tasks.toml. Body: `Tasks`. |

## Northbound (edge → platform publishing)

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/api/northbound` | Read the edge's northbound (MQTT → supOS/Tier0) publishing config. Returns `NorthboundConfig`. |
| `PUT` | `/api/northbound` | Replace the northbound config. Body: `NorthboundConfig`. |

## Compile, run, observe

[ADR-0003](adr/0003-native-engine.md) describes the native compiler, input
limits and scheduling model. The IDE coalesces no edits across files.
`/api/check` reads saved sources on each request. Its 64 successful
results are keyed by language, path, buffer bytes and ordered sibling
contents. For an ST edit in the same context, the checker can skip
unchanged declarations after verifying the declaration boundaries,
bindings and resource limits. It never caches an error. Pass the
extensionless `path` to replace the corresponding file in memory.

The ST, LD, FBD and SFC editors wait 150 ms after the latest change
before calling `/api/check`. Each response belongs to one project,
project refresh, path, language and buffer revision. A new revision
hides old markers immediately and cancels outstanding client reads.
A failed request shows **Check unavailable**. **Retry check** requests
diagnostics for the visible buffer without saving or starting a program.
Canceling a read does not guarantee that compilation has stopped.

An editor check uses the open project's declaration context. Malformed
sibling files may be omitted from that context. Check the whole schedule
with `/api/project/validate`. Validation does not touch devices.


Each instance invocation shares a budget with its callees. The ceilings
are 10,000,000 work units and one second of monotonic time, shortened by
an explicit watchdog. The diagnostic retains the word `opcodes` for
compatibility. Each instruction costs at least one unit. A block move
costs one per word. [Text operations](adr/0003-native-engine.md) also
charge by length. Clock and Stop checks occur every 256 units and at
completion, with checks around a bulk operation crossing that boundary.
Individual instructions cannot be preempted. These limits give no
hard real-time guarantee.
Exhaustion terminates the run, attempts device failsafe/shutdown, and reports
`VM execution budget exceeded in <instance>: instruction limit (10000000
opcodes per scan)` (or `time limit (<n> ms per scan)`) in `last_error` plus
SSE `error`/`stopped`.
Partial scan outputs/snapshots and final RETAIN writes are suppressed.
`POST /api/stop` takes effect at the next scan boundary: the scan in flight
completes before attempting a final RETAIN checkpoint. Check `final_save` for its outcome. Only a scan still
running 250 ms after the VM first observes the stop request is discarded as hung (no fault, no
final RETAIN write).
This is distinct from the five-overrun latch, which keeps computing.
The IDE releases a faulted run's handle, so read `last_error` rather than
expecting its `watchdog_tripped` flag to remain available after termination.
`POST /api/stop` is still a request, not proof that physical outputs are safe.
A run that faulted, or was stopped, has left the program slot while its scan thread
is still driving outputs safe and shutting devices down; `POST /api/run` waits for
that (up to 10 s, then `409`) instead of starting over it.


#### VM fault locations

A terminal VM trap or execution budget can add `fault_trace` to the
selected project's `GET /api/runtime/status`, edge `GET /status` and
a virtual simulation report. Keep checking `last_error` (edge and virtual
`fault`) for the message. Startup, device and other host errors can have
no stack. IDE status retains the trace with its run ID until replacement
or close. Virtual reports never replace it.

Reopening Monitor after a fault can recover the last published scan.
Read the stopped project's cached `/api/runtime/snapshot` without a run
header and check its `run_id` against the status carrying the trace.
A replacement or a fault before the first publication can leave no
matching frame. This is a read-only observation, never live HMI data.
The global `last_error` can belong to another project. Check
`teardown.project` before attributing it to the selected program.

`kind` names the trap, `InstructionLimit` or `TimeLimit`. `task` and
`instance` identify the scheduled PROGRAM. `invocation` counts attempts
of that instance from one. `timestamp_us` is the time supplied to that
invocation on its own clock. The interrupted invocation has no output
snapshot. For a budget, the top location is the VM's last execution or
interruption point and can be a group of operations.

For a failed array index, MUX selector, integer subrange or FOR range
check, `range` gives the rejected `value` and inclusive `low` and `high`
as decimal strings. For example `{"value":"4","low":"1","high":"3"}`
identifies the subscript rejected in `native_faults/scenarios/bounds.toml`.
An overflowing loop reports the attempted next counter, even when it
would require a 65th bit. This field is absent for unrelated failures.

For a trapped division, remainder, power, scalar conversion or zero FOR
step, optional `operation` displays the evaluated operands of that
instruction. For example `DINT#120 / DINT#0` can explain a fault even
when the last published sample has a nonzero divisor. This diagnostic
uses the VM types after promotion and can include non-finite values.
Use `kind` for programmatic decisions. The text is neither a source
expression to execute nor a new sample.

`frames` starts at the interruption and proceeds out through the call
sites. Each frame carries `path` (POU slug), `pou` (declaration),
`language`, `line` and `column` (one-based UTF-16 coordinates).
For LD, FBD and SFC those coordinates are in generated ST. Prefer
`ld_location`, `fbd_location` or `sfc_location` for the authored element
when present. `version` is the quoted ETag of the authored POU at
compilation. Compare with `GET /api/pous/{path}` and the editor's buffer
before navigating. Missing versions cannot establish a source match.

#### Stop receipts

`GET /api/runtime/status` includes `teardown` when the global run has
left the live slot. Match the returned `run_id` and `teardown.project`.
A guarded status request can still inspect its own stopped run.
The report survives until another run is registered or the owning
project closes.

* `pending: true` means the scanner or device cleanup can still be active.
  Both `failsafe_status` and `error` are null until cleanup completes.
* `watchdog_tripped` and `latch_reason` describe the retired run's output
  inhibition and its first cause. They are sampled again after the last
  scan and device cleanup. Wait for `pending: false` to read the final
  result. The corresponding top-level fields describe only the live slot.
* Optional `timer` carries the retired run's timer readings, including
  the frozen `watchdog` window when deadline misses triggered inhibition.
  Read it again after `pending` clears.
* `failsafe_status` has the [live report's shape](#output-inhibition-and-device-acknowledgement)
  for the final adapter pass. It can be null when there was no attempt.
* `error` includes failed device cleanup and a final RETAIN checkpoint
  that failed, timed out or lacked directory sync confirmation.
  It is null when no cleanup error was reported. A deliberately
  skipped checkpoint is visible in `persistence.final_save`.
  A failure also updates `last_error` and publishes SSE `error`. A prior
  scan fault remains in `last_error`.

During simulation an unexpected latch fails the scenario even if every
variable assertion passed. An explicit `expect_watchdog` for the tripped
state can acknowledge it. An expected terminal fault also accounts for a
latch when that same fault caused it.

Use the RETAIN result for checkpoint completion. A successful device call
is limited to the adapter's acknowledgement. See [shutdown and failsafe
evidence](edge-deploy.md#shutdown-and-failsafe-evidence).

When a replacement retires the current run, SSE publishes `stopped`
immediately, even if the client disconnects during handover. If the OS
refuses the scan thread, `POST /api/run` returns 503 without registering
a successor. A 200 acknowledges registration only. The registered thread
still has to admit RETAIN, connect devices and start snapshot delivery.
Check `running`, `last_error`, scan progress and device health for the
returned `run_id`. A failure after registration produces an error event
and a stopped run.

The IDE server has one local program slot. `GET /api/runtime/status` exposes
`project` for the requested configuration and `running_project` for the current
slot owner (omitted when stopped). Mode, health, forces and counters describe
the global slot. Compare the owner before displaying live values.

With an explicit `X-IA2-Project`, a different owner returns `409` on variable
writes, force operations, mode changes, injected stalls, live SDO reads,
snapshots, history, alarms, their journal and acknowledgements. Omitting the
header preserves single-controller access. Stop retains the last snapshot,
history and alarms under their original owner. A new run clears the snapshot
and rebuilds alarms. Switching owners also clears history. Closing a different
project leaves these caches intact.

`POST /api/stop` is global. It cancels prior starts still compiling or waiting
for device teardown, even when the program slot is empty. Such a start returns
`409` and requires a new explicit Run command. A Stop response does not confirm
a physical output state.

`last_scan_us` and `max_scan_us` measure the most recent and longest
active scheduler round. One round may run multiple due PROGRAMs. The
duration includes I/O dispatch, logic and sample handoff and excludes
the preceding command drain, clock wait and sleep. `snapshot_dropped`
counts frames that could not be queued for rendering. A slow individual
SSE subscriber can skip additional frames.

A complete `VarSnapshot` includes `instances`, an ordered array of
`{instance, count}` entries. Each owns the next `count` elements of
`vars`, starting at offset zero. The counts sum to `vars.length` and may
include zero. This identifies the owner of a unique name even when the
row omits its prefix. The layout is immutable for one `run_id`. Older
hosts omit it. A bare row on those hosts cannot prove instance ownership.

Each `VarValue` carries `name`, `type_name`, IEC display `value` and the
raw unsigned `bits` word. REAL uses its low 32 bits and LREAL all 64.
Text and aggregate values have no public data address. On native hosts
`numeric` is a finite chart value or null. BOOL is 0/1, TIME is in ms
and LTIME in ns. Non-numeric types and integers outside ±(2^53−1) have
no safe chart value. Preserve the displayed integer text for those tags.
JSON clients with IEEE-754 numbers must not decode a rounded `bits` word.
Both signs of zero compare equal. The raw word retains their sign.
New NaNs from [ST arithmetic](adr/0003-native-engine.md) have a fixed
representation. A direct copy can preserve other NaN payloads.
Check `input.stale` independently of the value.

`access` is `read_only` for constants, opaque, restricted and
operation-reserved slots. `force_only` permits debug override but has
no matching write rule. `write` allows an ordinary write subject to
bounds, runtime state and actual transport status. Older hosts omit
`numeric` and `access`. These are descriptions of a particular run.
The runtime checks each command again.

Each accepted local start returns a `run_id`. The same opaque identifier
appears on `/api/runtime/status` for the live or last stopped run (null
before any start or once the owning project closes). The status field
describes the global runtime, even when another project's metadata was
requested. It matches the owner's `retain.run_id` for ephemeral runs too.

For observations or commands that depend on that run, send
`X-IA2-Run-Id: <run_id>`. It is a concurrency check, not authentication.
An explicit `X-IA2-Project` must also match. A malformed or duplicate run
header gets 400. A replaced or unavailable run gets 409. The guard covers
local `status`, `snapshot`, `history`, `alarms` (including journal and ack),
`variables`, `forces`, `pause`, `resume`, `step`, `sdo`, `inject-scan-stall`
and `POST /api/stop`. The two remote control routes listed below forward
the edge's own run identifier. Older servers may ignore these headers.

Guarded status can inspect a terminal error. Other guarded observations
require a live run. Without a guard, cached telemetry remains readable
after Stop. A guarded Stop succeeds harmlessly for the matching stopped
run. It leaves pending starts alone. A plain Stop remains global and
cancels pending starts.

During IDE server shutdown, SIGINT (also SIGTERM on Unix) prevents new
runs and cancels starts still compiling or waiting for the previous run.
The server requests Stop before waiting for HTTP connections. It closes
SSE streams, allows up to one second for HTTP and waits concurrently for up
to seven seconds for program teardown, including late reconnect cleanup.
A timeout, device cleanup error or unconfirmed final RETAIN attempt in
a run still owned at shutdown causes a nonzero exit. Verify the final
RETAIN checkpoint and individual device results separately.

Each server and standalone edge `VarSnapshot` carries its own `run_id`.
Use that ID for actions derived from the frame, even when a newer status
has arrived. On the standalone edge the same ID appears on `/status`.
All direct edge API requests can supply `X-IA2-Run-Id`. A mismatch
returns 409 and a malformed header returns 400 before payload decoding
or write auditing. Do not substitute an operation's `runtime_id`.
The IDE validates and forwards this header on
`POST /api/edges/{name}/runtime/{op}` and
`POST /api/edges/{name}/runtime/alarms/{id}/ack`. Read the **edge** ID
from `GET /api/edges/{name}/status`. The IDE's local run has its own ID.
On matching builds `cs runtime write` and `force` with `--edge` require
a snapshot for the current edge run. The Debug tab disables controls on
legacy status responses without an ID. A legacy proxy may drop the header.
Use matched versions when relying on this precondition.

On the server and edge, `VarSnapshot.sequence` counts capture attempts
from 1 per run, even while paused. If the publishing queue is full,
`snapshot_dropped` increases and the skipped sequence is never reused. A successful write returns
`sample_after`. Only a frame in that run with `sequence > sample_after`
was sampled after the command. Values may already have been overwritten
by another command, a device read or the running program. A sample does
not confirm delivery to a device.

On the IDE server, `GET /api/runtime/snapshot?after=N&wait_ms=M` with
`X-IA2-Run-Id` returns the newest frame with `sequence > N` or `null`
at timeout. `after` is an unsigned sequence (0 for the first frame).
`wait_ms` defaults to zero and accepts 0 through 5000. A positive wait
without `after` or any sequence query without the run header gets 400.
Up to 128 requests can wait at once. Excess waits receive 429. Stop,
fault and replacement wake pending readers and return 409.

Add `&next=true` to read the **oldest retained** frame with `sequence > N`.
This option requires `after` and the run header. A shared window keeps
one to eight samples according to the run's variable layout. A single
sample can be the entire window for a large project. A response with
`sequence > N + 1` means a gap, whether a frame was evicted or never
published. There is no interpolation. To check a continuous series,
start with the latest sample and use each returned sequence as the next
`after` value. Reject any gap. Changing runs clears the window.

Readers of the same sample share its encoded bytes. The IDE and edge
each admit four concurrent snapshot encodings and up to 256 MiB of
snapshot buffer reservations in total, including data still held by
the HTTP transport. A sample that cannot be encoded returns 503 from
`/api/runtime/snapshot` or edge `/status` and ends affected SSE streams.
Reconnect, check `run_id` and start a new observation window. Edge
`/health` remains independent of snapshot encoding. Edge `/status`
reads the mode, forces and faults separately on each request. Its
`scan_count` identifies `last_snapshot`, which can predate these fields.

The two hosts also share immutable RETAIN policy and recovery sections
between responses. Each host reserves at most 128 MiB of independent
encoding buffers for live status and RETAIN reads, including edge `/health`.
Exhaustion returns 429. This limit is separate from the snapshot pool
and from the edge panel view. The caller should release any stalled reads.

#### Scan timing by instance

Use `GET /api/runtime/timing` on the IDE or `GET /timing` on the edge.
Both return `{run_id, window: 1024, instances}`. Select a run with
`X-IA2-Run-Id`. The IDE requires a registered program and returns 409
if it has none or the selected project or run does not match.
A read already in progress keeps the identity of the original run.
Check that identity before combining readings.

Rows follow program declaration order. Each has `instance`, `task`,
`period_ms`, `priority`, `completed`, `deadline_misses`, `duration_ns`
and `start_delay_ns`. Each instance has its own completion count.
The two counters cover the run so far. Distributions cover the most
recent 1,024 completed invocations of that instance, including debug
steps. They are `null` without observations. Otherwise they contain
`count`, `last`, `min`, `p50`, `p95`, `p99` and `max`. Percentiles
use the nearest rank, rounded up. Units are nanoseconds. The clock's
actual precision depends on the host.

- `duration_ns` spans input acquisition, forces, logic and output staging
  or publication. It excludes the shared synchronized cycle commit,
  snapshot capture and sleeping. An aborted VM invocation adds no sample.
- `start_delay_ns` measures time from a scheduled release to input
  acquisition. It includes time spent waiting for earlier instances.
  Externally synchronized dispatches have no timer delay or timer miss.
- A timer invocation counts as one miss if it finishes at or after its
  next deadline. All instances assigned to one task use the same release.
  After a miss its next release is one period after the last instance
  finishes. Misses and watchdog streaks are counted per instance.
  These counters do not estimate how many periods elapsed while blocked.

The reader copies each window independently. A timing request can observe
a partially executed round. Snapshots and RETAIN capture run between
rounds. Sorting and JSON encoding
run off the scan thread. Four timing responses can be in flight per
process. A fifth returns 429. If a window changes during all four copy
attempts the read returns 503. Retry the read and check the run ID.

#### Edge status views

Both views include `deployment_version`, the version directory name of
the opened `versions/<id>/project`, or `null` for an unversioned project.
It remains fixed when `current` switches. `version` identifies the runtime
software, `runtime_id` identifies this process and `run_id` binds writes to
a program run. The directory name does not authenticate the files or
detect later edits in place.

`GET /status` and `GET /status?view=full` return the complete debug object.
`GET /status?view=panel` omits `last_snapshot` and `forces` and includes
only `attention` in `retain`. Omission says nothing about active forces
or stored values. All remaining fields have their usual meaning, including
`run_id`, `scan_count`, `alarms_standing`, device health, fault, output
latch, supervision and snapshot-tap status. Check tap health before using
the count. This view remains available if the snapshot encoder is busy.
Unknown or repeated `view` values return 400. The IDE proxy forwards the
selected view through `/api/edges/{name}/status`.

#### Incremental event streams

`GET /api/events` on the IDE server and `GET /events` on the edge
default to complete samples. Add `?delta=true` to opt in to incremental
delivery. REST responses that include a sample always carry the complete image. The IDE uses
`{project, type:"snapshot_delta", data:SnapshotDelta}`. The edge sends
the same `SnapshotDelta` directly. Its `base_sequence` distinguishes
it from a complete `VarSnapshot` with `vars`.

The first sample of a connection and the first sample of a new run
are complete. A gap in publication, a lagging subscriber, more than
half the rows changing, or a sequence of 1 modulo 300 also forces a
complete sample. Sequence numbers are scoped to the run. A client can
receive a complete frame at any time, including from a legacy server.

For a delta, match the project (if present), `run_id`, `base_sequence`
and `count` to the last accepted sample's project, run, sequence and
number of rows. Require `sequence == base_sequence + 1`. Each entry of
`changes` is `[zero_based_index, VarValue]` in strictly increasing index
order. Replace the entire row at that index. A change in input quality
is sent even when the numeric value is unchanged. Always replace
`scan_count`, `timestamp_us`, `sequence` and `device_health` with the
new values. Keep `instances` from the complete sample. Empty `changes` is valid. A paused scan can still send
samples. Verify scan progress before relying on a reading for an action.

On an incompatible frame, discard the base and reconnect for a full
sample. There is no event replay. The IDE and standalone panel clear
the live reading and request full frames if reconstruction fails.

#### Compression of live samples

The IDE's `GET /api/events` and `GET /api/runtime/snapshot`, and the edge's
`GET /events` and `GET /status`, negotiate gzip. With no `Accept-Encoding`
field the response is uncompressed. Send `Accept-Encoding: gzip` to allow
compression or `Accept-Encoding: identity` to disable it. The server
honors quality weights, including zero, and returns 406 if neither coding
is acceptable. Successful responses include `Vary: Accept-Encoding`.
Read `Content-Encoding` on each response. Small JSON replies and replies
under compression pressure may use identity when allowed. The panel
status view stays compact. The SSH status proxy does not negotiate gzip.

An SSE response uses one continuous member when compressed. A streaming
decoder can deliver each event without waiting for EOF. An orderly end
includes a checksum. Decode before parsing lines or applying indexed
updates. JSON fields, run guards and gap recovery are unchanged. Standard
browser EventSource and fetch clients handle content decoding directly.

#### Timing measurements

Local runtime status, edge `/status`, edge `/health` and its IDE probe
can include `timer`. The object reports
`last_start_delay_us` and `max_start_delay_us` at input dispatch relative
to the scheduled time of each timer-driven unit. The delay can include
late wakeups, earlier units, command handling and injected stalls.
`late_starts` counts dispatches delayed by at least one complete task
period. These metrics complement the round duration `last_scan_us` and
the count of missed completion deadlines `scan_overruns`. There is no
timer reading before the first timer-driven dispatch or in a continuous
bus-clocked run. On Linux `timer.linux_rt_priority` is the optional
`SCHED_RR` priority verified at startup for the timer-driven scan thread.
It is absent with inherited scheduling. When a timer-driven macOS scan explicitly opts into
a time constraint, `timer.macos_budget_us` reports the computation
budget verified at startup. With ordinary macOS time sharing an optional
`timer.macos_precedence` reports verified relative thread importance.
On Windows, `timer.windows_priority` reports the relative scan thread
priority (1 or 2) verified at startup. It is absent when IA2 leaves
scheduling unchanged or cannot verify the default. The value describes
the scan thread setting, independent of dynamic OS priority boosts.
For the device I/O and reconnect threads, inspect the host log and compare
`device_health[].modbus.max_poll_gap_ms` with the configured poll period.
The system can still miss a deadline.

Only an output latch triggered by consecutive missed deadlines has
`timer.watchdog`. The object names the `instance`, its `period_ms` and
the five `misses` in chronological order. Each entry gives the unit's
`scan_count`, `start_delay_ns` (release to input dispatch), and
`duration_ns` (input dispatch to completion). A delay of at least
`period_ms × 1000000` means the deadline had passed before this unit
began. The delay includes preceding work, so it cannot identify the OS
scheduler as the cause. The window stays fixed while inhibited and
survives in the IDE's `teardown.timer`. Older peers may omit the timer.

After four consecutive misses on one instance, the engine checks its
deadline before each ordinary channel write. If the deadline has passed,
it withholds the remaining writes. A late start on that fifth scan
therefore sends none of its normal values. A deadline crossed during an
adapter call cannot recall that call or earlier writes. The timestamp at
completion still determines the miss and the latch. Read `failsafe_status`
separately for the adapter response.

Every `CheckDiagnostic` includes `context` and `related` arrays, even
when empty, so clients can consume diagnostics without missing-field checks.

When checking an unsaved edit, pass the extensionless POU slug as `path`,
for example `POST /api/check?path=controls%2Fpump&language=st`. This
replaces that file in the check only. With no path, the server excludes
one byte-identical source of the same language. If there is no exact copy
and the submitted declarations match a single file, only the matching POUs,
types and globals are replaced. Ambiguous dependencies report their
declaration sites, including when reached through another function.
An unrelated duplicate in a sibling is a project diagnostic.

| Method | Path | Purpose |
|---|---|---|
| `POST` | `/api/check` | Check one `text/plain` source. Optional `language` defaults to ST. Optional `path` identifies the edited file. Returns `CheckDiagnostic[]`. An empty list means the buffer passed. A compiler panic in the buffer or a sibling returns HTTP 200 with an error at line 1 column 1 and code `compiler-panic`. The server also logs the panic. Cancellation returns `check-aborted`. |
| `POST` | `/api/symbols?language=st\|ld\|fbd\|sfc` | Extract declared variables from one source string (any language; default `st`). Body: `text/plain`. Returns `VariableInfo[]`; `[]` when the source cannot be parsed, including when the compiler panics on it (see POUs above).
| `POST` | `/api/sim/run` | Run a TOML scenario against the selected project on a private [logical clock](#virtual-scenarios). | Private VMs and optional EtherCAT `_sim` models, independent of any live run |
| `POST` | `/api/run` | Prepare the selected run. Returns `StartResponse { ok: true, run_id }` on registration. A rejected build or invalid scheduled mapping leaves the previous run active. Body: `{}` or `RunRequest`. A run still in the slot is stopped, and **the start waits for every earlier run to finish its failsafe pass and device teardown, including late reconnect workers** (also after `POST /api/stop`, a project close, or a fault, which release the slot at once), so the new run never connects to or writes to a device the old one is still shutting down. If that takes longer than 10 s the answer is `409` ("the previous run is still shutting down its devices …; nothing was started") and nothing is started; retry. A timed-out or cancelled request does not release this gate. Starts are serialized. | Reads `tasks.toml` to decide what runs
| `POST` | `/api/stop` | Stop the running program (cooperative; scan loop drains). Answers as soon as the stop is requested, not when the devices are safe: the `stopped` event and `running=false` mean the run has left the slot. The next `POST /api/run` waits for the teardown. |
| `GET` | `/api/runtime/status` | Synchronous overview of the runtime. Returns `RuntimeStatus { run_id, running, running_project?, project, configuration_source?, configuration_error?, program_instances, devices, device_health, watchdog_tripped, latch_reason, failsafe_status, scan_period_ms, scan_count, scan_overruns, consecutive_scan_overruns, last_scan_us, max_scan_us, timer?, snapshot_dropped, last_snapshot_us, last_error, fault_trace?, teardown?, running_info, mode, forces }`; `last_error` carries a startup error, VM trap, budget exhaustion, panic or device cleanup failure. It is `null` after a clean run. [Stop receipts](#stop-receipts) can change after SSE `stopped`. `program_instances` and `devices` describe the selected project. `configuration_source` is `running` for the actual launched plan (including synthetic single-program schedules), `project` for a fresh read of an idle or sibling project, and `unavailable` with `configuration_error` and both lists empty if that read failed. Both source and error are absent without a selected project. `running_project`, `running_info` and counters describe the global run. `device_health` reports aggregate device health and optional Modbus diagnostics. Check each input's `stale` flag and the device's `unconfirmed_outputs` separately while the program continues to run. `watchdog_tripped` is `true` once the scan watchdog latched: normal output publication stays inhibited until a restart; it does not confirm device safe-value writes — check it before reading any variable value as plant state, because the VM keeps computing and `scan_count` keeps climbing after a trip. `scan_period_ms` is the fastest task's interval — the cadence at which `scan_count` can advance — so a client judging "is this live data current?" can size its window from the project's own rate instead of a fixed guess: `interval_ms` has no upper bound, and on a 5 s-cycle project a 4 s-old value is the newest one that exists. `last_scan_us` and `max_scan_us` report the most recent and peak scan execution duration in microseconds (reset on restart). `scan_overruns` counts missed scan deadlines since the program started (summed over units) and `consecutive_scan_overruns` is the longest streak any unit is currently on — the achieved cadence, which `scan_period_ms` cannot describe. The overrun log line fires once per unit and then suppresses itself, so before these there was no way to tell a runtime quietly missing every fourth deadline from one meeting them all; `watchdog_tripped` only covers the terminal case. A total that climbs between two polls means it is missing them now. `scan_period_ms`, `scan_overruns`, `consecutive_scan_overruns`, `last_scan_us`, and `max_scan_us` are `null` when nothing is running. | One-shot, agent-friendly
| `GET` | `/api/runtime/timing` | [Per-instance execution and start delay distributions](#scan-timing-by-instance), completion and deadline miss counts. |
| `GET` | `/api/runtime/snapshot` | Latest `VarSnapshot` or `null`. With the run header and `after`, use `wait_ms` to wait and `next=true` for the earliest retained match. | Check the returned sequence for gaps
| `POST` | `/api/runtime/variables/{name}` | Write a variable while running. Body: `WriteVariableRequest { value: DebugValue, pulse_ms?: <u32> }`. Returns the applied value and `sample_after`. Subject to the project's `[governance]` (project.toml): in `allowlist` mode a write to an unlisted variable is 403, and a rule's `min`/`max` clamp the written value (the response echoes the clamped value). A write no honest clamp exists for is denied 403 instead: a non-finite packed value to a min/max-ruled REAL, or a rule range containing no representable value of the variable's type. The VM receipt's `undelivered_device` names one mapped output device with a known delivery issue at write time. For Modbus, an earlier rejection on an unrelated channel does not set it. A null result cannot confirm later delivery or actuation. | Critical for debugging closed loops
| `GET` | `/api/events` | SSE stream of `AppEvent`. Local snapshots carry `{project, type:"snapshot", data:VarSnapshot}`. Filter by project. `?delta=true` enables [incremental delivery](#incremental-event-streams). Slow subscribers may skip intermediate snapshots. Lifecycle, mutation and agent activity events use a separate queue. Edge `/events` still sends bare snapshots. | For long-running IDE clients
| `GET` | `/api/project/variables` | Returns `ProjectVariables { variables: [...] }` across the project. Rows carry `file_path`, `name`, `type_name`, `direction` and an optional owning `program`. Match that PROGRAM to scheduled instances before wiring. Function and FB locals have no `program`. A file that cannot be parsed contributes none. | Cross-POU index for agents
| `GET` | `/api/project/pous` | Every IEC POU declared anywhere in the project (parser-driven). Returns `ProjectPous { pous: [{ file_path, name, type, language }] }` — `type` ∈ `program` / `function_block` / `function`. A file that cannot be parsed contributes none. | Source of truth for "what's schedulable" — multi-POU files (one .st declaring PROGRAM + FB + FUNCTION) are correctly enumerated, unlike `application.kind` which is a heuristic |

## Virtual scenarios

`POST /api/sim/run` is an IDE server endpoint. Select an open project with
`X-IA2-Project`. Send a JSON object with `scenario` (TOML **text**) and
optionally `program` (a PROGRAM name) and `watch` (variable names). Omit `program` for the configured
task schedule. A single named program uses the same 100 ms interval
as a live single-program start. Example for the [two stations](../examples/native_writes):

```json
{"scenario":"[[steps]]\nwait_ms = 800"}
```

```json
{"ok":true,"steps":1,"completed_steps":1,"simulated_us":800000,"releases":81,"invocations":86,"failures":[]}
```

If write governance limits a scenario input, the result includes a
`clamps` array in execution order, even when every assertion passes.
Each entry gives the one-based `step`, `variable`, `requested` and
`applied`. Both values are strings in engineering units. Typed values
keep their IEC type, including integers beyond the JSON safe range.
For example, step 22 of `native_writes/scenarios/wide.toml` produces

```json
{"step":22,"variable":"left.LotId","requested":"18446744073709551615","applied":"ULINT#18446744073709551614"}
```

With `"watch":["left.Enabled","right.Tick"]` the result adds a
`trace`. Its `columns` preserve request order with `name`, `instance`,
`type_name` and `interval_us`. Each `rows` entry contains a one-based
scenario `step`, `timestamp_us` and an aligned `values` array. A row is
recorded only after **all** programs due at a timestamp have completed,
and only when a watched instance ran. A null cell marks an instance
that did not run. The first row of the two-station pulse contains
`[true,1]`, the next at 10,000 µs has `[true,null]`. The slow station runs
every 200,000 µs. Values use the monitor's typed JSON representation,
including exact IEC literals for wide integers outside the JS safe range.

Up to 32 unique public scalar or enum variables may be recorded. Ambiguous
names, duplicate targets including aliases, aggregates and unknowns
return 400. A recording over 65,536 cells (including nulls) or 4 MiB of
string values fails the run. Only the complete prefix is returned.
Omit `watch` for a run without recording. The [fault trace](#vm-fault-locations)
is independent of `watch`.

Every request starts from the compiled initial values. No live run ID is
needed or created. The first task release is at zero, after any leading
writes. A wait consumes all releases through its deadline. A comparison
checks the latest completed scan and every release through the deadline.
Writing a variable invalidates that instance's observations until its next
scan. The first successful comparison ends a positive wait. A negative
window needs at least one observation. A final pending write advances the
clock through the next scan of its instance.

Use `set` (including `pulse_ms`), `wait_ms`, `expect`, `expect_never`,
`expect_alarm` for process alarms, and a final `expect_fault` for a VM
fault or instruction budget. Wall timeouts cannot satisfy `expect_fault`.
A project may include EtherCAT devices with explicit `nic = "_sim"`,
`scan_sync = false` and valid PDO shapes. Gear axes require `cycle_us >= 100`.
Each device starts with a private image. TxPDOs start at zero, and parameter
routes and ideal followers use the live simulator's conversions and gear
law. Each instance reads its mapped inputs before a scan and writes its
outputs after the scan. At zero only PLC tasks run. Device ticks start
one bus period later. Every tick through the next task release consumes
the preceding PLC outputs, including a tick exactly at the release.
These runs also return `simulated_devices` (names) and `gear_ticks`
(total axis updates, up to 1,000,000). The
[rearm scenario](../examples/eg_gear_incycle/scenarios/rearm.toml) reports
116 gear ticks and 117 PROGRAM invocations in 232,000 µs.

The logical clock opens no field connection and does not simulate
transport faults, drive dynamics or operating system timing. Other
devices, empty NIC names, synchronized bus clocks, operation contracts,
RETAIN, stall injection and watchdog assertions require a live run.

HTTP 200 includes failed assertions. Check `ok`. Execution stops on the
first failure. `releases` counts fully completed timestamps, `invocations`
counts attempted PROGRAM scans, and `fault` is present on a deterministic VM fault,
including one expected by the last step. A run can fail after the last
step while consuming pending writes. The request is limited to 1 MiB
(413). Invalid TOML, unsupported cases and more than 4,096 steps return
400. A concurrent simulation returns 429. Each run is limited to
1,000,000 invocations, 365 days of logical time and five seconds of host
execution checked between scans and during gear advancement. Limits reached during execution
produce a failed report. Compilation is separate from this time budget.

## Shared operator operations

The IDE server and edge runtime mount the same version 1 contract at the
paths below. An opt-in `[operation]` table in `project.toml` supplies
one group and its engineering rules. Both clients operate against
the same runtime instance. Use the edge's loopback/SSH HTTP origin
for a deployed panel.

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/api/runtime/operations` | Discover the configured group and read its status. |
| `GET` | `/api/runtime/operations/{group}` | Read the group fields, controller, qualified PLC observation, readiness, accepted set and recent receipts. |
| `POST` | `/api/runtime/operations/{group}` | Submit a command against the exact `target` returned by GET. |
| `GET` | `/api/runtime/operations/{group}/receipts/{id}` | Read one operation UUID, including its latest outcome and correlated PLC readback. |

The view contains `api_version: 1` and `target { project, group,
instance, rules_version }`. The instance is generated for each run
and the rules version is a SHA-256 of the loaded definition and write
policy. A stale target gets HTTP 409 `target_changed`. The IDE selects
the open project via `X-IA2-Project`. The edge serves its deployed
project. A project with no operation returns 404. See
[`operation_smoke/project.toml`](../examples/operation_smoke/project.toml)
for the complete definition.

POST bodies are `{ "target": <GET target>, "command": { "action": "...", ... } }`.

| Action | Command fields besides `action` | Reply |
|---|---|---|
| `acquire` | `lease` (fresh non-nil UUID), `owner` | Status. A competing owner receives 409. |
| `renew` | `lease` | Status and renewed lease. Renew well before the announced `lease_ms`. |
| `transfer` | `lease`, `next_lease` (fresh recipient UUID), `owner` (recipient label) | Status. Transfers an idle group and invalidates checks and Start eligibility. Recipient renews the transferred UUID. |
| `release` | `lease` | Status. Cancels queued work. Release or expiry with armed or dispatched work requests Stop. |
| `check` | `lease`, `values` (every parameter ID and a decimal string in its displayed unit) | Target, `check_id`, `checked_scan`, `based_on_version`, `check_epoch`, `expires_in_ms`, exact engineering and encoded values, and `commit_block`. Check performs no PLC writes. |
| `commit` | `lease`, `check_id`, `operation_id` | Receipt. The check is consumed at dispatch. |
| `start` | `lease`, `accepted_version`, `operation_id` | Receipt. Requires an armed version from a verified Commit. Start consumes its eligibility on admission. |
| `stop` | `operation_id` | Independent receipt for the same target. Any client within the existing runtime trust boundary can request Stop. |

A Check lasts 30 seconds. A changed draft or mismatched `check_epoch`
requires a new Check.
The server rechecks the loaded rules, base accepted version, control and
PLC conditions at dispatch. An exact decimal must represent an integer
multiple of the project field's resolution. An engineering error returns
HTTP 422. Other command conflicts carry `{code, message}` with HTTP 409.
`fresh` qualifies the most recent completed scan using its age, input
quality, runtime mode, transport and force status. `plc` is the last PLC
observation and can remain visible when stale. `accepted` is a verified
receipt-backed set and `armed` separately says if it can still be started.

The caller supplies a fresh operation UUID for each intent. Exact
retries of Commit, Start and Stop return the same receipt. A different
command sharing its ID gets 409. On a missing response, read by the
original ID before making any decision. A new runtime instance has its
own receipts and rejects demands for the old target. The IDE retains
the last service until that project is closed or restarted. A runtime holds
up to 4,096 Commit/Start receipts and 256 recent Stop receipts. At the
ordinary receipt or lease limit, Stop remains available. Retired Stop
IDs fall out of the 256-record window. Save required evidence before
process exit.

| Receipt status | Evidence |
|---|---|
| `queued` | Intent recorded and waiting for a scan. A successful POST can end here. |
| `sent` | The request marker was written in `issued_scan`. |
| `accepted` | PLC echoed the Commit and its accepted version and every encoded field agreed. No Start was issued by Commit. |
| `running`, `completed`, `protection_stopped`, `operator_stopped` | The PLC echoed Start and supplied a matching run version, parameter set and phase. |
| `cancelled` | Dispatch was prevented by Stop, loss of control, shutdown or a queue deadline. |
| `rejected` | A pre-dispatch condition or policy failed, or the PLC explicitly saw and declined the request. Check `issued_scan` and `plc_readback` to tell these apart. |
| `unknown` | A dispatched request lacks a matching result, including a timeout, incompatible readback or scan loss. Recover by reading the receipt and following the Stop result. |
| `stop_confirmed` | A fresh qualified scan carries the same `stop_sequence`, asserted Stop feedback, and a non-running PLC phase. Physical meaning comes from the project's feedback wiring and PLC implementation. |
| `stop_unconfirmed` | A matching qualified Stop observation was unavailable before the deadline or runtime shutdown. Further Commit and Start remain blocked until a Stop is verified. |

Receipts carry `target`, `operation_id`, `kind`, `status`, `origin`,
`owner`, `parameter_version` (the requested version for Commit or
Start), `parameters { values, encoded }`, `stop_sequence`, `issued_scan`,
`observed_scan`, `plc_readback` and `detail`. A matching PLC readback
records its actual `accepted_version`, encoded values, run version and
phase, and Stop feedback. The origin and owner describe the client
claims under the existing runtime trust boundary.

### PLC handshake

Version 1 binds one operation group to one scheduled PROGRAM
instance. Each field uses a DINT staging variable and a separate
PLC-owned accepted DINT. `counts_per_unit`, field limits, and inclusive
linear cross-field constraints over encoded values come from the project.
Configured member labels identify a group. Its coordination and
interlocks live in the PLC.

The request, echo, accepted version, run version, phase and Stop sequence
variables are distinct internal DINTs. Commit eligibility, Start
eligibility and qualified Stop feedback are internal BOOLs. These slots
are outside mapped I/O and RETAIN. Runtime write and force, including
northbound writes, cannot modify them directly. The same governance is
applied to every staged write and request. A clamp would change the
checked set, so it rejects the batch. The Stop request rule must allow
all positive DINT sequences. Unreserved variables keep their existing
debug and HMI semantics.

The scan dispatches all staging writes before the Commit marker.
PLC logic evaluates Stop first and clears pending Commit/Start markers
and prior Start eligibility. Commit copies the complete set and updates
its version only after the PLC's own admission checks. PLC records the
last seen Commit/Start even on explicit rejection. An accepted Start
locks the parameters and reports that version through terminal outcome.
`run_state` is 0 for idle, 1 for running, 2 for completion, 3 for a
protection stop, and 4 for an operator stop. Stop feedback must account
for all group members. A Stop invalidates checked and armed work
as soon as it is queued, and dispatch precedes ordinary work. A marker
already issued keeps its own receipt and can have an unknown result.
Runtime lifecycle `POST /api/stop` retains its separate shutdown
semantics.

## Runtime debug control

Online debugging of the locally running program. For
the *deployed* edge runtime, proxy the same ops through
`POST /api/edges/{name}/runtime/{op}`. All return `409` when nothing is running.

On a timer-driven run, a command or Stop can wake an idle scan thread
between scheduled invocations. Servicing an ordinary write does not
execute program logic or move the next scheduled scan. Acknowledgement
reports application to VM memory. A short pulse may expire before any
program invocation or physical output update observes it.

Variable writes accept optional `pulse_ms: <u32>`. The duration starts when
the write is applied to the VM. The runtime services due resets on the first
eligible scan round at or after expiry, including while paused. Each round
has a separate budget of up to 16 due resets, earliest deadline first. Any
remaining expiries carry over to subsequent rounds. A later pulse, plain
write (including MQTT) or force supersedes the reset when it reaches the VM.
Bare and qualified names share ownership.
Rejected writes leave the existing reset active. The reset bypasses write
governance so a positive minimum cannot prevent zero. If its device is
disconnected, zero still lands in the VM and the runtime logs that delivery
is unconfirmed. Normal output synchronization sends the current value when
the link returns. Once enqueued, the pulse write and its reset survive a
client disconnect.
This contract is shared by the IDE server and the edge runtime's `/write`.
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
With a bus clock, pause or step latches normal outputs off until restart.

| Method | Path | Purpose |
|---|---|---|
| `POST` | `/api/runtime/pause` | Pause program execution. In timer-driven mode, adapter workers continue and may hold the last output values. In bus-clocked mode, pause latches normal outputs off until restart. Check `failsafe_status` for adapter acknowledgements. Returns `ModeResponse { mode }`. |
| `POST` | `/api/runtime/resume` | Resume free-running. Returns `ModeResponse`. |
| `POST` | `/api/runtime/step` | Request N debug rounds as above. Body: `StepRequest { cycles }` (default 1). Returns `ModeResponse`. |
| `GET` | `/api/runtime/forces` | List currently-forced variables. Returns `ForceEntry[]` (`[]` when not running). |
| `POST` | `/api/runtime/forces/{name}` | Pin a variable every cycle until released. Body: `ForceRequest { value: DebugValue }`. Returns `ForceResponse { name, value }`; 404 unknown variable, 409 if stopped. **Precedence:** the force is applied after the input read and *before* the program runs, so it beats the bus but loses to the program — a variable the program assigns every scan (most outputs) is overwritten by that assignment and the forced value never reaches the field. Force is for variables the program only reads. |
| `DELETE` | `/api/runtime/forces/{name}` | Release a forced variable. Idempotent (200 even if it wasn't forced). |
| `POST` | `/api/runtime/inject-scan-stall` | Fault injection (test primitive): stall the next `scans` scans by `stall_ms` each so the scan watchdog trips through its real overrun path. Body: `{ stall_ms, scans? }` (`scans` defaults to threshold + 1). Backs the scenario DSL's `inject` step; on a live plant this deliberately drives the runtime into latched failsafe — only a program restart recovers. 409 if stopped. |

### Debug values

Both hosts accept two JSON encodings of `DebugValue` for writes and forces.

- A JSON integer in the signed 32-bit range retains the original wire
  format. REAL uses finite IEEE-754 f32 bits. UDINT and DWORD reinterpret
  the full word as unsigned, so 4294967295 travels as -1. LREAL converts
  the integer by value. Other integers must fit the target type.
- A JSON string contains one explicitly typed IEC scalar literal of up
  to 128 bytes, matching the target's scalar type. Examples include
  `"ULINT#18446744073709551615"`, `"LREAL#1.0000000000000002"`,
  `"LWORD#16#8000000000000001"`, `"LT#1250000ns"` and
  `"DT#1969-12-31-23:59:59.999"`. Plain numeric strings, expressions,
  mismatched types and non-finite values get 422. The same ST syntax
  applies to a force and a write. The prefixes `2#`, `8#` and `16#` take
  unsigned digits. Group digits after the prefix, as in `WORD#16#AB_CD`.
  Use decimal for a signed value (`LINT#-7`). A decimal point requires
  digits on both sides (`LREAL#0.5`, `LREAL#-1.0e-3`). An invalid literal
  is rejected before it can enter the command queue. This encoding does
  not enable writes to strings, aggregates, constants or reserved slots.

`value` on a write or force receipt, `forces[].value` and the edge audit
values preserve the chosen encoding. Typed strings use canonical spelling.
Compare decoded values, including after a clamp. Integer writes retain all
bits during comparisons. Declare an exact integer policy limit with a
TOML integer or quoted decimal, e.g. `max = "18446744073709551614"`.
The quoted form covers the full ULINT range. Exact integers outside
the interoperable JSON range serialize as decimal strings. A limit
written with a decimal point or exponent uses binary64. Bounds round
inward to representable values of the target type, including REAL and
LREAL. Dates must fall on a whole civil day.
A rule with no representable value denies the write. Forces bypass policy
and still require a valid writable target. A rejected command leaves prior
overrides intact. Malformed payloads rejected before command dispatch do
not enter the audit ring.

Debug commands match ST variables without regard to ASCII case. Compare
a PROGRAM instance by lowercasing the instance alone using Unicode
default casing. Split at the first dot **before** lowercasing. For example
`MÜHLE_ΟΣ.VALUE` addresses `mühle_ος.value`, distinct from `mühle_οσ.value`.
The same rule applies to write policies and checkpoint keys. Bare command
targets must be unique. A qualified name selects one instance even when
the tag is displayed bare. Alarms still use the exact published spelling. Force lists use the canonical snapshot spelling. Invalid
values, read-only tags and ambiguous names return 422. A missing write
target returns 404. Project policy denial returns 403. Unforce remains
idempotent for a missing name.

Server and edge debug writes, force changes and scan-stall injection return
HTTP 429 when the scan command queue is full. Rejection happens before enqueueing. Stop and output inhibition have their own paths. See the
[cycle handoff contract](scan-cycle-handoff.md) for timing and fault fields.

## Runtime history & alarms

Snapshots include `device_health: [{ name, healthy }]` and, on each mapped
input variable, `input: { device, channel, stale }`. An unavailable device,
failed input read, or mapping awaiting its first successful read makes that
input stale. An ordinary measurement keeps the last VM value, which
may be its initializer or a restored value before the first read. Recovery clears `stale` only after a successful input read;
recovering a link while paused is insufficient. Internal and output variables
have no `input` field; this is not transitive provenance through PLC logic.
Transport health does not claim a per-channel acquisition timestamp.

Before a Modbus adapter has supplied its first complete image, every
invocation loads the virtual inputs `_healthy` (BOOL) as false and
`_poll_age_ms` (DINT) as 2147483647, even after RETAIN. They remain
stale. A debug force or ST assignment can still override the loaded
value. A narrower integer mapping saturates at its positive maximum.
Use DINT and check both health and age against the application's limit.
After a successful read, age tracks the time since the last complete poll.
The configured consecutive-failure threshold can delay a change in
`_healthy` even when an input is already stale.

A Modbus PROGRAM invocation reads one published image per device and
submits its output changes together. A poll publishes only when all
spans decode, including finite floating-point values. The adapter keeps
the previous image on failure and marks mapped inputs stale. Separate
poll requests, devices and PROGRAM invocations do not share a timestamp.
One submission may need several wire requests. It cannot make writes
atomic at the slave.

`device_health[].modbus` on IDE and edge status includes `connected`,
`last_good_age_ms`, `consecutive_failures`, `poll_count`, `poll_overruns`,
`span_count`, `last_poll_ms`, `avg_rtt_ms`, `max_rtt_ms`, `write_count`,
`coalesced_writes`, `transport_errors`, `protocol_errors` and optional
historical `last_error`. Poll durations can have fractional milliseconds.
`poll_count` counts complete successful reads. Until the first one,
`last_good_age_ms` is 0 and no successful read time is available.
After the second successful read, `max_poll_gap_ms` reports the longest
interval between complete successful reads in this adapter's lifetime.
It includes scheduling delays, writes and reconnections. During an
outage use `last_good_age_ms` for the ongoing gap. A new run resets both.
When startup fails, the row has `connected: false`, `poll_count: 0`
and the original failure in `last_error`. The live adapter replaces that
row on handoff. The initial connection worker retries pending devices
after 1, 2, 4, 8, 16 and then 30 seconds between passes. The device's
`reconnect_backoff_ms` applies to link loss after startup.
`poll_overruns` counts successful polls that finished late, including
time spent waiting to run or queued behind a wire operation. It does not
count each skipped period. RTT covers the read itself. To check actual
throughput, measure the change in `poll_count` over elapsed time. One
poll can contain several requests. The actual rate depends on scheduling
and device response time. Workers skip elapsed periods.
The dispatcher checks for a due read between output runs and resumes
the remaining addresses in order. An overlong read cycle allows up to
one poll period for pending writes before the next read. An admitted
request may finish later.
`write_count` counts acknowledged ordinary write operations.
`unconfirmed_outputs` counts channels whose failed commands still need
a successful replacement. If nonzero, `output_error` names one and
`healthy` is false. A good poll or an unrelated write cannot clear that
failure. A write rejection alone does not make a fresh input stale.
The count is independent of stop acknowledgements and physical feedback.
Status and input snapshots have separate sampling times. A quick reconnect
may finish between samples. A client can see fresh inputs and a connected
transport while an earlier write is still unconfirmed. Use
`unconfirmed_outputs` for that condition and `transport_errors` to track
transfer failures across reconnects.

The IDE and edge subscribe their alarm and history consumers before the
first scan. They evaluate process alarms from published snapshots, including
the first one. A transient entirely between samples can go unseen. Use
program logic to latch conditions requiring scan-by-scan detection.

Every configured device gets a built-in high-severity alarm
`__device/<device-name>` after 1 s of continuously observed unhealthy state,
including failed startup connections. No `alarms.toml` entry is required.
A Modbus alarm records the reported cause at raise time, including an
unconfirmed output even when input readings remain current. The journal
retains that message through return and acknowledgement.
Recovery returns it, but an unacknowledged occurrence remains standing until
acknowledged. URL-encode the entire id for the existing ack route (including
the slash). The `__device/` prefix is reserved. These alarms share the existing
state/journal/ack machinery on server and edge; they do not change PLC logic
or output safety policy. Process alarms watching stale inputs neither raise
nor clear, and their pending debounce resets until valid input returns.

On the edge runtime, when its alarm evaluation is lost (the snapshot task that feeds the alarm engine, the history and the live feed has stopped, is stuck or is failing), a built-in `Critical` alarm `__supervision/snapshot_tap` is raised at once and listed beside the process alarms; `alarms_standing` counts it, the journal records it, and it stays standing after it returns until acknowledged (URL-encode the whole id for the ack route, as for `__device/`). It is raised by the runtime's supervisor, not by a snapshot, so it works when snapshots have stopped. The `__supervision/` prefix is reserved, and `PUT /api/alarms` refuses an id that uses it.

History points add optional `stale: true` when any sample in the bucket was
stale. Consumers must show a gap/unknown interval, not a fresh flat line;
the edge's persisted history retains this flag across restarts.

The current route starts a new time axis when the host registers a run,
before its first sample. In the IDE an unguarded read after Stop sees
the last run until a successor is registered. Changing or closing the
owning project clears both recordings. A run without any numeric or
Boolean samples does not replace the previous recording. The edge
restores recent, identifiable samples on startup. Read
`history/previous` explicitly, then compare its `run_id` with the
current response's `previous_run_id`. Each recording uses microseconds
from its own start. Never concatenate two runs on a single relative clock.

`ia2_engine::monitor` records up to 7,200 sampled frames at 1 Hz per
run. Within each run, all series share a clock and retention window.
Each recorded tag counts once per frame toward a limit of 2,097,152
cells across the two runs, even when a reading is absent or identical.
The previous recording can use at most half. Larger projects have shorter
windows. Missing and non-finite readings have no numeric point.
`oldest_us` is the earliest retained sample of any requested series,
even before `from_us`, or zero when none exists. Explicit `vars` filters accept 256 distinct names. Repeated
names count once. Exceeding the limit returns HTTP 400. A response
can contain at most 4,096 series and 131,072 buckets in total. HTTP 422
asks the client to specify `vars`, reduce the time window or increase
`step_ms`. A result is never silently cut off. Both HTTP hosts limit
outstanding history responses to four per process. HTTP 429 means
a previous read needs to finish. HTTP 503 indicates a query worker failure.

On the edge, `/health` and `/status` include `snapshot_dropped` and
`history_persist_dropped`. The latter counts rows skipped or lost by
the background history writer. A disk failure can leave live alarms
and in-memory trends working. Both fields are optional on `EdgeProbe`
for compatibility with earlier boxes. `/status` also reports the active
round timings described above.

Numeric alarm limits and deadbands accept JSON or TOML numbers and
quoted decimal 64-bit integers. Enter exact counts without a decimal
point. Quote a count outside ±9,007,199,254,740,991 for interchange.
`limit`, `deadband`, `value_at_raise` and journal `value` use decimal
strings for such integers. Real values stay JSON numbers. A missing
numeric chart point does not suppress comparison of an integer slot.

An active `gt` or `ge` compares against `limit - deadband`, and an
active `lt` or `le` compares against `limit + deadband`. The comparison
keeps its original strictness. Thus `gt 90` with a band of 2 returns
at 88, whereas `ge 90` stays active at 88. Equality, inequality and
Boolean tests ignore the band. See the [executable boundary
scenario](../examples/native_alarms/scenarios/boundaries.toml).

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/api/runtime/history` | Current recording. Accepts `vars=a,b` (empty selects all), `from_us`, `to_us` (0 leaves the end open) and `step_ms` (default 1000, zero means 1, overflowing microseconds gives a single bucket). Returns `HistoryResponse { run_id?, previous_run_id?, series: [{ name, points: [{ t_us, min, max, v, stale? }] }], oldest_us, sample_interval_us }`. Unknown fields return 400. |
| `GET` | `/api/runtime/history/previous` | The last sampled run of the same open project, with its own `run_id` and time origin. Same filters. Returns 404 when absent. A guard refers to the live run. |
| `GET` | `/api/runtime/alarms` | Live alarm states, standing-first then severity. Returns `AlarmState[]` (`active`, `acked`, `raised_at_us`, `value_at_raise`, `count`). |
| `POST` | `/api/runtime/alarms/{id}/ack` | Acknowledge one alarm. Returns its current `AlarmState` or 404 for an unknown id. Only a pending acknowledgement creates an `acked` journal entry. |
| `GET` | `/api/runtime/alarms-journal` | Most-recent-first event journal (`raised` / `acked` / `returned`). Query: `limit` (default 100, ring-capped at 1000). Returns `AlarmJournalEntry[]`. Within a sample, process events are appended in definition order, then device events in first-seen order. The response reverses that order. |
| `GET` | `/api/alarms` | Read the project's alarm definitions (`alarms.toml`). Returns `AlarmConfig { alarms: AlarmDef[], supervision? }`; `supervision` is the project's declared answer to "what does the edge runtime do if it can no longer evaluate alarms" (`{ on_loss: report \| safe_state, grace_secs }`) and is absent when the file does not say, which means `report` (see `docs/edge-deploy.md`, *Alarm supervision*). |
| `PUT` | `/api/alarms` | Replace the alarm definitions. Rejects duplicate ids and numeric conditions without a `limit`, a `supervision` table with an unknown key or an unknown `on_loss`, and a `grace_secs` outside 1..=3600. A body that omits `supervision` keeps the one the project already declares, so an edit of the definitions cannot silently remove a protective `safe_state`; send `{"supervision": {"on_loss": "report"}}` to change it. Applies on the NEXT run. |

## Agent activity (takeover overlay)

Drives the IDE's "an agent is operating" overlay. See
`crates/server/src/events.rs` for the protocol. Read-only `cs` commands
don't call these.

**Attribution beyond `cs` (ADR-0002).** Mutating requests may declare
`X-IA2-Origin: <operator>` (`gui`, `cs`, `hmi`, `mqtt`, …). The web IDE
sends `gui`, the `cs` CLI sends `cs`, the operator panel sends `hmi`.
The label is self-declared — a convention, not authentication: the
server trusts it as given, so a request that *claims* `gui` is treated
as the console. It is sanitized before use (kept charset
`[A-Za-z0-9._-]`, capped at 64 chars; a label that sanitizes to
nothing counts as absent; a mangled label is cleaned up, never
silently dropped). On every mutating runtime route
(`/api/runtime/variables/{name}`, `/api/runtime/forces/{name}`,
pause/resume/step, alarm ack, `/api/run`, `/api/stop`,
`/api/runtime/inject-scan-stall`, and the
`/api/edges/{name}/runtime/{op}` proxy) the server auto-attributes by
origin: `gui` is suppressed (the IDE user drives the banner UI
itself); `cs` refreshes the open agent session's liveness and is
suppressed exactly while that session is open, flashing
`<op> — cs (no session)` otherwise; any other declared label flashes
`<op> — <origin> (self-declared)` — always, even during an active
session; no usable label flashes `<op> (unattributed)`. The guarantee
is exactly as strong as the convention: unlabelled writers and
self-labelled non-`gui` writers always surface in the overlay (`cs`
folding into the session banner only while an agent session is open) —
but a writer that falsely claims to be the IDE does not. What no label
can dodge is the record: the edge proxy forwards the (sanitized)
origin header to the runtime, where every write — whatever it claimed
— lands in the runtime's audit ring (`GET /audit`, below).

| Method | Path | Purpose |
|---|---|---|
| `POST` | `/api/agent/heartbeat` | Transient one-off ping. Body: `AgentHeartbeatRequest { command, session? }`. Overlay flashes on, then ages out. |
| `POST` | `/api/agent/session/start` | Open an explicit takeover session (overlay stays on with `label`). Body: `{ id, label }`. Returns `AgentSessionResponse`. A fresh start replaces any open session. |
| `POST` | `/api/agent/session/end` | Close a session. Body: `{ id? }` (omit to force-end whatever's open — the IDE's "kick agent" button). Returns `RunResponse { ok }` (`ok=false` if nothing matched). |

## Language service

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/api/lsp` | WebSocket upgrade. Optional `?project=NAME` or `X-IA2-Project` selects a currently open project. Conflicting selectors return 400. Send one JSON-RPC body per frame. |

A connection with no selector sees only the ST buffers its client opens.
A selected connection also indexes the saved ST sources of that project.
The IDE server reads them through its project session guard before
forwarding `initialize` to the private `lsp-launcher` process. The child
has no path resolver. Document URIs are logical identifiers, such as
`file:///zones/level.st`. Encode each path segment with `encodeURIComponent`.

[Opening a document](https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#textDocument_didOpen)
gives the client ownership of its text. `didOpen` and full-text `didChange`
update the compiler index. Versions must increase within an open interval.
If an oversized change is refused, that document has no bindings until
a newer accepted full update or close. Opening a saved document beyond
the 64-document limit hides its saved bindings without consuming a slot.
Close an admitted document and send a newer full update to retry.
`didClose` clears its diagnostics
and restores the saved revision, when available. The client receives
the edited revision's diagnostics first and then any changed reports
for other open files. An open declaration that conflicts with a saved
one reports the other location. A failed dependency also reports at the
calling routine, with the original error in `relatedInformation`.
After 64 semantic diagnostics another affected file can still report its
first error. `P9002` denotes incomplete analysis.

Completion, hover, definition, references (`context.includeDeclaration`),
document highlights and document symbols use zero-based
[UTF-16 positions](https://microsoft.github.io/language-server-protocol/specifications/lsp/3.17/specification/#position).
References cover the bindings resolved by the compiler. A location in
a saved file includes `ia2Version`, the quoted ETag of those source bytes.
The IDE checks it before rendering a preview and again before navigating.
The Web editor previews up to 64 distinct sibling files per query. Its
diagnostics still come from `/api/check`, which also handles diagrams.

Each process accepts 64 open documents totaling 8 MiB. Source capture
is limited to 4,096 files and 16 MiB. Compiler limits still apply,
including 4 MiB and 500,000 tokens per source. When the combined workspace
exceeds 4,096 files, 16 MiB or 1,000,000 tokens, open documents receive
`P9001`. Navigation stays empty until the workspace fits. Message bodies are
limited to 16 MiB. Completion sets `isIncomplete` above 1,024 items.
Requests for more than 4,096 locations or 4 MiB of repeated location
URIs fail with `-32803`. A query whose encoded result would push the
response above 16 MiB returns the same error with its original request
ID. The session remains usable. If even the error with that ID exceeds
the frame limit, the service closes the session.

| WebSocket close code | Meaning |
|---|---|
| 1008 | The selected project's sources are unavailable. |
| 1011 | The launcher could not start or its input pipe failed. |
| 1013 | The limit of 16 simultaneous sessions was reached. |
| 4001 | A POU, imported library or project session changed, or the change queue overflowed. Reconnect and send the current buffers again. |

The IDE handles 4001 automatically. Changes made outside the server do
not produce events. Reconnect after a direct filesystem edit. The Web
editor also refreshes bindings when a destination ETag has changed and
leaves the open buffer intact.

## Internal / debug aids

These are intentionally prefixed `_` so they're easy to spot. Stable API
contract but only useful when wiring up demos or when the runtime hasn't
been pointed at real hardware yet.

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/api/_demo/slave` | Peek the in-process demo Modbus slave's first 32 entries per address space. Returns `DemoSlaveSnapshot`. |
| `PUT` | `/api/_demo/slave/{kind}/{addr}` | Inject a value into the demo slave (e.g., to simulate a discrete-input edge). `kind` ∈ {`coil`, `discrete_input`, `holding_register`, `input_register`}; Body `{ value: i32 }`. Coils and discrete inputs use zero for false and nonzero for true. Registers use the low 16 bits. |

---

# Coverage

Coverage is TEST-ENFORCED, not dated prose: `crates/server/tests/
api_doc_coverage.rs` fails the build when any `.route()` mounted in
`crates/server/src/main.rs` (or `crates/runtime/src/api.rs` and its merged routers, for the Edge
runtime table below) has no row here. When
you add a route, add its row here in the same change; the generated TypeScript
types under `apps/web/src/types/generated/` remain the source of truth for
shapes.

Notable capabilities, mapped to the agent-use-case checklist (see
`MEMORY/principles.md`):

- ✅ Whole-project compile-check → **POST /api/project/validate**
- ✅ One-shot latest snapshot (no SSE required) → **GET /api/runtime/snapshot**
- ✅ Runtime overview without curl-ing both `/health` and the SSE stream → **GET /api/runtime/status**
- ✅ Write a variable while running (debug agents) → **POST /api/runtime/variables/{name}**
- ✅ Inject input signals into demo slave → **PUT /api/_demo/slave/{kind}/{addr}**
- ✅ Delete a folder under applications / devices / edges → **DELETE /api/.../folders/{path}**
- ✅ Cross-POU variable index → **GET /api/project/variables**
- ✅ Cross-POU declaration index (real schedulable POU names) → **GET /api/project/pous**
- ✅ Health-under-/api alias → **GET /api/health**

# Redundancies (kept on purpose)

- `/health` + `/api/health` — `/health` is the convenience root for monitoring
  tooling; `/api/health` is the agent-friendly mirror. Trivial cost.
- `/api/check` + `/api/project/validate` — different scopes: `check` is "compile
  this string of source" (used by the editor while typing), `validate` is
  "compile the whole project" (used by agents before Run/Deploy).

# Edge runtime API (separate process)

The headless `ia2-runtime` binary (running on the edge) exposes the runtime
slice of the same surface — liveness/status, log tailing, discovery, and the
full online-debug set — bound to `127.0.0.1` only. The IDE proxies most of
these through `/api/edges/{name}/…` (and `/api/edges/{name}/runtime/{op}` for
the debug ops).

As on the IDE server, a panic inside one of these handlers is answered `500`
with the panic text as a plain-text body (and logged at ERROR), not with a
closed connection; the handler may have got part of the way first, so after
such a `500` on a write, re-read the resource before retrying. The standalone
panel's static files (`/hmi`, `--static-dir`) are not behind that guard.

The runtime applies the same browser guard as the IDE server (see **Auth**
above), to the panel and its static files as well. Its allowed top-level HTML
navigation paths are `/`, `/hmi`, `/hmi.html` and descendants of `/hmi/`;
the root redirects to `/hmi`. API paths never get that navigation exception.
There is one
cross-origin exception, because the web IDE streams a runtime through the SSH
forward's loopback port: `GET`/`HEAD /events` from a page whose own origin is a
loopback name gets `Access-Control-Allow-Origin` for that origin. This exposes
process snapshots to any page on a loopback origin; it grants no write access.
A panel published through a reverse proxy, whose public name the runtime never
sees (the proxy forwards its own `Host`), is named with
`--allow-origin https://hmi.example` (repeatable) or `IA2_ALLOWED_ORIGINS`, as on
the IDE server. The legacy-browser limitation above also applies here.

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/health` | Liveness: status, uptime, scan count, `console_dropped` (diagnostic events lost to console saturation, size or I/O errors), plus `fieldbus_healthy` (true when all configured devices report healthy), a per-device `devices` health breakdown, and `watchdog_tripped` (the scan watchdog latched the outputs off — a probe that only checks `status: "ok"` would otherwise call a latched runtime healthy, since it keeps serving HTTP and keeps scanning). `fault` is the same message as `/status`'s: why the program stopped, `null` while it runs. `status` stays `"ok"` for a faulted runtime — it only says the process answers. `watchdog_tripped` is `true` once the outputs are latched off, whoever latched them (the scan watchdog, an execution-budget trap, or the project's alarm-supervision policy); `latch_reason` says which, `null` while they are not latched. `supervision` (`{ on_loss, grace_secs, lost_for_ms, latch_in_ms }`) is the alarm-supervision policy this process is ENFORCING: what it read from `alarms.toml` at startup, not what the file says now (edits apply on the next restart). `on_loss` is the mode's name as text (`report` or `safe_state`), so a reader does not fail on a mode it does not know. A runtime built before the field omits it, and for a project that declares `safe_state` that means the declared protection is NOT in force: such a runtime ignores the table. While alarm evaluation is lost, `lost_for_ms` is how long (since the runtime's supervisor first saw it lost) and, under `safe_state`, `latch_in_ms` is how long is left before a latch is requested (`0` once due). While the loss continues, `lost_for_ms` remains available under `report` and after a latch; only `latch_in_ms` is `null` under `report`, once a latch is requested, or when outputs are already latched (`latch_reason` explains a completed latch). Both are `null` when nothing is lost or the supervisor has not looked for several seconds, so an old countdown is not read as a live one. An older runtime omits both. `snapshot_tap` (`{ running, faults, last_fault }`) says whether history, process alarms and `scan_count` are still being fed from the scan loop: that is a separate task, so when it ends, or fails on every snapshot, the program keeps running and `status` stays `"ok"` while history stops recording and process alarms stop being evaluated. `running: false` means the task ended and stays so until the runtime restarts; `faults` counts incidents since start (a stage panicked on a snapshot, or snapshots were skipped because the tap fell behind the scan loop) and a count that climbs between two polls means it is failing now; `last_fault` is the latest in words, `null` when there has been none, and `last_fault_age_ms` is how long ago it happened (`faults` only grows, so on its own it cannot say whether the task is failing now). `stalled_for_ms` is how long the task has been stuck inside ONE snapshot once that exceeds 2 s (the scan loop emits one every 100 ms), `null` while it keeps up: a stage that blocks, a stalled disk under the historian say, neither panics nor lags, so `running` stays `true` and `faults` stays `0`, yet history, alarms, `scan_count` and `/events` stop moving; measured inside the task, so a program that has stopped (and emits no snapshots) is not mistaken for a stuck task. An edge build predating the field omits it. |
| `GET` | `/timing` | [Per-instance scan timing](#scan-timing-by-instance) for this runtime. |
| `GET` | `/status` | [Full or panel view](#edge-status-views). Project + PROGRAM instances + device list + scan count + last snapshot + debug mode + forces, plus `device_health` (aggregate device health, including output failures independent of input quality), `watchdog_tripped` (normal output publication is inhibited until this process restarts; inspect `failsafe_status` for device acknowledgements — check it before reading `last_snapshot` as plant state, because the VM keeps computing after a trip) and `fault` (why the scan loop died — a VM trap, a VM that failed to start, an execution-budget exhaustion, or a panic — `null` while running or after a requested stop). `scan_period_ms` is the fastest task's interval — the cadence at which `scan_count` can advance — so a client judging "is this live data current?" can size its window from the project's own rate instead of a fixed guess: `interval_ms` has no upper bound, and on a 5 s-cycle project a 4 s-old value is the newest one that exists. It says nothing about how long a scan actually takes. `scan_overruns` counts missed scan deadlines since the program started (summed over units) and `consecutive_scan_overruns` is the longest streak any unit is currently on — the achieved cadence, which `scan_period_ms` cannot describe. The overrun log line fires once per unit and then suppresses itself, so before these there was no way to tell a runtime quietly missing every fourth deadline from one meeting them all; `watchdog_tripped` only covers the terminal case. A total that climbs between two polls means it is missing them now. `build_commit` and `build_rustc` are stamped into the binary at compile time — the source commit (suffixed `-dirty`) and the compiler — so a deployed runtime can say what built it; either is `unknown` when the build could not see a git tree and none was supplied. `latch_reason`, `failsafe_status` and `supervision` are the same as `/health`'s. `snapshot_tap` is the same object `/health` carries: read it before trusting `alarms_standing: 0`, because once the tap has ended nothing is evaluating alarms and `last_snapshot` stops moving. |
| `GET` | `/events` | SSE stream of bare `VarSnapshot`. Optional `?delta=true` enables [incremental delivery](#incremental-event-streams). |
| `GET` | `/logs?tail=N` | `{lines,dropped}` with the latest `tail` lines, default 200, retained up to 2000 lines and 4 MiB. `dropped` counts oversized events or lines skipped on contention, excluding normal eviction. Four concurrent responses. A fifth gets 429. |
| `GET` | `/logs/stream` | SSE stream of captured log lines. A named `lag` event reports the number skipped when the reader falls behind. Pair with `/logs` for recent history. |
| `GET` | `/discover` | Per-device connect reports + discovered EtherCAT topology. Powers `cs get edges/<n>/scan`. |
| `GET` | `/system` | Edge NICs / serial ports / arch, for authoring device configs against real edge facts. Powers `cs get edges/<n>/system`. |
| `POST` | `/pause` | Pause program execution with the same output semantics as `/api/runtime/pause`. Returns `{ mode }`. |
| `POST` | `/resume` | Resume free-running. Returns `{ mode }`. |
| `POST` | `/step` | Same debug rounds and output restrictions as `/api/runtime/step`. Body: `{ cycles }`. Returns `{ mode }`. |
| `POST` | `/write` | One-shot write of a variable. Body: `{ name, value: DebugValue, pulse_ms? }`. Returns the applied value and `sample_after`. Subject to the deployed project's `[governance]` (project.toml): `write_mode = "allowlist"` rejects writes to variables with no matching `[[governance.rules]]` entry (403), and a rule's `min`/`max` clamp the value (the response echoes the clamped value — a clamp is also logged and lands in `/audit` as `result: "clamped"` with both `requested` and `applied`, never silent). A write no honest clamp exists for is denied 403 instead: a non-finite packed value to a min/max-ruled REAL, or a rule range containing no representable value of the variable's type. The VM receipt's `undelivered_device` names one mapped output device with a known delivery issue at write time. For Modbus, an earlier rejection on an unrelated channel does not set it. A null result cannot confirm later delivery or actuation. |
| `POST` | `/force` | Pin a variable every cycle until released. Body: `{ name, value: DebugValue }`. Same precedence as the server route: applied before the program runs, so a program-written variable is overwritten by the program and the force never reaches the field. Force is the debug override: it **bypasses governance** by explicit decision (ADR-0002) and is never exported on any northbound surface. |
| `POST` | `/unforce` | Release a forced variable. Body: `{ name }`. |
| `POST` | `/inject-scan-stall` | Fault injection (test primitive): same contract as the server's `/api/runtime/inject-scan-stall` — stall `scans` scans by `stall_ms` each and trip the watchdog for real. Body: `{ stall_ms, scans? }`. |
| `GET` | `/audit` | The write-audit ring (bounded at 256, oldest first): every `/write`·`/force`·`/unforce` and each processed [MQTT write](edge-deploy.md#mqtt-publishing-and-writes) with `ts_unix_secs`, `origin` (the self-declared `X-IA2-Origin` label, `mqtt`, or `anonymous` — a label anyone who reaches the socket can claim), `http_origin` (the real HTTP `Origin` header of a browser-made request, e.g. the operator panel's own address; absent for curl, `cs`, the IDE server's proxy and MQTT), `op`, `name`, `requested` and `applied` values in [DebugValue format](#debug-values) (an `unforce` entry carries neither — there is no value to release to), and `result` — `ok`, `clamped` (governance altered the value; `requested`/`applied` show both sides), or the error text (denied writes are recorded too, with the denial reason; `applied` is then absent). A request the runtime has read is executed and recorded even when its client disconnects before the answer, so a write whose call timed out can still have an entry. In-memory only — cleared when the runtime process restarts (a redeploy restarts it), and under steady write traffic the 256-entry window covers only the recent past; `/history` restores persisted variable samples, never audit records. Also readable through the IDE as `GET /api/edges/{name}/audit` / `cs get edges/<n>/audit`. |
| `GET` | `/history` | Current recording, same query and response as `/api/runtime/history`. Live queries read memory. The JSONL writer can queue up to 512 rows or 32 MiB of sample buffers. A disk outage leaves in-memory trends available. Check `history_persist_dropped` for losses. |
| `GET` | `/history/previous` | Latest matching recording restored from [edge JSONL segments](edge-deploy.md#trend-recordings), with its own run-relative timestamps. Same filters. Returns 404 when none can be identified. |
| `GET` | `/alarms` | Live `AlarmState[]` for the deployed `alarms.toml`, standing-first. `/status` carries the `alarms_standing` count on the panel's existing poll. |
| `POST` | `/alarms/{id}/ack` | Acknowledge one alarm (operator action from the panel). 404 unknown id. |
| `GET` | `/alarms-journal` | Most-recent-first alarm event journal (`raised` / `acked` / `returned`). Query: `limit`. Within a sample, process events are appended in definition order, then device events in first-seen order. The response reverses that order. |
| `POST` | `/stop` | Request graceful shutdown. The response acknowledges the request. Check the process exit and final receipts. Exit 74 means the drain timed out, cleanup failed or a final RETAIN attempt lacked confirmation. |
| `GET` | `/api/hmi` | HMI screens deployed with the project as `[{ path, title, level }]`. The panel omits unreadable screens. The same 4,096-path and 64 MiB collection limits apply (413). Read-only — screens are edited in the IDE and arrive via deploy. |
| `GET` | `/api/hmi/{path}` | One screen's full `HmiDoc` JSON. 413 above 16 MiB. 429 on document read saturation. 400 if the screen name is not a valid slug (empty, an empty or `.`-prefixed segment, `\` or `:`; the body states the rule), 404 if the deployed project has no such screen, 500 if the deployed file exists but is not a valid `HmiDoc`. |

With `--static-dir` pointing at the built web assets the runtime also serves the
standalone operator panel. Both `GET /hmi` and `GET /hmi/` list the deployed
screens. `GET /hmi/{rest}` renders one (`/` redirects to `/hmi`). The panel is a separate vite entry
(`hmi.html`) that talks only to this runtime's own surface — `/events` for live
values, `/write` for confirmed actions, `/status` for the fault strip — so an
operator client needs nothing but a browser and this port.

Access from the dev machine: open an `ssh -N -L <local>:127.0.0.1:<runtime_port> <edge>`
tunnel (see `/api/edges/{name}/attach`) and hit `http://127.0.0.1:<local>/...`.


### Engineering-state observations

| Method | Path | Result |
|---|---|---|
| GET | `/api/runtime/engineering-state` | Selected project's bounded stored observation history; no bus access |
| POST | `/api/runtime/engineering-state/refresh` | Observe one device/slave using that project's existing running program, then persist evidence |
| GET | `/api/edges/{name}/engineering-state` | Edge observation history through SSH; unavailable when the runtime is stopped |
| POST | `/api/edges/{name}/engineering-state/refresh` | Same bounded observation through the edge proxy |
| GET | `/engineering-state` | Edge runtime's stored observation history |
| POST | `/engineering-state/refresh` | Edge runtime's explicit observation request |

POST body: `{"device":"motion/bus","slave":1}`. `slave` is the zero-based
bus position. Unknown fields and invalid targets are rejected. No values can be
submitted as device evidence. GET never starts a master, accesses devices or
creates an archive. Local refresh requires a running program belonging to the
selected project; it does not read another open project's hardware. Existing
SDO upload restrictions apply; this is not a PRE-OP startup or write interface.

GET returns `{schema_version:1,capacity:64,observations:[...]}` in oldest-to-newest
commit order. POST returns `{observation,saved,storage_error}`. HTTP 200 means the
observation attempt completed, **not** that every parameter was read or saved.
Check each parameter's `error_kind` / `error`, `complete`, and `saved` separately.
Missing or unsupported targets produce an archived failed attempt, with null
readings and retention `unknown`; `_sim` never supplies fabricated parameters.
400 = invalid target; 409 = no selected-project runtime or observation already
in progress; 503 = archive unavailable/corrupt before acquisition. Corrupt
archives are preserved. Disk failure after acquisition returns fresh evidence
with `saved:false`. A transport timeout has an unknown archive outcome; GET
history before requesting another refresh. Existing edge proxy status passthrough applies.

Each observation carries its ID, project name, runtime session, target, batch
start/end time, source, profile, raw parameter evidence and derived findings.
Each successful reading has actual vendor/product/revision/serial, upload time,
bytes and decimal-string signed/unsigned interpretations (lossless in JavaScript).
`data_type` selects the applicable scalar interpretation; position units remain
drive reference units. Times are Unix milliseconds; they are **not** the device's
internal sample clock. Reads are sequential, never an atomic multiword snapshot.
`identity_consistent` compares returned identities inside this batch only; a zero
serial gives `slot_and_model_only`, no identity gives `unknown`.

Only the exact observed SV660N vendor/product pair selects its H02-01 profile.
Other devices receive standard CiA 402 reads with retention unknown. Modes 1–3
produce `configured_absolute_unverified`, never `valid_absolute`. Mode 0 gives
`disabled_incremental`, mode 4 `single_turn_only`; encoder fault information is
reported separately and prevents a trustworthy absolute-reference conclusion.
Mechanical reference and bus continuity remain `not_verified` in this release.
No refresh grants motion authority, resets cumulative travel, changes parameters,
clears alarms, performs homing or restores a previous motion.

One batch per service is admitted before entering the scan-command queue;
individual uploads have a 500 ms wait and the read batch a 2.5 s budget. The
adapter retains its own mailbox exclusion, including canceled uploads. Disk work
runs outside the scan loop. The archive is an atomically replaced JSON file,
locked across processes, retaining the latest 64 attempts (maximum 4 MiB).
This is bounded diagnostic history, not a permanent audit journal. See
[engineering-state behavior and agent workflow](engineering-state.md).

### Read-only live CoE upload

| Method | Path | Result |
|---|---|---|
| GET | `/api/runtime/sdo` | Scalar SDO upload from the local running program's existing EtherCAT master |
| GET | `/api/edges/{name}/sdo` | The same operation through the edge SSH proxy; preserves edge status/body |
| GET | `/sdo` | Edge runtime endpoint (localhost only) |

All three require query fields `device` (configured device name), `slave` (zero-based
bus position, u16), `index` (decimal or explicit `0x` hexadecimal), and `subindex`
(u8). Unknown fields are rejected. No POST/PUT/download, complete-access, or
state-transition operation is provided. `_sim` returns unsupported; it never
pretends to return drive parameters.

A 200 response contains `device` and `upload`: address, exact little-endian
`bytes` (1/2/4/8 bytes), `unsigned`, `signed`, discovered vendor/product/revision/
serial identity, and `sampled_at_unix_ms`. Both numeric interpretations are
provided; the object dictionary defines the applicable one and scale. For 64-bit
values, use bytes in clients whose JSON numbers lose integer precision.

Only one upload may be outstanding per master, including after client cancellation.
The mailbox future is polled beside PDO exchange; neither PLC scans nor PDO cycles
await the transaction. Requests are not replayed after a bus re-walk. 400 = invalid
query, 404 = device/slave missing, 409 = unsupported/busy (also no local program),
502 = CoE/protocol failure including the drive abort detail, 503 = unhealthy,
reinitializing or ended session, 504 = timeout (one second handle resolution,
four seconds upload). A client timeout is not proof of a stopped transaction;
the lane remains reserved until the worker finishes/cancels it. Read requests
never enable a drive, reset faults, or modify outputs. Mailbox traffic still
consumes bus/CPU time; diagnose with drives disabled and monitor communication.

Examples:
`cs get runtime/sdo/bus/1/0x2008/1`
`cs --project demo get edges/edge-a/sdo/bus/1/0x2008/1`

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

### Bus-clocked scan diagnostics

The existing local runtime status and edge status surfaces include optional
`device_health[].cycle` for `scan_sync` EtherCAT devices. It contains period,
issued/committed/consumed counters, the first latched fault, and a bounded ring
of monotonic host-time events. Optional `handoff_timing` aggregates timings
over every accepted commit since the gate was created. `committed` gives its
coverage. A cycle fault sets `watchdog_tripped` and makes that device unhealthy.
Explicit program restart creates a new gate. See the field definitions in
the [cycle handoff contract](scan-cycle-handoff.md).

### Output inhibition and device acknowledgement

`watchdog_tripped` describes the run's monotonic normal-output inhibit, whether
requested explicitly, by the scan watchdog, or by an execution-budget fault.
`latch_reason` preserves the first cause. Neither field establishes that device
safe-value writes completed. The VM can continue evaluating after a latch.

`failsafe_status` is additive on IDE `GET /api/runtime/status`, edge `GET /health`
and `GET /status`, and `GET /api/edges/{name}/probe`:

```json
{
  "pending": ["coupler"],
  "acknowledged": ["sensor"],
  "unconfirmed": [{"device": "drive", "error": "protocol: safe write rejected"}]
}
```

It is `null` before any attempt, when the IDE has no running handle, or when a
probed older edge omits it. `pending` is published before awaiting an attempt;
a previous failure remains in `unconfirmed` while that device is being retried,
and clears only on acknowledgement. Rejection or panic remains visible in
`unconfirmed`. Results cover adapters owned by the run; configured devices that
never connected must also be checked in `device_health`. They are not confirmed
by an empty report. `acknowledged` is the adapter's documented acknowledgement,
not wire delivery or physical readback: EtherCAT acknowledges a cleared mirror
for a later cyclic exchange; OPC UA and CANopen attempt only explicitly
configured safe values, which need not be zero. Background reconnection and
initialization commands are outside the normal output-phase inhibit.

On Modbus Stop or Trip the adapter skips read-only channels and `hold`
outputs. It visits the remaining channels in declaration order. Consecutive
coils or registers can share a request up to the largest successful
multi-channel write of that kind on this connection. A reconnect clears
that history. Each 32-bit value still uses a single FC16 request. A
failed write can leave some outputs at their running values, even with
a responsive peer. Inspect the final receipt and independent feedback.
See [Modbus shutdown behavior](edge-deploy.md#shutdown-and-failsafe-evidence).

The engine's `latch_outputs_off` returns an error for unconfirmed devices while
keeping the normal-output inhibit set. A subsequent explicit call retries only
unconfirmed devices; it does not clear the latch or replace its first reason.
A successful retry returns `false` (the run was already inhibited). The alarm
supervisor does not introduce an automatic retry or re-arm policy. Runtime/CLI
status views show pending and rejected attempts separately from transport health.

## RETAIN recovery and persistence

Both binaries use `ia2_engine::retain`; no client infers recovery from logs
or from a running scan counter. The IDE's `/api/runtime/status` includes `retain`
for the queried project's last run, including after it faulted or stopped. The
edge's `/status` and `/health` include the same object, and edge probes preserve it.
An older runtime omitting it has **unknown** RETAIN health.

| Method | Path | Description |
| --- | --- | --- |
| GET | `/api/runtime/retain` | Project-scoped recovery decision and live persistence health; 409 before a run in this server session. |
| GET | `/api/runtime/retain/checkpoint` | Last durability-confirmed checkpoint and receipt from this run; 409 before one exists. Does not sample or wait for a write. |
| POST | `/api/runtime/retain/resolve` | Explicit stopped-run resolution, with expected source SHA256; 409 while a writer owns the file or the source changed. |

The edge exposes `GET /retain`, `GET /retain/checkpoint` and
`POST /retain/resolve` with identical bodies. Edge resolution can be used after a
recovery-denied start. Use a regular JSON file up to 16 MiB with
`--retain-resolve request.json` for
maintenance after stopping a healthy process. It compiles the project and takes
the same file lease without connecting devices or starting scans.

Schema 3 addresses retained variables by qualified scalar key. A fixed
ARRAY or nonempty STRUCT may combine BOOL, numeric and bit-string values,
including aliases and nested shapes. Every leaf must be supported. Use
individual keys in `required`, recovery lists and migration rules, e.g.
`main.bank[-1,2].points[-1]`. Signed coordinates identify source indices.
[Recovery and layout rules](retain-recovery.md) also apply inside FBs.

`RetainStatus` has `run_id`, `policy`, `attention`, `recovery`, and `persistence`.
`recovery` includes `kind`, `source_kind`, `admitted`, `writes_enabled`, `reason`,
`source_sha256`, `archive_path`, `resolution`, `restored`, `initialized`, `removed`.
Kinds distinguish `disabled`, `pending`, `first_start`, `restored`, `migrated`,
`cold_start`, `corrupt`, `unsupported_version`, `legacy_unverified`,
`identity_mismatch`, `layout_mismatch`, `read_failed`, `protection_failed`,
`writer_busy`, and `configuration_error`. Policy-authorized cold start retains
the original cause in `source_kind`; required data never silently takes defaults.
`attention` is the shared human-readable condition consumed by the UI and the
built-in `__supervision/retain` alarm (high, immediate, acknowledged independently).

`persistence` includes data/sample generations, `pending_age_ms`, `writing`,
`queued`, `last_replacement`, `last_durable`, `last_error`, `final_save`,
`max_loss_ms`, `on_loss`, and `budget_exceeded`. Receipts identify the run,
scan/generation, sample/completion wall times, checkpoint SHA256 and the storage
result (`replaced`, `durable`, `directory_sync_error`). A replacement without a
successful directory sync is never reported as durable. `pending_age_ms` uses
monotonic elapsed time since the first uncommitted scan or the last durable
sample; it is a conservative bound assuming every completed scan can change data.
It includes unsampled time and slow/failed writes. A sampling interval is not a
loss guarantee. Data generation counts completed scans across all PROGRAMs
plus accepted writes/pulse resets to retained slots (including while paused);
the display `scan_count` remains their maximum. `CheckpointExport` includes
`state`, `receipt` and `checkpoint_json`, the exact UTF-8 JSON bytes whose
SHA256 matches `receipt.sha256`. Consumers must hash those bytes rather than
reserializing the parsed object. Each host allows two outstanding checkpoint
responses independently of history queries. HTTP 429 means both slots are
in use. Checkpoint decoding rejects duplicate keys, including in legacy files.
Direct CLI checkpoint GETs allow 192 MiB for the full response and emit
validated JSON without reformatting. Other CLI calls retain the 32 MiB cap.
After Stop, the final receipt is `durable`, `unconfirmed`,
`failed`, `skipped` (aborted scan/disabled storage) or `timed_out`; `not_requested`
and `pending` describe unfinished lifecycle stages. A timeout keeps its receipt
even if a blocked syscall later finishes. The file lease outlives that syscall.

Resolution JSON contains `expected_source_sha256`, `action` (`cold_start`,
`discard`, `migrate`), `initialize_required` (default false),
`attested_source_identity` (nullable), and `rules` (default empty).
Missing-file resolution uses SHA256 of empty bytes. Every resolution archives
its source first; cold start/discard initializes current declaration defaults,
and `initialize_required=true` explicitly authorizes that for required data.
Discard only discards old RETAIN values from the replacement, preserving the
source archive; it never deletes history or engineering state. Migration rules
name `from`, `to`, `source_layout: {type_name,width_bits}`, and `conversion`
(`exact` or lossless `dint_to_real`). Every retained destination needs a rule by
default; `initialize_required=true` permits defaults only for unmapped optional
destinations during migration. Required migration destinations always need rules.
The `required` list lowercases the Unicode task instance separately from its
ASCII variable path. Migration rules use the exact lowercased keys.
Unknown schemas have no decoder. Schema 1/2 require an externally verified
`attested_source_identity` matching the destination and explicit source types.
The response includes the action, source/archive/checkpoint identity, storage
receipt and `restart_required=true`. Neither resolution nor resume clears an
existing runtime latch. Restart and recheck admission. A 200 with `durable=false`
reports a replacement with unconfirmed durability, not successful durable recovery.

See [RETAIN compatibility and operations](retain-recovery.md) for the project
policy, compatibility matrix and rollback instructions.

For rollback, an optional `migration_source_sha256` selects an already preserved
`retain-archive/<sha256>.json` as the migration source. It accepts only a verified
64-digit hex content address, never an arbitrary path. `expected_source_sha256`
still guards the current file. The result additionally reports
`replaced_source_sha256` and `preserved_current_path`; both the current and selected
source survive. `recovery.resolution` and subsequent checkpoint `resolution`
retain both hashes and the explicit action. The initial resolved checkpoint is
reported as `migrated`/`cold_start`; subsequent normal restarts are compatible
restores while preserving that lineage. `declaration_state` and `compatibility`
are the shared Rust target-descriptor/check functions for deployment consumers.

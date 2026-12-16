# RETAIN recovery and durable checkpoints

The shared engine admits recovery before connecting field devices. Failed
required-data recovery sets a runtime fault and the existing output inhibit;
resume/step cannot bypass it. A valid checkpoint and an explicitly permitted
first start need no per-restart acknowledgement. Runtime liveness alone is
never evidence that retained data recovered or reached durable storage.

## Project policy and identity

Declare the durable project's identity in `project.toml`:

```toml
[retain]
project_id = "9d7d8213-example-controller-application"
instance_id = "controller-01"
required = ["main_inst.total"]
allow_cold_start = ["missing"]
sample_interval_ms = 5000
max_loss_ms = 15000
on_loss = "inhibit" # "warn" reports/alarm only; default is "warn"
```

Choose and retain a unique `project_id` across application releases. Give
independently operated controller instances distinct `instance_id` values
(default `default` is suitable only for one instance). Copying an ID asserts
continuity: a display name is not identity. `content_sha256` identifies compiled
content for provenance, separately from the stable pair; it is not a blanket
compatibility gate. The active policy is returned in `RetainStatus.policy`.

An undeclared IDE run remains ephemeral and reports `disabled`. A persistent
edge run with retained declarations requires an explicit `project_id`; existing
projects are not silently assigned an identity from their name or directory.
Add the identity and deliberately migrate schema 1/2, or initialize current
defaults. This is a one-time legacy transition, not a repeated approval gate.
Unknown or misspelled policy keys are rejected. Required keys are qualified
`PROGRAM-instance.variable`, case insensitive, and must exist in the selected
run. Isolating a PROGRAM does not silently waive another required key.

`required` data must be present in a compatible checkpoint. Allowing cold
start for a condition does not waive that requirement. An explicit stopped
cold start can initialize required defaults with `initialize_required=true`.
If required defaults are not valid for the application, supply validated data
through migration instead. Initializers are application decisions, not proof
of physical machine state. Historical retained positions do not establish
mechanical coordinates or permit motion.

`allow_cold_start` may include `missing`, `corrupt`, `unsupported_version`,
`legacy_unverified`, `identity_mismatch`, and `layout_mismatch`. Only `missing`
is permitted by default. A policy-authorized abnormal cold start records the
original cause, archives the source and raises RETAIN attention; it is never
reported as a normal restore. I/O, lock, configuration and preservation failures
are not cold-start conditions and cannot authorize overwriting a source.

## On-disk and compatibility contract

Schema 3 carries `identity`, compiled `content_sha256`, wall-clock save time,
scan count, data generation, optional explicit-resolution provenance and a
sorted map of qualified variables. Each value has `{layout:{type_name,width_bits},
bits:"unsigned-decimal-u64"}`. JSON strings preserve all 64 bits through CLI,
HTTP and JavaScript without parsing displayed IEC values.

Supported elementary values are BOOL, SINT/INT/DINT/LINT, USINT/UINT/UDINT/ULINT,
BYTE/WORD/DWORD/LWORD, REAL and LREAL. A scalar alias resolves to its base
layout. A fixed ARRAY or nonempty STRUCT can be retained when **every**
leaf is one of those types. Arrays and structures may nest. The compiler
gives each leaf its own schema 3 key. A single STRING/WSTRING, whole FB,
enum, subrange, time or date field disqualifies the containing declaration.
Admission rejects it before any writer starts.

Each key starts with the PROGRAM instance. A private `VAR RETAIN` inside
an FB also includes every containing instance, even for FB arrays. For
example, `main.stations[-1,2].pieces` and `main.pieces` are independent.
FB arrays support those explicit fields, not retention of whole blocks.
See [the channel scenarios](../examples/native_channels/scenarios).

Use complete scalar keys in `required` and migration rules. For example,
`main.bank[-1,2].points[-1]` identifies one array element, and
`main.book.previous.trim.offset` identifies a field in a retained
structure inside an FB. Indices use signed source coordinates in
declaration order, without spaces. Reordering fields or adding earlier
rows preserves surviving keys. A change of leaf layout still requires
resolution. New and removed keys follow the same initialization and
archive policies as individual variables. See [the recipe example](../examples/native_recipes).

Keys lowercase the task instance independently of the ASCII variable path.
For example, `MÜHLE_ΟΣ.VALUE` in `required` names `mühle_ος.value` on disk.
Use exact stored keys for `from` and destination keys for `to` in migrations.
A migration always requires a rule for each required destination.
`initialize_required=true` during migration only allows optional destinations
to use defaults. Initializing required data explicitly takes a separate
`cold_start` or `discard` action.

A previous binary that ignored internal FB declarations has no state for
those keys. New optional fields start at their defaults. New required fields
deny restore until explicitly initialized or migrated. Review the reverse
change before rollback because a previous binary can drop the added keys.
Scalar bits are checked against their declared width. Legacy sign-extended
32-bit words are accepted when the high bits match the original signed
representation. The plan allows 131,072 entries and 16 MiB of qualified
keys. Checkpoints larger than 64 MiB are refused.

| Change or source | Automatic decision | Explicit handling |
| --- | --- | --- |
| No file, no required data, `missing` permitted | First start, initializer defaults | None |
| No file and required data | Denied, no scan/device connection | Verified initialization or migration |
| Same identities/types, different logic hash or initializer | Restore saved bits | None |
| Optional variable/PROGRAM added | Restore old qualified keys; initialize additions | Make additions required if defaults are invalid |
| Optional variable/PROGRAM removed | Restore surviving keys; archive original before writing reduced layout | Rollback can migrate from archived source |
| Variable or PROGRAM renamed | New qualified key initializes if optional; old key listed removed | Explicit complete mapping preserves renamed values |
| Same key changes type or width | Whole restore rejected before any VM write | Exact mapping or lossless DINT→REAL conversion |
| Different project/instance identity | Rejected | Cold start only if deliberately authorized; no cross-identity migration |
| schema 1/2 | Legacy-unverified, source preserved | Attest identity and each source layout from independent evidence; schema 1 sign-extends i32 (already truncated historical high bits cannot be recovered) |
| Corrupt JSON (including duplicate keys) / unsupported version | Rejected and archived before any writer opens | Deliberate cold start/discard; unknown versions have no migration decoder |
| Unreadable path, another writer, archive failure | Denied; no overwrite | Repair the specific storage condition and retry |
| Unsupported data shape | Configuration error | Remodel into explicitly supported scalars |

Migration `exact` preserves raw bits only for identical supported types and
widths. `dint_to_real` performs numeric conversion and refuses integers not
exactly representable as REAL. Other numerical conversions are not provided.
Migration is all-or-nothing; every destination needs an explicit rule by default.
No fuzzy name fallback can copy a single-PROGRAM value into a newly added instance.

## Original-file protection and operation

The edge retains its configured `--state-dir/retain.json` outside versioned
project releases. The IDE stores declared durable state in
`<project>/retain-state/retain.json`; deployment snapshots exclude that entire
local storage directory. Export checkpoints explicitly when composing a
migration package. History, alarm journals and engineering observations are
separate and are never deleted by RETAIN operations.

A cooperating process holds an exclusive OS file lock on the stable
`retain.lock` inode through recovery, periodic writes and final save. Do not
remove lock files to clear contention. Locks release after process termination;
a delayed blocking writer keeps its lock even if its owner stopped waiting.
The writer stages and syncs the complete file before testing the source
hash. Creation requires an absent name. On macOS and Linux, updates use
[atomic name exchange](https://docs.rs/rustix/latest/rustix/fs/fn.renameat_with.html)
and verify the displaced file as well. Use a local filesystem that supports
[RENAME_SWAP and RENAME_EXCL](https://raw.githubusercontent.com/apple-oss-distributions/xnu/main/bsd/man/man2/rename.2)
or [RENAME_EXCHANGE and RENAME_NOREPLACE](https://man7.org/linux/man-pages/man2/rename.2.html).
An unsupported operation fails the save. Other platforms check the source
before an ordinary rename and rely on the writer lock.

An edit detected after exchange fails the save. The writer attempts to
restore the displaced file if its own inode is still current. If that is
unsafe or fails, the error identifies a preserved temporary. Stop concurrent
writers, copy both files and inspect them before choosing a recovery source.
Never edit active storage. Readers can briefly observe a new file during a
rollback. An uncooperative process or power loss can interrupt this procedure.
Checks do not provide a transaction across independent writers.

A process killed around an exchange may leave a `.retain.json.*.tmp`
beside the checkpoint. IA2 reads only `retain.json` for recovery. Never
promote a temporary by modification time.

On Linux, versioned writes to RETAIN and engineering state first try
[an unnamed inode](https://man7.org/linux/man-pages/man2/open.2.html)
in the destination directory. A process killed during the data write
leaves no name to recover. After the last byte, IA2 uses
[`linkat`](https://man7.org/linux/man-pages/man2/link.2.html) through
its own open descriptor in `/proc/self/fd` to claim a private name.
Filesystems without this support and environments that restrict the link
use exclusive temporary creation instead. A data-write failure always
fails the save. Both paths use the same sync, guarded publication,
displaced-file check and directory sync.

On Linux and macOS, IA2 checks interrupted writes after admitting and
archiving the current checkpoint under the writer lock. For a change
between nonempty versions, the v2 name carries the intended SHA-256 in
lowercase hexadecimal and a second SHA-256 over the previous binary
digest followed by those 64 ASCII bytes. This identifies both directions
of a complete exchange. A zero-byte temporary can be reclaimed only
when the current file still matches the **previous** version. An empty
file displaced by the exchange stays available for inspection.

Older pair tags record the SHA-256 of both binary digests in ascending
byte order. These tags still require two complete nonempty files. They
also cover unchanged writes and names too long for v2. IA2 claims a fresh
name without overwriting another file, then rechecks both contents and
the claimed file's device, inode and link count before unlinking it.
A conflict leaves evidence for inspection.
This check identifies ordinary interrupted writes. It cannot authenticate
a writer with access to the state directory.

Recovery considers up to 4,096 directory entries, eight candidates and
128 MiB of candidate content before rechecks. First creation, legacy
names, unrecognized contents, partial writes, unidentified empty files, symbolic links and
multiply linked files stay in place. Archive files are never collected.
Keep space available for archives and review unknown files with the
writer stopped. Engineering observations apply the same rule under their
own writer lock with an 8 MiB candidate budget.

Before the first replacement of an existing checkpoint, retain its full source
under `retain-archive/<source-sha256>.json` with a metadata sidecar recording
source path, hash, reason and wall time. Required archive writes and directory
sync must succeed. The original is untouched on failure, and subsequent normal
Stop does not create a writer. Existing archive bytes must match their content
address. Archives survive restarts and support rollback; retention/pruning is
an explicit maintenance operation, not an automatic deletion policy.

Use `cs get runtime/retain --project NAME --server URL` and
`cs get runtime/retain/checkpoint --project NAME --server URL` for the declared
project. The export contains both a decoded state and the exact checkpoint
text. Direct `cs get` and `cs api GET` validate the response and preserve its
JSON representation. Save `checkpoint_json` as UTF-8 without adding a newline,
then compare its SHA-256 with `receipt.sha256`.
Resolve a stopped server run with the existing `cs api POST
/api/runtime/retain/resolve --from request.json` surface (see CLI help for the
body input). The body is defined in [the API contract](api.md#retain-recovery-and-persistence).
For a stopped edge process, the offline entry takes the same body and lock.
The request must be a regular JSON file of at most 16 MiB.

```sh
ia2-runtime --project-dir /absolute/project \
  --state-dir /absolute/install/state --retain-resolve /absolute/project/request.json
```

These paths are examples of explicit operator-selected locations. Keep local
review copies, requests and evidence inside the current project. A healthy
process must be stopped before this maintenance command; never run a second
fieldbus master. The command itself performs no device connections or scans.

Resolution returns its own action/receipt and requires restart. It does not
clear any previous fault latch or resume a failed operation. Expected-source
SHA256 prevents a stale request from modifying a newer checkpoint. Retrying the
same request after success conflicts with its now-changed source, rather than
silently applying it again. For first initialization without a file, use SHA256
of empty bytes (`e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855`).

A rollback to another schema-3-capable release uses this matrix. To restore
removed values, stop and migrate with `migration_source_sha256` selecting the archived source
and `expected_source_sha256` guarding the current checkpoint. The matching old
layout is compiled from the intended release and both sources are preserved.
A rollback to a pre-schema-3 binary is unsafe against live schema 3: that binary
can ignore and overwrite it. Keep the newer recovery-capable runtime or prepare
a separately reviewed legacy export and separate state directory. There is no
automatic downgrade writer.

## Persistence health and loss budget

The engine reserves three raw scalar buffers at startup. The scan copies
adjacent slots together. The writer converts them to named values in a
stable order, formats one JSON member per line and hashes the file off the
scan thread. Whitespace can change between versions. Always verify the
exact exported bytes.

One sample can wait while another is being written. The last buffer is
available for a final sample. A full queue skips a periodic sample. The
next interval samples current values. The scan never waits for storage. Data generation conservatively advances with every completed
scan across all PROGRAMs, plus accepted writes/pulse resets to retained slots
(display scan count remains the maximum). Paused writes also become pending
and are periodically saved; pause does not imply that VM data cannot change.

For a retained slot, periodic and final samples taken during a pending
pulse store its reset value (zero). A later accepted plain write cancels
the reset and is sampled normally. A force takes over when applied on
a scan. Registering or canceling a force while paused leaves the pending
reset intact. An earlier durable checkpoint remains unchanged.

The host publishes one immutable policy and recovery result per run.
Readers share the encoded lists. Generation, pending age and receipts
are sampled afresh. If the whole checkpoint is missing, the diagnostic
names the first required key and gives the count for a longer list.
`policy.required` preserves all submitted names. The final console
message includes the run ID, recovery kind, admission and persistence
receipt. Its delivery depends on the diagnostic queue.

The status separates sampled generation, replacement and durable completion.
The checkpoint export includes both parsed state and exact `checkpoint_json`
bytes. Verify the receipt SHA256 against those bytes when packaging a checkpoint.
Two exports can be outstanding per process. HTTP 429 asks the reader to retry
after one finishes.
The last durable sample's age includes time before sampling, queued time and
storage latency; 5 seconds is the default sample interval, not a maximum loss
window. Pending age stops only when all observed generations are durable.

`max_loss_ms` is an engineering budget, not a guarantee about a drive's cache.
With `warn`, overrun raises `__supervision/retain` and UI attention. With
`inhibit`, the scan also sets the existing output latch and schedules adapter
failsafe attempts. This decision is local to the scan and uses atomic counters,
so disk or HTTP status readers cannot delay it. The latch requires restart;
a later successful save does not automatically re-arm outputs. Adapter
acknowledgements do not prove physical safe state.

A file is fsynced before atomic rename. The separate receipt reports directory
sync success/failure. Existing `project::write_atomic` callers preserve their
historical best-effort directory-sync contract; RETAIN uses the new receipt and
never treats an unconfirmed rename as durable. A final sample is taken only from
completed, non-aborted scans, after which devices drain before the writer is
awaited. The final wait is bounded at two seconds and timeout is retained in the
API/log receipt; a blocked kernel syscall can outlive that timeout and keeps the
exclusive lease until it returns. SIGKILL cannot produce a final receipt.
Residual dot temporaries are ignored. Only the final write itself can report
`final_save = durable`. While paused, the last durable receipt and a failed
final attempt can share a data generation. Never infer success by comparing
generation numbers alone.

Check the IDE's `teardown.error` after `pending` becomes false. A failed
capture or write, missing directory sync confirmation or final timeout
also fails process shutdown for a run still owned by the host. The
standalone edge uses [exit 74](edge-deploy.md). An intentionally
discarded partial scan or a run with no writer reports `skipped`.
Neither case confirms a new checkpoint.

## Offline validation and remaining evidence

`examples/retain_recovery` proves permitted first start with `cs sim run`;
`examples/retain_required` proves missing required data faults before scanning.
The CLI e2e test uses fresh copies so persisted example state cannot make a
missing-data scenario pass accidentally. Rust tests cover compatibility,
64-bit slots, independent PROGRAMs, explicit migrations, source protection,
contention, a stalled writer, failure receipts and final timeout. The project
atomic-writer tests inject write/fsync/rename/directory-sync boundary failures.
`scripts/retain-process-regression.py` checks the original three failures using
actual device-free processes, periodic saves, SIGTERM, SIGKILL/restart, residual
temporaries, concurrent writers and directory permissions, saving all evidence
under an explicitly selected project-local directory.

These tests do not certify storage controller flush semantics, sudden loss of
power, NVRAM/UPS behavior, Linux scheduling or mechanical coordinate recovery.
Physical medium power-cut qualification remains separate. Integration 02 should
consume `RecoveryResult.admitted` and `RetainStatus.policy`; 03 should consume
`compatibility` and durability-confirmed `CheckpointExport`, rather than adding
another name/type compatibility algorithm.

# ADR-0003 · Compile and execute Structured Text inside IA2

Accepted for this implementation on 2026-12-13. This supersedes the
[previous compiler boundary](0001-ironplc-ia2-boundary.md). Hardware
qualification, language conformance and product comparisons each need
separate evidence.

## Decision

The workspace owns the parser, name resolution, type checks, code generator,
standard blocks, virtual machine, schedule, runtime host and language service.
A checkout builds with its Cargo lockfile. There is no compiler submodule,
external compiler process, generated parser download or alternate execution
path. A language-service process exists for each editor connection. Neither
compilation nor execution depends on a running editor.

| Component | Responsibility |
| --- | --- |
| `crates/st` · `ia2-st` | Lex and parse ST, index declarations, check types, lower to register instructions, execute one invocation and expose typed symbols. Safe Rust, with BLAKE3 for source identity, `memchr` for byte searches and `fpmath` for transcendental functions. |
| `crates/project` | Read the TOML, JSON and ST inputs. Coordinate IA2 writers with an advisory project read guard. An external filesystem editor can still race a build. |
| `crates/engine` · `ia2-engine` | Lower diagrams with line maps, build a `RunPlan`, admit recovery, bind tags and I/O, supervise scan execution and publish monitoring data. |
| `crates/http` · `ia2-http` | Apply request and origin policy, share bounded response buffers, serve SSE and shut down both listeners. |
| `crates/server` and `crates/runtime` | Host the same engine behind the IDE and edge HTTP contracts. The server manages project ownership and handover. The edge adds a persistent state directory and deployment-specific integrations. |
| `crates/lsp-launcher` | Serve JSON-RPC over stdio with full text sync, UTF-16 ranges, diagnostics, definitions, references, hover, completion and document symbols over saved project ST plus unsaved editor buffers. |
| `crates/cli` | Check and inspect offline with the same compiler. Issue live requests with explicit deadlines, bounded responses and no automatic write retries. |

Existing project files, the HTTP path grammar, field adapters, graphical
editors and the process-control library remain in use. There is one ST
execution model. LD, FBD and SFC emit inspectable ST before linking.
Diagram locations accompany source diagnostics.

## Compilation and identity

Each compiled program owns its debug information alongside its code.
Clients borrow the metadata and can share it, but cannot install metadata
from a different program. A write's address, public visibility and
representation must all come from the executing image. A prepared run
exposes read-only task, device, mapping and supervision views. Binding
consumes the admitted plan, including the file table used for diagnostics.

A runtime target has an instance and an ST path. Resolve each component
separately before looking up the unit and slot. The Unicode
[final sigma rule](https://www.unicode.org/Public/UCD/latest/ucd/SpecialCasing.txt)
can change the last letter of an instance if the entire dotted name
is lowercased together. Joining first made a rule for one instance
grant access to another. `project::tag_key` is the shared key constructor.
Full frames include instance row counts so clients can also check
qualified reads of tags normally published bare.

Parse each file independently and preserve byte spans. Position indexes
convert to UTF-16 at the API boundary. Resolve identifiers ignoring ASCII
case. During editor analysis the same lookup records the declaration
span for each bound use. Hover, navigation and reference queries consult
that immutable revision until the next edit. Ordinary check and build
requests do not construct the reference index. Reject duplicate declarations,
ambiguous entries, recursive calls,
invalid initializers and unrepresentable literals. A scheduled build also
checks unused library bodies. Each successful root marks the declarations
in its existing call work list as checked. A failed root cannot suppress
later diagnostics for those declarations. POUs and types share one name table.
A duplicate keeps both locations at the binding so an editor check
reports an ambiguous reference even through a chain of sibling calls.
Unrelated sibling bodies remain outside the buffer check.

At file admission the lexer takes the smaller of the per-file token
limit and the remaining project allowance. It charges the group once
when parsing finishes, including lookahead on a failed parse. If both
limits are reached at the same token, the file limit takes precedence.
An error in one file can leave the rest of the namespace usable. Exceeding
the project budget makes the whole namespace incomplete.

A [position index](../../crates/st/src/diagnostic/lines.rs) belongs to a
single source revision. The builder reads 16 bytes at a time, collecting
line starts and non-ASCII corrections in one pass for ordinary files.
A CRLF pair ends at LF even when split across two words. The CLI uses
the same rule for one-off diagnostics without building an index.
Line endings and Unicode text have independent density thresholds.
The builder keeps at most 65,536 entries in either sparse list. Denser
inputs use one bit per source byte plus a count per 64 bytes.
A four-byte scalar marks two UTF-16 units. The second
mark is inside the scalar, so an editor request there has no matching
UTF-8 boundary. Equally spaced marks reduce to a stride and count only
after the whole file has been verified. The language service prepares
these indexes when it accepts a revision so the first jump needs no
source scan. HTTP checks build an index on the first diagnostic.

The [navigation index](../../crates/st/src/navigation.rs) uses the linker's
actual bindings. Document queries seek to the requested file in the
ordered use sites. Reference searches combine that file with a sorted
list of cross-file bindings. Both lists observe link order when the
same site appears twice. The language service serializes positions, URIs
and labels directly from that revision. It finishes each bounded response
before writing the frame header. A query that exceeds the limit can
therefore return a request error on the same session.

HTTP checks retain 64 BLAKE3 digests of successful requests. Each key
includes the path, language, source bytes and the ordered sibling list
with length-delimited names and contents. The store rereads the files
under the project guard. On macOS and Linux a reader uses one directory
handle for consecutive siblings, opens each path component without
following links and checks the opened file before reading. A dangling
link at a preferred extension cannot select a different language.

The last eligible ST context also keeps declaration and name digests,
lengths and budget charges. No source, syntax tree or diagnostic survives
in this cache. For a single buffer, the parser checks trivia between
routines and can skip a byte-identical declaration at a verified token
boundary. A body edit can reuse other routines only if both revisions
are independent, including failed name lookups that might bind to an
omitted declaration. Count the entire previous link and the changed
roots against the work limit. Recheck in full on binding uncertainty,
a possible budget overrun or a full diagnostic list. When edits keep
changing a linked routine, a digest of its last byte range lets subsequent
requests go straight to a full check. This hint cannot authorize reuse.

A path-pinned buffer
with saved siblings can be checked locally only when those files still
match, their declarations cannot collide with or be used by the buffer,
and both sides contain routines without shared types or globals.

The IDE keeps one immutable compiled schedule for project validation,
start and simulation. Every request rereads the project. The cache key
covers the primary-file marker, the ordered paths, languages and content
revisions of all source files, and the complete task and instance lists.
Revisions use the same presence marker and authored bytes as the editor
ETag, including for diagrams and siblings excluded from an isolated build.
A miss runs the full compiler. For up to 1 MiB of ST after diagram
translation, the IDE keeps one revision of the input text. When a file
at the same position has identical bytes, the compiler reuses its line
index and content hash. File IDs, paths and declaration names always
come from this build. Larger builds skip this optimization.
A hit still binds operations, write rules,
RETAIN, device mappings and alarms from this request. No live cells or
validation outcome travel with the cached code. The edge and directory
runner prepare their own plans without a process-wide cache.

Each language service session owns one read-only project snapshot. The
parser borrows the saved source bytes. Opening or closing a saved file
changes which trees the linker sees. Open documents always spend the
source budget first. If the total including hidden files would exceed
that budget, repeat the parse over just the visible documents. On a
group limit, discard the index and report the first failing position.

For disjoint routine names, the linker can reuse the part of the index
produced after checking open roots. The names in the open buffers and
the set of bodies already visited must match. Reuse also requires that
the saved pass succeeded without looking up an editable declaration and
that its exact expansion and RETAIN costs still fit. The linker checks
shared types, enumerations, globals, configurations and conflicts together
on every edit. Both paths use the same resolver and preserve source order
for navigation.

A POU with up to 24 declarations, counting the function result, uses
a contiguous scope during lowering. Larger or unsized scopes keep a
randomized hash table. An aliased argument replaces the original binding
only in its own invocation. Neither representation escapes into the VM.

Link each distinct scheduled PROGRAM once. Instructions and source indexes
are immutable and share storage. Each instance starts with its own cells,
text buffers, return stack, timers and retained paths. A call path of
depth N needs N − 1 return addresses. Programs without calls reserve
no stack storage. A function resets locals on entry. Nested FBs keep
private state. `VAR_IN_OUT` binds to
an addressable value of matching type. Its storage identity
specializes the call target. `VAR_IN_OUT CONSTANT` preserves read-only
access even if the caller supplied a mutable variable. `VAR_INPUT CONSTANT`
remains a run-time input. Matching subranges compare their base types and
both inclusive bounds. Call resolution and longest-path checks
happen before execution. The VM needs neither a name table lookup nor
a parser for normal arithmetic or branches. A CASE expression runs once.
A jump table uses at most four slots per label. If single values are
too far apart, divide their offsets by the greatest common divisor.
A selector between slots or at a missing label takes the default branch.
Ranges and irregular labels that still exceed the table budget use binary
search. The [classification scenario](../../examples/native_st/scenarios/classification.toml)
exercises signed labels across zero, both kinds of gaps and the ULINT
upper boundary.

Lower common arithmetic operands to typed operations once. Evaluation
and constant folding share one scalar implementation. Pack three adjacent
scalar copies into one dispatch, in order, while retaining all original
entry points and charging all three moves. A jump into the group still
executes the correct suffix.

When an index calculation immediately precedes a read through that
address, dispatch them together. Compute and store the checked address
first. Charge the read separately at its original source location.
This also preserves the captured address if another instruction needs it.

A `FOR` loop assigns its initial counter, evaluates the inclusive limit
and step once, then tests the [direction of the step](https://content.helpme-codesys.com/en/CODESYS%20Development%20System/_cds_st_instruction_for.html)
before executing the body. All three operands must fit the counter type.
The step must be nonzero. Constants are checked during compilation,
dynamic values at entry. `CONTINUE` reaches the checked increment. `EXIT`
leaves the counter untouched. The increment uses a wider integer and
faults if the result would wrap. The fused back edge charges both the
increment and the next comparison. See the [traversal scenario](../../examples/native_selection/scenarios/traversal.toml).

A counted integer loop can use the [sum of an arithmetic progression](https://llvm.org/docs/doxygen/classllvm_1_1SCEVAddRecExpr.html)
when the entire body only adds or subtracts a fixed operand or the
counter itself. Recognition requires direct operands of one width, a
distinct accumulator and no other observable stores. The VM checks the
actual trip count and the final counter before taking this path. With
`MOD` it additionally checks a nonzero invariant divisor, a consistent
dividend sign and bounds on the sum *before* each remainder. Ordinary
integer addition wraps at the original width. The arithmetic uses i128
with at most ten million terms of at most 64 bits each. A failed check
runs the original loop. A successful reduction charges the original body
and both back-edge operations for every iteration. See the
[totals scenario](../../examples/native_selection/scenarios/totals.toml).

A second [loop optimization](../../crates/st/src/sweep.rs) recognizes
scalar fills, transfers between disjoint rows, index ramps
and wrapping integer sums or differences. It also handles
[`output[i] := input[i] * gain + bias`](../../examples/native_bulk/pous/calibration.st)
when both coefficients stay fixed throughout the loop. The source and
destination must be disjoint or refer to the same element on each
iteration. The compiler excludes aliases through the counter or any
destination element. The VM uses the scalar multiply and add separately,
preserving the intermediate REAL rounding. It checks both array bounds,
the final counter and aliases before writing. For a nonzero step in either
direction it checks the first and last *visited* elements. The inclusive
limit need not be one of them. For example, `0 TO 8 BY 3` visits 0, 3 and
6 and leaves 9 in the counter. A transfer records just the selected
destinations in the copy log. Floating-point reductions stay in source
order. The alias checks
serve the same purpose as [vectorizer dependence checks](https://llvm.org/docs/Vectorizers.html).
Each optimized loop still spends its full instruction budget. On a
failed check the original body runs, preserving fault locations. See
[the bank example](../../examples/native_bulk/pous/sweep.st).

For a longer numeric body the [planner](../../crates/st/src/sweep/batch/plan.rs)
can prove that successive indices are independent. Only direct accesses
to `DINT`, `REAL` and `BOOL` elements using the same `DINT` counter
qualify. Array spans must be identical or disjoint. Even a scalar bound by
`VAR_IN_OUT` must be outside those spans. Every scratch read needs a
definition in the same basic block. Unresolved aliases, unsupported operations
and loops exceeding the fixed plan limits keep their original instructions.

The planner can combine adjacent wrapping DINT sums and products.
It counts uses, including the final array stores and inputs to REAL
reductions, before removing an intermediate. A single uniform addition
to an integer sum can multiply the value by the number of active lanes.
A signed remainder still needs each lane's contribution. None of these
rewrites can cross a branch or change the instruction charge.
The [interleaved rack](../../examples/native_bulk/scenarios/interleave.toml)
checks a partial group, a reversed stride and a weighted checksum that
overflows a DINT.

The [VM](../../crates/st/src/sweep/batch.rs) evaluates up to 64 indices at
a time. Each VM with at least one such loop reserves a 12 KiB data frame
and 5,184 bytes of branch masks at startup. All loops in the VM reuse this
storage. The first edge into each join replaces its mask, even when no
lane takes that edge. Other edges merge their lanes into that mask. Every
group visits every edge and the planner proves every live operand has a
definition. Contiguous ascending indices use slices. Other steps load and
store individual elements in loop order. A short final group reads and writes
only its live elements. Inactive lanes contribute no reduction terms or
instruction charges. A lane skips at most 80 instructions, counted in one
byte. Each group pays for the exact paths taken, including loop increments
and comparisons, before any group result is stored. Integer deltas wrap at 32
bits. Signed remainders stay in order unless the same range proof as above
permits one final remainder. A REAL sum always adds one term at a time in
loop order, including [descending interleaved inputs](../../examples/native_bulk/scenarios/interleave.toml).
Loops shorter than eight iterations use the scalar path. A step wider
than the register space, an invalid bound, a possible zero divisor or
a final counter overflow sends
the whole loop through the original instructions. See the
[filter scenario](../../examples/native_bulk/scenarios/filter.toml) for
negative indices, aliasing, wraparound, REAL rounding, changing window
lengths with CONTINUE, and a divisor fault.

Compiled instances share one immutable image. Rust clients borrow its
slot bindings through `Program::debug()`. Cloning the table for inspection
cannot detach it from the instructions that use those slots. The compiler stores long
zero-filled array tails as gaps between initialized regions. Bounds,
expansion budgets and register numbers include every logical cell. A
nested initializer that needs contiguous storage expands the defaults
once. Each VM fills its own contiguous cells before the first scan.
Restoring a temporary array visits only the regions that intersect it
and fills the gaps in place without allocating.

The compiler intersects both operands of a direct copy with the original
write ranges in the program, including public writes and RETAIN restoration.
All plans use the same unmodified instructions. A budget proportional to
the logical image and instruction count bounds this analysis. Copies
outside that budget execute in full. A direct copy can omit equal,
invariant ends. For a large sparse block the compiler keeps a bounded
list of fixed offsets writable on either side. Every capture refreshes
these offsets from the source, including when another branch skipped an
earlier capture. A 256-address ring also records indexed scalar writes
to either side. Each copy instruction has an independent cursor. If the compiler
proves both initial images match bit for bit, the first assignment can
replay stores since startup. Otherwise it copies the entire block once.
A stale cursor or a combined count of fixed offsets and logged writes
greater than the smaller of 256 and one twelfth of the width triggers a full copy.
Repeated stores to the same index count separately. A sweep wider than
the ring invalidates all cursors. Computed block destinations, overlapping
regions or excess analysis cost keep the original move. Both optimizations retain
the original instruction location and charge the full logical width to
the watchdog. See the [bulk example](../../examples/native_bulk).

Use `tasks.toml` for periodic project scheduling. Repeated task or instance
names, missing tasks and zero periods are errors. Multiple instances
allow `VAR_GLOBAL CONSTANT` and reject mutable globals. A single-source
compatibility entry may select a PROGRAM with a
CONFIGURATION. Direct `AT %...` addresses are rejected. Use `iomap.toml`.
Scheduled validation checks actual slots, direction, device channels and
exact alarm names. A single-PROGRAM debugging session can have a smaller
scope. Its success alone cannot validate the schedule.

## Execution

For HTTP work the blocking queue holds a weak ticket. The request owns
the closure, including any project permit, until a worker claims it.
A one-second dispatch deadline can withdraw an unclaimed ticket. Work
that has started retains its permits and returns the actual result.
This distinction matters because [Tokio cannot cancel a running blocking
task](https://docs.rs/tokio/latest/tokio/task/fn.spawn_blocking.html).
Mandatory adapter cleanup does not use the request queue.

The compiler prepares bindings, retained slots and debug metadata before
the server takes the run slot. The scan owner starts only after the previous
run has drained. It admits RETAIN before opening any device. A configured
writer has its own thread. Thread admission failure releases the file lease
and fails the run. The writer reports completion after releasing the lease.
Device-free runs have no I/O worker. Other runs keep adapter pollers on
a [separate executor](https://tokio.rs/tokio/topics/bridging) driven by one
fallible OS thread. Failure to start that thread precedes all connections.
Stop during discovery cancels the initial TCP Modbus seed read, skips
subsequent devices and cleans up every acquired adapter. Latches and
final safe-value attempts reuse that executor. Each in-flight attempt
owns its adapter until the attempt ends or that owner cancels it. A
deadline cannot skip the final close. The IDE records the stopped run's
receipt separately from the live slot. It waits for adapter owners and
late reconnects before admitting a replacement.

The host [console queue](../edge-deploy.md#diagnostic-logs) uses
[nonblocking sends](https://doc.rust-lang.org/std/sync/mpsc/struct.SyncSender.html#method.try_send).
Only the console thread writes diagnostic events to the process pipe.
The latch dispatches adapter work before logging its reason. Adapter
receipts are recorded before logging the attempt.

Linux timer and synchronized scan threads have separate [opt-in scheduling
settings](../edge-deploy.md#experimental-scan-diagnostics-offline-preparation).
For an explicit round-robin request, the kernel must report both the
requested priority and [reset-on-fork](https://man7.org/linux/man-pages/man2/sched_setscheduler.2.html).
This prevents new descendants from inheriting the real-time policy.
The host keeps the same task ordering and deadline accounting.

The scan thread uses one interruptible timer when running and paused.
Pausing suspends program execution, not write acknowledgements or pulse
deadlines. Pending commands can exhaust the device-free allowance just
before its next 1 ms window. Using a second, [millisecond-granularity
sleep](https://docs.rs/tokio/latest/tokio/time/fn.sleep_until.html) there
can add another millisecond to a write. Both modes keep the same native
wake permit, admission limits and timer failure policy. The asynchronous
wait remains available for simulated clocks and ordinary fallback.

The scan thread drains a bounded command batch, reads inputs, applies
forced cells, executes due units in ascending priority and declaration
order, then publishes the configured outputs. ST can overwrite a force
within an invocation. Unrelated PROGRAMs do not share data images. An
ordinary deadline advances from the preceding deadline. Every program
of a [task](https://content.helpme-codesys.com/en/CODESYS%20Development%20System/_cds_f_task_configuration.html)
uses the same release time. Only the last program advances it. If the
deadline has passed, the task waits one period from that completion.
Advancing each instance independently used to split a single task after
an overrun. A snapshot or checkpoint could then contain different rounds
of the same task. See [the two-program scenario](../../examples/native_tasks).
Different tasks keep independent clocks even at the same period and
priority. Per-instance statistics and watchdog streaks remain separate.
Synchronized I/O uses the
configured device cycle and refuses a silent fallback. Timer diagnostics
distinguish dispatch delay from the time actually spent executing the round.
[Platform waits](../edge-deploy.md#experimental-scan-diagnostics-offline-preparation)
can change scheduling latency without changing the overrun threshold.
After four consecutive misses by one instance, its next deadline also
limits the start of each ordinary output call. The operation queue uses
the same check for ordinary command issue and readback. The Stop path
remains independent. This avoids sending a
known-late value while preserving the completion sample. It cannot
retract an earlier call or make multiple channel writes atomic. The
[loopback check](../../scripts/acceptance_watchdog.py) records scan numbers
at the peer and counts resets independently of the runtime receipt.
When the fifth consecutive miss inhibits outputs, the writer copies those
five entries from its timing ring before the next slot can turn over. Later
periods cannot overwrite this evidence. Command, latch and buffer receivers
use one immediate poll. Tokio's [try_recv implementation](https://docs.rs/tokio/1.52.3/src/tokio/sync/mpsc/chan.rs.html#424-471)
can park a thread waiting for a preempted producer to finish a send. The
control paths notify the scan after sending. A recycled buffer can be
picked up on the next capture.

The runtime resolves operations, aliases, write limits, force targets,
physical routes and retained slots to instance and cell identities.
A complete invocation is the boundary for publishing its result. A trap
retires the affected VM and ends the run. No snapshot or final checkpoint
is produced from the incomplete invocation. A successful earlier unit or
a physical write already issued cannot be rolled back. A stop request,
an output inhibit and confirmation of a physical safe state are distinct
events. See the [cycle contract](../scan-cycle-handoff.md).

Both snapshot and RETAIN capture write each planned word range during
activation. A zero allocation can otherwise defer work to the first timed
write. Only a complete read can publish or persist the buffer. Gaps reserved
for text tags remain zero. The OS can still reclaim pages later.

A pool of four raw frames (two for a two-slot broadcast window) feeds
the rendering worker. A pending frame keeps its buffer, even if the worker
has yet to run. A full pool drops the capture and advances the sequence.
The scan
copies adjacent public cells in contiguous ranges. Text, private fields
and instance boundaries break a range. A text sample copies the actual
contents, never a handle. Input quality has its own vector. The renderer
reuses immutable rows when raw bits, exact text and input quality agree.
Compiled scalar symbols and changed rows borrow the same static IEC
type names. Only user-defined type names need owned strings.

[Incremental SSE](../api.md#incremental-event-streams) uses a full base
followed by indexed replacements. This applies the [key and delta frame
pattern](https://reference.opcfoundation.org/specs/OPC-10000-14/7.2.4.5)
to IA2 JSON. It does not implement OPC UA PubSub. Subscriptions keep only
the run and last sequence. Each full or incremental encoding is shared
across readers. The
[response body](https://docs.rs/bytes/latest/bytes/struct.Bytes.html#method.from_owner)
holds the buffer reservation while any reader still has bytes queued.
This reservation covers user space. On macOS simultaneous full snapshots
also exhausted kernel packet buffers and caused `ENOBUFS` during writes.
Both hosts request a 256 KiB
[send buffer](https://docs.rs/socket2/latest/socket2/struct.Socket.html#method.set_send_buffer_size)
on each [accepted socket](https://docs.rs/axum/latest/axum/serve/trait.ListenerExt.html#method.tap_io).
Keep one pending snapshot for each SSE broadcast channel. A late client
can skip superseded readings and resume with a complete sample.

Each sample can hold one compressed image per JSON representation.
Two background workers at most compress payloads of at least 16 KiB,
with a separate 64 MiB reservation pool for compressed images. Readers
share the [flushed DEFLATE block](https://docs.rs/flate2/latest/flate2/write/struct.DeflateEncoder.html#method.flush_finish)
and its CRC. For full samples of 256 KiB to 8 MiB with at most one
changed row per eight, each run retains one previous image and its raw
source. Compare 64 KiB pieces from the end so variable-width leading
timestamps do not move every boundary. Reuse only byte-identical pieces
and their checksums. These buffers count against the same pools as
in-flight responses. Each connection adds its own envelope, using
[stored blocks](https://www.rfc-editor.org/rfc/rfc1951#section-3.2.4)
for metadata and small events, and combines checksums in delivery order.
A single [gzip member](https://www.rfc-editor.org/rfc/rfc1952#section-2.3)
per stream supports browsers that reject trailing members.
There is no compressor per socket and no wait for another event to flush
a snapshot. Congestion in the compression pool falls back to stored
blocks on open streams. The scan thread does no compression.

The IDE keeps one shared window for ordered HTTP reads. The run's
broadcast queue holds 2 to 64 frames, sized against a 16 MiB estimate
for public variables. The window uses one eighth of that depth, with
a minimum of one frame. It shares immutable rows and both encodings with
SSE. Only the forwarder updates the window. No subscriber can delay
the scan or extend the window. A scenario opens a negative assertion on
the latest eligible sample, then requests the next retained sequence.
It fails on any discontinuity. The CLI serializes borrowed samples to
a buffered file and flushes each line before reading another frame.
The VM may keep executing with normal outputs inhibited. The CLI checks
the latch at the end of the scenario and again after device cleanup.
The final receipt records the first cause, including a trip during the
last scan before Stop took effect.

A process alarm can reuse a settled result only while the sampled
[Arc](https://doc.rust-lang.org/std/sync/struct.Arc.html#method.ptr_eq)
is identical. Matching bits alone never bypass evaluation. A sequenced
frame without a delta takes the full path. So does a delta at least
half as large as the process rule set. The change count only selects
whether to retain inputs. The engine never relies on a list of changes
to decide that a particular rule can skip evaluation. A pending
delay always advances on scan time. The engine consumes device health
on every sample and appends simultaneous device events in order of
registration. Journal time remains wall time. See the
[alarm scenario](../../examples/native_alarms/scenarios/boundaries.toml).

State changes and mutations flow in a separate queue from snapshots.
Each recording has a run ID. The historian seals the last sampled window
at registration, before the new run can publish or reject its first scan.
Both current and archived queries pin a view and release the lock before
bucketing. Writers compare immutable snapshot references with the
last sample they retained. A publisher's change list can span a
different interval. Every sample keeps its timestamp, including
repeated payloads.

For at least 2,048 ordered numeric columns with at most one edit per
64 columns on average, the writer can share unchanged 256-cell pages.
It pins just one source image and checks every reference. A change to
a name, a missing value or an excess of edits takes the regular path
through the column index. Each row holds its own page references, so
discarding older samples needs no reconstruction. The point budget
and disk queue charge shared data in full. JSONL rows remain self-contained.

Small groups of 16 samples are packed by tag for long queries. This copy
is limited to 256 KiB, and a constant group stays shared. A column can
first appear mid-run. Missing and non-finite cells produce no numeric point.

The two recordings share a [point budget](../api.md#runtime-history--alarms).
On disk each row carries its run ID and project scope. Recovery reads the
newest complete lines first and stops at the previous clock boundary or
the sample limit. The writer only publishes a new segment after its first
complete line. Only the current feed drives alarms and HMI backfill.

Disk history and retained checkpoints have independent,
bounded queues. Three preallocated RETAIN buffers cover a writer, a
queued sample and the final sample. Both hosts consume the typed layout
built during compilation. The scan copies runs of adjacent slots in VM
order and applies reset values for currently pending pulses. The writer
uses a precomputed permutation to visit these words in lexical key order.
Each confirmed export is immutable. [Sole ownership](https://doc.rust-lang.org/std/sync/struct.Arc.html#method.into_inner)
lets the writer reuse a replaced map and its byte buffer without waiting
for readers. A failed save leaves the previous confirmed export intact.
The checksum covers the exact bytes saved. Only the outcome of the final
attempt can confirm a final save. Both hosts include a failed or
unconfirmed attempt in the same teardown report as device cleanup.
The edge reserves exit 74 for unconfirmed shutdown so its service
manager can hold the stopped state. Reader lag and storage failure have
observable counters or receipts. See [API details](../api.md) and
[recovery](../retain-recovery.md).

### Fault locations

The VM already keeps a PC and a stack of return addresses. On interruption
the engine resolves the PC and the instruction preceding each return
address. The compiler assigns operation spans to calls, conversions,
subscripts and arithmetic. File-local declaration starts resolve the POU.
The same graphical translation provides diagnostic and run locations.
The compiled file table keeps the authored ETag, including for diagrams.

The host publishes this immutable result before notifying observers of
the terminal fault. The IDE stores it on the matching run through teardown.
The VM reads only the operands of a failed check or arithmetic
instruction known to trap before writing its destination. The operand
display is computed on failure, even if the destination aliases an
input. No register capture is needed during normal dispatch. For
integer checks it uses the original selector type for MUX and
computes the attempted next FOR counter in i128. The terminal reason
distinguishes a failed check from an interruption before the check.
A second invocation cannot replace that reason. No partial image is
published. Virtual execution owns its report independently.

### Per-instance measurements

The [timing reader](../../crates/engine/src/runtime/timing.rs) retains
the last 1,024 completed invocations of each instance and one spare
slot. The scan thread reuses its existing timestamps. It writes the
spare slot and publishes the completion number with a release store.
An [acquire load](https://doc.rust-lang.org/std/sync/atomic/enum.Ordering.html#variant.Acquire)
of any reused field must also observe the intervening publication on
the subsequent count check. A changing count invalidates a copy.
Queries retry at most four times, then report an unavailable reading.
A read holds only the timing data. It cannot keep a run alive.

The HTTP worker computes nearest-rank quantiles. No sorting, heap
allocation, network I/O or waiting for readers occurs on the writer
path. The [API](../api.md#scan-timing-by-instance) separates delay
before dispatch from the dispatch duration. Debug steps participate in
the measurements. Use an uninterrupted running interval for comparisons.

### Logical time

`RunPlan::simulate` takes ownership of a prepared plan. It reuses the
live host's VM construction, priority order, pulse deadlines,
write policy, scan budgets and alarm transitions. The caller supplies
scenario data and a cancellation flag. A private clock jumps to the next
release or observation deadline. All instances due together must finish
before a comparison sees the release. Timers receive elapsed logical
microseconds. Host time bounds the work. Cancellation or a host time
limit cannot stand in for a fault in the PLC program.

Virtual tasks start at zero and never skip a release. A min-heap keeps
one next deadline per distinct period. Each period owns a bit set of
positions in the host's sorted invocation list. At a deadline the runner
unions the due sets and visits their members in that order, including when
several periods coincide. It never scans a bank of idle tasks just to find
the next one. Live tasks retain separate clocks because a late dispatch
can change one task's phase independently of the others.

The runner opens no adapter and starts no checkpoint, publication or
command loop. An explicit EtherCAT `_sim` model owns its image and gear
state. It consumes the previous outputs through each observation time
before the next PLC release. The live simulator adds synchronization and
a worker when needed. Both use the same indexed channel layout, PDO codec
and gear engine. `cs sim run --virtual --project-dir` uses the same
admission and engine locally. HTTP admission additionally limits
concurrency and request size. Optional recording resolves tag names once
and samples after a whole release. A slower task contributes a null cell
between its scans. See [virtual scenarios](../api.md#virtual-scenarios).

## Dialect and limits

The [IEC 61131-3 publication](https://webstore.iec.ch/en/publication/68533)
defines a broader language. This implementation covers a tested subset.
It accepts PROGRAM, FUNCTION, FUNCTION_BLOCK, scalar declarations,
aliases, enums, subranges, structures, arrays with checked indices,
conditionals, CASE, loops and early exits. The ten built-in blocks
are TON, TOF, TP, R_TRIG, F_TRIG, SR, RS, CTU, CTD and CTUD.
Each block keeps its own state. The first low input leaves
[F_TRIG](https://infosys.beckhoff.com/content/1033/tcplclib_tc2_standard/74390027.html)
low. Timers use scan time, including the gap between calls. They compare
whole elapsed milliseconds with the current `PT`, clamping negative
presets to zero. TON reevaluates that comparison while `IN` stays high.
TOF and TP finish a pending interval once. A [TP preset change](https://www.fernhillsoftware.com/help/iec-61131/common-elements/standard-function-blocks/timer-pulse.html)
can shorten or extend a live pulse. A low input clears TP.ET once the
pulse ends. See the [transition scenario](../../examples/native_blocks/scenarios/transitions.toml).

`SEL` evaluates only the selected alternative, consistent with the
[documented selection semantics](https://content.helpme-codesys.com/en/CODESYS%20Development%20System/_cds_operator_sel.html).

The [selection fixture](../../examples/native_selection/pous/main.st)
also exercises `AND_THEN` and `OR_ELSE` (short circuit), `AND` and `OR`
(eager), and `MUX(K, IN0, IN1, ...)`. The selector executes once, before
the selected input. All alternatives undergo static checks, including
constant expressions. Simulation and edge execution both use this rule.
`MUX` requires identical input types. Invalid constant indices fail the
build. A live index outside `0..n` faults with `OutOfRange`. Ported
programs relying on [CODESYS selecting the final input for a large K](https://content.helpme-codesys.com/en/CODESYS%20Development%20System/_cds_operator_mux.html)
must limit it explicitly.

`EXPT` returns a [floating-point power](https://content.helpme-codesys.com/en/CODESYS%20Development%20System/_cds_operator_expt.html).
Integer-only inputs to `EXPT` compute in LREAL. The infix `**` with
two integer operands retains IA2's wrapping integer result and rejects a
negative exponent. Floating powers of zero with negative exponents fault.
A finite LREAL outside the finite rounding range of REAL cannot be
narrowed to infinity. Other IEEE arithmetic can produce non-finite
values, for example the square root of a negative REAL.

Constant folding and execution use the same Rust [math functions](https://docs.rs/fpmath/0.2.0/fpmath/)
for logarithms, trigonometry, exponentials and floating powers. These
operate in binary64 and round once to the declared destination precision.
Ordinary REAL addition, subtraction, multiplication and division still
round in binary32 at each operation. A host math library can differ in
the last bits. Check numeric thresholds when migrating a program.

For `MIN` and `MAX` a number wins over a single NaN and negative zero
sorts below positive zero. A new NaN from arithmetic or a change of
precision has the bits `7fc00000` for REAL or `7ff8000000000000` for
LREAL. This avoids depending on [platform choices of sign and payload](https://doc.rust-lang.org/std/primitive.f32.html#nan-bit-patterns).
Raw transfers and same-type copies preserve the original bits. In an
array scale the product is private and adding the bias preserves a NaN.
Encode once at the visible store while keeping separate multiplication
and addition roundings. The
[calibration scenario](../../examples/native_math) also checks recovery
from an invalid reading. This policy does not guarantee correct rounding
of every transcendental function for all possible inputs.

For finite REAL and LREAL operands, [conversion to BOOL](https://infosys.beckhoff.com/content/1033/tc3_plc_intro/2529047435.html)
returns FALSE for either signed zero and TRUE for every other value.
Conversion to an integer rounds to nearest with ties to even. Both
conversions reject non-finite inputs. The selector scenario checks
constant folding and live conversions.

No IL, CFC, OO extensions, universal PLCopen interchange or target-specific
native machine code is claimed.

Within a compiled image, scalar literals with identical raw bits share
one read-only cell. Type information stays on each use. Declared variables
and constants, text buffers and the scratch space used to evaluate
initializers have their own storage. A fixed array subscript changes the
address directly. A dynamic subscript computes a checked address in a
private cell. Both paths subtract signed lower bounds in 128 bits before
converting to an offset. See the [mixed subscript scenario](../../examples/native_data/scenarios/transfer.toml).

Arrays and structures without FB instances support nested defaults,
partial initializers, repetition such as `[2(4), 3(-1)]`, checked indexing,
assignment, temporary storage, by-value pins and function results.
Structures must refer to the same declaration. Fixed arrays must have
matching dimensions, bounds, element type and text capacity. A [reference argument](https://content.helpme-codesys.com/en/CODESYS%20Development%20System/_cds_vartypes_var_in_out.html)
can name a variable, a field or an indexed element. The compiler keeps
the element layout and emits a checked address calculation at the
argument's position, once per invocation. A later argument that changes
the index leaves that address intact. A private register per indexed
formal holds the address through nested calls. The same element bound
to two formals sees updates immediately through either name, including
a read-only reference. See the [feed scenario](../../examples/native_refs).

Every `STRING` and `WSTRING` member owns an independent preallocated
buffer. For a value containing text, the VM copies runs of scalar cells
between owners and transfers each string's contents into the destination
buffer. A reset restores the initial contents of the correct owner.
A literal too long for a declaration is a
compile error. Runtime scalar assignment truncates at the destination
capacity. Mutable text reference arguments require matching lengths,
consistent with [TwinCAT's reference guidance](https://infosys.beckhoff.com/content/1033/tc3_plc_intro/2528771211.html).
See the [label project](../../examples/native_labels).

The compiler and VM use one implementation of the [string operations](../../examples/native_strings).
Indices count characters. `FIND` returns one for an empty needle and zero
on a miss. `MID`, `DELETE` and `REPLACE` start at a one-based position
through length + 1. `INSERT` takes the count of preceding characters.
Lengths clip at the end, including `ULINT` lengths above `LINT_MAX`.
Negative lengths and out-of-range positions fail at compile time for
constant expressions, or stop the run for dynamic operands.
The [Standard-library argument names](https://content.helpme-codesys.com/en/libs/Standard/Current/String-Functions/LEFT.html)
and IEC pin spellings map to the same arguments.

An edit writes up to three slices directly to its reserved destination.
Substring search skips chunks missing a required character. After eight
failed candidate checks it switches to [two-way search](https://doc.rust-lang.org/src/core/str/pattern.rs.html)
on the remaining suffix. Worst-case work is linear with constant scratch
space. A copy, reset or edit charges an extra unit per four characters
written, rounded up. Comparisons charge the shorter operand. Nontrivial
searches charge both operands even if the first candidate matches.
`LEN` reads the stored length.

Fixed arrays of [function block instances](https://content.helpme-codesys.com/en/CODESYS%20Development%20System/_cds_datatype_array.html)
have a different storage contract. Each instance has its own pins, text
buffers, internal state and qualified RETAIN keys. The receiver address
is checked once before input expressions. A direct subscript resolves at
compile time. Standard blocks in the same array share one immutable pin
layout. Both direct and dynamic calls resolve it against the selected
block's private cells.
User instances share the argument and result instructions and dispatch to
statically linked bodies. The call graph accounts for every possible
target. The normal per-image limits apply to the expanded bodies.

Call individual instances, for example `delays[i](IN := ready, PT := T#1s)`.
An array of blocks cannot be bulk copied, reset as a temporary, initialized
with a list or bound as an open array. See [the channels project](../../examples/native_channels).

Function and FB `VAR_IN_OUT` pins accept `ARRAY[*]` or `ARRAY[*, *]` and
higher ranks. Every dimension must be open. The element type and rank
are checked before binding the caller's memory. Use `LOWER_BOUND(a, 1)`
or `UPPER_BOUND(a, 1)` with a one-based constant dimension. See
[an executable example](../../examples/native_data/pous/main.st) and the
[corresponding TwinCAT syntax](https://infosys.beckhoff.com/content/1033/tc3_plc_intro/8825257611.html).

**Portability.** IA2 traverses the last dimension first in a flat
multidimensional initializer. In `ARRAY[1..2,3..4] OF INT := [1,2,3,4]`,
`[1,4]` is 2. [CODESYS example 227](https://content.helpme-codesys.com/en/CODESYS%20Development%20System/_cds_datatype_array.html)
advances the first dimension first. Reorder such initializers before
porting and check individual elements in simulation.

- Fixed-width integer operations wrap at the selected width. Invalid array
  indexes, zero division, invalid range assignments and invalid conversions
  can trap. Explicit type conversions and ordinary assignment are distinct.
- TIME uses milliseconds, LTIME nanoseconds. DATE, TOD and DT use a civil
  calendar independent of timezone. STRING holds Latin-1 and WSTRING
  holds BMP scalars. The compiler rejects unrepresentable literals.
- Each retained leaf carries an elementary numeric, Boolean or bit-string
  layout. The compiler expands fixed arrays and structures using field names
  and signed coordinates. Registers and strides never enter the key.
  A declaration containing unsupported fields fails admission as a whole.
  FBs can declare private retained fields. Entire instances and timer
  internals have no automatic persistence.
- The [debug write API](../api.md#debug-values) accepts legacy signed
  words and typed ST scalar literals. The parser and renderer are shared
  with the compiler. Numeric chart values exclude integers
  beyond the [interoperable JSON range](https://www.rfc-editor.org/rfc/rfc8259#section-6).

| Resource | Admission or execution limit |
| --- | --- |
| Project storage | Regular files only for editor documents and manifests. 16 MiB per document. A separate 16 MiB / 4,096-file read budget for each set of POUs, devices, edges or library blocks. HMI listing and project validation allow 64 MiB / 4,096 screens. |
| POU text inputs | Check, symbol listing and save share the [compiler byte limit](../../crates/st/src/lex.rs) of 4 MiB. Limit the sum of reservations to 64 MiB and receive each body within 30 seconds. A reservation stays with its input until the last worker using the text returns. |
| Document GET | At most 16 responses in flight including slow downloads and 4 readers/encoders. A request waits at most 3 seconds for admission, without retaining a read lock while waiting for download capacity. |
| Source | 4 MiB and 500,000 tokens per file, 16 MiB and 1,000,000 tokens across up to 4,096 files. The parser holds two tokens. Tokens consumed before an error still count. |
| Syntax and linking | 255-byte identifiers, nesting and expression height 64, call depth and type expansion depth 24, 4,000,000 units of aggregate expansion work |
| One image | 65,535 cells, 500,000 instructions, 500,000 expanded routine fields including external references and alias specializations, and 2,000,000 text units |
| Schedule | 256 instances, 1,048,576 cells, 131,072 public variables, 2,000,000 distinct instructions, 16,000,000 text units |
| One invocation including callees | 10,000,000 work units and at most one second of monotonic time. Sample the clock every 256 work units and at completion. Block moves cost one unit per word. Text charges are described above. A bulk operation crossing a sample boundary is checked before and after the operation. Stop allows 250 ms after observation on both hosts. A Rust embedder can shorten this grace. The VM reads both limits from its own schedule. |
| RETAIN | 131,072 scalar slots, 16 MiB of qualified keys, 64 MiB checkpoint files, two outstanding checkpoint exports per process |
| Snapshot transport | Up to 4 concurrent encoders and 256 MiB of reserved backing buffers per process |
| History | 7,200 samples per tag, 2,097,152 total. At most four outstanding HTTP responses of 4,096 series and 131,072 total buckets each |
| Language service | 16 simultaneous WebSocket sessions, 64 documents and 8 MiB of document text per process, 16 MiB messages |

These ceilings limit expansion and queue growth. Total memory and worst
case instruction time depend on the input, host and adapters. They do
not establish a hard real-time guarantee.

## Verification and rollback

See the [benchmark record](../benchmarks/native.md) for the comparison
with the previous backend, including timeouts and regressions.
Run the [local gate](../local-regression.md) on a clean checkout. The
device-free examples cover ST, calendar operations, nested recovery,
debug writes and the process library. The WebKit path opens the built
IDE against a private server and checks the live monitor, command
receipts and language service over WebSocket. The Rust examples measure
compilation, VM, alarms and history separately from real periodic execution.

Preserve an earlier executable and its matching project and checkpoint
before a field rollout. A newly recognized retained FB member changes
the key set. Test upgrades and rollback against copies of the exact
checkpoints. An older runtime transported by a deployment fallback can
still execute different semantics. Identify the binary actually running
on the edge before drawing conclusions.

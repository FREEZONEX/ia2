# Native backend measurements

The release comparison ran on 2026-12-13 using macOS 27.2.1, Apple M5 Max,
128 GiB and Rust 1.95.0 (arm64). The reference is IA2
`d00966f91f8a1c39b513a0f56a97bdb942605ac3` with its recorded submodule
`80a1aa8bdaa8c1da948f0ff56c7b6f35913e9524`. The native executables came
from source tree `58c893a15544adafc28b4455eb23a9cff1e10bf2`. The workloads
use synthetic inputs and repository examples. Linux measurements are
marked separately. This comparison predates the shared task clock fix.
In a later two-program trial the measured version exposed unequal frame
counts after a missed release in 64 of 64 runs. See the
[scheduler change](../adr/0003-native-engine.md#execution) and the
[regression scenario](../../examples/native_tasks/scenarios/late.toml).

On this Mac all 58 median times fell in each of 11 pairs. Fourteen
workloads improved by more than 100× on the median and twelve on P99.
A counter ran 1.96× faster and a 256-channel program ran 4.65× faster.
The [timed runs](#timed-operation) include watchdog stops and missed
deadlines. The [monitor results](#monitoring-under-load) include larger
responses and sequence gaps at high load.

These trials do not establish a system-wide speedup, a failure rate,
language conformance or suitability for physical equipment. The scheduler
and other work on the host affect the results. CODESYS and TwinCAT did
not run here. The [portable workload](#portable-cyclic-workload) provides
ST and expected outputs for independent trials.

## Release comparison

[Binary identities](release.tsv) tie the comparison to the actual
executables. In other tables the release measurements have the same
runtime SHA-256. Earlier experiments retain their own hashes.

| Work per operation | Previous | Native | Previous / native |
| --- | ---: | ---: | ---: |
| Compile the process-control sources | 49.722 ms | 599.958 µs | 82.87× |
| Compile one counter | 326.833 µs | 1.375 µs | 237.70× |
| Run one counter | 60.1 ns | 30.7 ns | 1.96× |
| Run the process-control image | 14.278 µs | 1.890 µs | 7.55× |
| Run 256 changing channels with hysteresis | 70.763 µs | 15.229 µs | 4.65× |
| Run 256 integer additions with a modulus | 11.573 µs | 63.3 ns | 182.83× |
| Dispatch one changing state through 1,024 CASE labels | 8.909 µs | 37.1 ns | 240.13× |
| Fill, edit, copy and sum 8,192 integers | 990.375 µs | 2.344 µs | 422.55× |
| Calibrate 8,192 REAL samples | 467.188 µs | 1.448 µs | 322.64× |
| Edit 32 moving addresses and copy 16,384 integers | 3.870 µs | 511.7 ns | 7.56× |
| Read 8 alarm inputs from an 8,192-tag sample | 76.194 µs | 81.7 ns | 932.61× |
| Read 1,024 alarm inputs from the same size sample | 99.283 µs | 8.725 µs | 11.38× |
| Append 8,192 history values | 159.125 µs | 56.208 µs | 2.83× |
| HTTP check, unchanged process library | 18.869 ms | 174.7 µs | 108.01× |
| HTTP check, library with a new comment each time | 19.305 ms | 713.5 µs | 27.06× |
| HTTP write acknowledgement, 10 ms device-free task | 9.883 ms | 68.3 µs | 144.70× |

[All 58 workloads](summary.tsv) and [1,276 per-round measurements](samples.tsv)
include batch sizes and tail latencies. The harness alternates execution
order across 11 pairs of fresh processes using the same six binaries.
Each Rust workload warms up with five batches. The six `start-scan`
cases time 10,001 individual starts from an already compiled program.
This leaves 100 observations beyond the P99 order statistic even for
programs that start in a few clock ticks. Other Rust workloads record
101 batches each.
HTTP clients warm up with ten requests, then record 101 successful
requests. For each build the table shows the median of its 11 medians.
The ratio divides these two values. P99 in the summary is the median
of the 11 per-run 100th order statistics. Native had the lower P99 in
637 of 638 individual comparisons. Batch averages cannot describe
individual scan jitter.

The direct VM runs advance a synthetic clock by 1 ms without waiting.
[The driver](../../crates/engine/examples/engine_bench.rs) uses
[black_box](https://doc.rust-lang.org/std/hint/fn.black_box.html), checks
completion and exports final cell values. Across 22 runs the
[comparison script](../../scripts/bench-compare.py) checked 152 scalar
cells for repeatability and bit equality across engines. Its explicit
exclusion list covers exactly 46 legacy aggregate addresses. This check
does not compare every intermediate image. Algebraic loop reduction
applies to proven progressions. Arbitrary loop bodies still execute.
A write receipt measures round-trip VM acknowledgement on loopback.
It does not measure a PLC cycle, a fieldbus write or physical feedback.

## Portable cyclic workload

[Process256](../../examples/native_process/pous/main.st) uses fixed arrays,
a DINT recurrence, REAL scaling, hysteresis with two thresholds and a
running checksum. No external libraries, field I/O, timers or retained state
are required. Use zero initial state and one instance in a 5 ms cyclic task.
Keep the body and variable types unchanged if the IDE separates declarations
from statements. The input cycle repeats after 1,040,384 invocations.

The [integer reference](../../scripts/bench-periodic.py) derives raw inputs
from the scan number using a closed-form phase sum. It works in quarters
and reduces the weighted sum only once per frame. Check the
[expected values](process-vectors.tsv) before comparing performance.
For other sample numbers, run
`python3 -B scripts/bench-periodic.py --vectors 256 3392 5000`.

[Timed observations](process-timing.tsv) use the edge process. After
1,024 warmup invocations, each row covers the latest 1,024 completed scans.
The windows do not overlap and may have gaps. Misses are cumulative.
The status snapshot is sampled separately, so its scan number can differ.
Each snapshot passed the reference after the timed process exited.
At 5 ms on the default scheduler the five duration P99 values ranged
from 38.3 to 94.5 µs. At 1 ms with an explicit 350 µs macOS thread
budget they ranged from 18.6 to 19.7 µs. Both runs reported zero misses.
Each duration covers one input, logic and output invocation. Start delay
is measured from the due time. Neither includes HTTP serving.

For cross-product measurements use the same machine, OS, core assignment,
task period, priority, warmup and observation costs. Match clock boundaries,
timer policy, compiler settings and I/O. Record software versions.
[CODESYS task monitoring](https://content.helpme-codesys.com/en/CODESYS%20Development%20System/_cds_obj_task_config_monitor.html)
reports cycle time and periodic jitter in microseconds.
[TwinCAT task information](https://infosys.beckhoff.com/content/1033/tc3_plc_intro/714821259.html)
uses 100 ns units for `LastExecTime`. Distinguish periodic jitter from
dispatch delay and record [profiling overhead](https://infosys.beckhoff.com/content/1033/te1210_tc3_plcprofiler/15702114699.html).
Collect samples before comparing percentiles. Summary counters alone
cannot supply a comparable distribution.

## Timed operation

[Periodic results](periodic.tsv) include early watchdog stops. Each group
ran concurrently within the group, except for single-process groups.
A dash means unavailable or inapplicable. `observed_scan` is the last
status sample. `final_checked_scan` comes from the durable file after
shutdown. [The runner](../../scripts/soak-edge.py) checks a retained cycle
counter and modular checksum, command echoes, transitions of an alarm,
history buckets, a checkpoint's exact bytes and SHA-256, and final disk
state. It observes samples across the run. It cannot observe every scan.

- On default scheduling at 10 ms the `soak-10ms` pair completed one
  million scans each. Misses were 87 and 20. Neither process reached the
  five-consecutive-overrun threshold.
- At 1 ms both default runs in `idle-1ms` stopped early. The previous
  build tripped after 202,588 observed scans and the native build after
  804,724. Both also tripped in some 2 ms and 5 ms groups.
- In `release-1ms-default` the previous build tripped at 42,116 observed
  scans and an earlier native build at 436,135. Of the latter's 105 overruns,
  104 started at least a full period late. Its longest active round was
  332 µs. A separate `mixed-1ms` run with an earlier native build stopped
  in the opposite order. The default scheduler could not sustain 1 ms
  reliably in these trials. The watchdog threshold remained unchanged.
- In `soak-10M` a native process with an explicitly requested 500 µs
  [macOS thread budget](../edge-deploy.md#experimental-scan-diagnostics-offline-preparation)
  ran at 2 ms for 20,000 seconds. The last observation was scan 10,000,050.
  Its counters showed no missed periods, snapshot drops or history queue
  drops. Peak dispatch delay was 368 µs and peak body time was 60 µs.
  The final durable state at scan 10,000,060 passed verification. This
  opt-in operating point has no matched old build with the same policy.
- In `host-1ms` the 350 µs macOS budget ran for 10,000 seconds. The last
  observation was scan 10,000,011. No overrun, late start, snapshot drop
  or history queue drop was reported. The maximum start delay was 369 µs
  and maximum active round was 56 µs. The reader checked 99,054 samples.
  The final checkpoint verified at scan 10,000,026. This was a development
  build before the later delivery and storage changes. The scheduling
  option is specific to macOS, and no devices were connected.

## Retained values across versions

The [migration records](migration.tsv) cover 15 scalar types. For each
type the old runtime saved a nonzero value. The release runtime read
the file, verified the value, saved it again and restored that save.
All declared bits matched. For UDINT and DWORD the old build had set
the unused upper 32 bits. The release cleared them. This exercise
covers the recorded scalar layouts. Check [recovery compatibility](../retain-recovery.md)
before changing a project or migrating other types.

## Large retained arrays

[Five alternating rounds](checkpoint.tsv) compare **three native builds**.
The first supports retained arrays. The second groups adjacent cells,
reuses private buffers and matches keys in a single ordered pass. The last
also uses [RustCrypto's SHA-256 CPU detection](https://docs.rs/sha2/0.11.3/src/sha2/sha256.rs.html)
on this ARM host. The historical backend does not support this workload.

Two instances of a 2 ms task update one element each per scan in separate arrays of
60,000 DINTs. The run requests a 500 µs macOS thread budget and samples
120,004 retained words every 100 ms for five seconds. One Boolean pulse
is still pending at shutdown. The [driver](../../scripts/bench-checkpoint.py)
checks every saved word, restarts the edge with the same file, then
checks every word again. These are the medians across the five runs.

| Metric | First implementation | Indexed | Indexed with ARM SHA |
| --- | ---: | ---: | ---: |
| Peak RSS, MiB | 746.5 | 110.0 | 110.2 |
| CPU seconds | 4.823 | 3.018 | 1.044 |
| Launch to first observed scan, ms | 57.61 | 28.61 | 30.11 |
| Restart to first observed scan, ms | 209.38 | 118.81 | 95.44 |
| Stop to process exit, ms | 360.72 | 181.32 | 82.65 |
| Peak active round, µs | 928 | 138 | 172 |
| Observed file replacements | 41 | 48 | 48 |

CPU and peak RSS cover the first runtime through shutdown. The Python
reader polls file identity every 10 ms and can miss replacements. The
file shrank from 15.59 to 9.71 MB by changing whitespace. Both formats
use schema 3, stable keys and lossless decimal words. None of the 15
runs reported a scan overrun or dropped observation before Stop. No
physical power interruption was tested.

In five later `before-prefault` runs, run 2 reported two missed deadlines
and a 4,968 µs peak round. The other four reported none. A round includes
snapshot and checkpoint capture after individual tasks complete. Its
duration can exceed 2 ms even when no task missed its own deadline.

The engine now [writes the selected buffer ranges at startup](../../crates/engine/src/capture.rs).
In [ten alternating pairs](first-write.tsv), the median peak round fell
from 466.5 to 124.5 µs and the largest observed round fell from 3,910 to
832 µs. Median startup rose from 36.49 to 39.54 ms, with one 828.26 ms
outlier in the latter group. Both groups reported zero missed deadlines
and zero snapshot drops. This comparison isolates the buffer change.
It cannot attribute the two earlier misses to a specific cause.

All five `release` runs verified every word before and after restart.
Median peak RSS was 110.2 MiB, CPU time was 1.044 s, restart took
106.00 ms and the median peak round was 119 µs. No misses or snapshot
drops were reported before Stop.

## Device shutdown on loopback

[Per-process observations](device-shutdown.tsv) came from an independent
[Modbus/TCP peer](../../scripts/bench-failsafe.py). It requires two complete
sweeps per connection, one at the watchdog and one at Stop. At 64 simulated
adapters, the median time from sending Stop to observing the last zero
request fell from 58.404 to 1.371 ms over seven alternating pairs. This
is the wire request time. A response or physical action can occur later.
Five additional `release` runs at 64 adapters verified 640 zero requests
in total. Their median time to the last Stop request was 0.879 ms.

The 4,096-adapter comparison isolates the delivery index using **two
native builds**. Across six pairs the median time to the last Stop request
fell from 86.892 to 37.011 ms. Each side delivered 49,152 observed zeros.
An earlier unpaced attempt ran out of local ephemeral ports before seeding
every adapter. The recorded sweep spaced the pairs by 33 seconds.

## Shutdown with scan tracing

[Trace completion](trace-stop.tsv) compares two instrumented builds with
`scan-trace` enabled. In each series 200 processes received a termination
signal and 200 received HTTP Stop. Half of each group ran one injected
12 ms delay. The reader checked JSON lines, the final newline, the start
and end records, consecutive miss counts and the writer's loss counters.
264 of 400 earlier runs produced incomplete records. After the host began
waiting for the writer, all 400 ended with complete traces, including 200
verified delays. Median time from requesting shutdown to observing exit
increased from 2.87 to 4.22 ms. The [wait is bounded](../edge-deploy.md#experimental-scan-diagnostics-offline-preparation).
A blocked output or abrupt process loss can still lose records.

On Linux arm64, five runs each with a regular marker file, a FIFO without
a reader and a full FIFO exercised 8 loopback adapters. The peer observed
all 240 expected writes. The full FIFO caused 30 reported marker errors.

## Monitoring under load

[Measurements](monitor.tsv) distinguish the time through response headers
(`status_*`) from reading the whole body (`full_*`). Both timings exclude
client-side JSON decoding. The generator runs separate client processes.

With 32,768 tags, 16 full SSE readers and 16 full status readers,
45 messages each at 10 Hz, the median of three `release-monitor` pairs
used 8.86 versus 1.19 seconds of runtime CPU. Time through status headers
fell from 7.17 to 0.39 ms. Complete status P50 fell from 7.94 to 5.50 ms
and P99 from 17.91 to 15.31 ms. All three native runs reported zero
subscriber gaps, publisher drops and overruns. The full format includes
numeric readings, access information, run identity and sequence. Total
payload grew from 3.21 to 4.84 GB.

An earlier native build (`before-transport-monitor`) increased complete
status P99 from 17.53 to 20.53 ms. In [eight further pairs](wire.tsv)
using that earlier build, header P50 fell from 7.06 to 0.86 ms and read
P50 rose from 0.41 to 2.46 ms. Each full status grew from 2.23 to 3.37 MB.
Full P99 rose from 18.09 to 19.43 ms. Each build won four pairs. The
`slow_*` columns describe requests at or above each run's full P99.
The read is the request's total time minus time through headers. It
includes client scheduling and transfer costs.

On macOS simultaneous large responses sometimes ended early with
`ENOBUFS`. In one of six runs on the earlier build, 35 of 48 clients
reported an incomplete body, a closed connection or an incomplete SSE
frame. The [shared listener](../../crates/http/src/lifecycle.rs)
now requests a 256 KiB send buffer on each accepted connection on macOS.
The setting requires no system configuration and leaves Linux unchanged.

[A separate comparison between native builds](monitor-transport.tsv)
uses eight clients per protocol on macOS and six on virtualized Linux
arm64. Across 45 pairs the readers reported no gaps and both hosts
reported zero publisher drops and overruns. The results show a tradeoff.
On macOS with 32,768 tags the median complete P50 increased from 1.99 to
2.82 ms in the newer build. All eight pairs showed the increase. Median
P99 fell from 8.63 to 7.88 ms, with each version winning four pairs.
At 2,048 tags median P99 rose from 517 to 553 µs. Linux P99 also varied
in both directions even though the socket setting only applies on macOS.

With the panel projection and incremental SSE at 16 readers per protocol,
`release-panel` used a median of 54.66 MB and 0.116 CPU seconds. The
panel explicitly omits the snapshot. Each SSE connection reconstructs it
from complete frames and ordered replacements.

A separate same-binary test had a single changing value among 8,192
tags, 12 SSE clients and 320 frames per client. Full delivery consumed
3,129,354,792 bytes. With `?delta=true`, 24 full frames and 3,816 deltas
used 20,538,420 bytes. This 152.37× reduction applies to this sparse
stream. Dense changes, new connections and missing sequences require
full frames. Neither run had a subscriber gap or a reported publisher drop.

[Short concurrent runs](monitor-burst.tsv) used 32,768 tags, 24 messages
per client and four repetitions. With 16 readers of each protocol all
3,072 messages arrived without a sequence gap. With 24 of each, all 4,608
arrived, but readers skipped 24 sequence positions in total and the engine
reported two overruns. The highest per-run full status P99 was 103.14 ms.
With 32 readers of each protocol using the panel and deltas, 6,144 messages
arrived with no sequence gaps and one overrun. Each SSE stream can skip
intermediate updates. The history endpoint serves downsampled values
and cannot reconstruct every cycle.

macOS [netstat](https://github.com/apple-oss-distributions/network_cmds/blob/main/netstat.tproj/mbuf.c)
reported 1,100, 2,764 and 348 additional denied allocation requests on
the machine over these three groups. These [kernel counters](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/kern/uipc_mbuf.c)
cover the whole host. They cannot quantify lost IA2 messages. Large full
responses can still put pressure on host networking.

With 131,072 tags, a separate slow-reader check on macOS and virtualized
Linux arm64 verified three complete responses of about 13.46 MB each
per host. While two readers held responses open, a panel poll showed
continued scanning. The processes exited 1.08 and 1.09 seconds after
the shutdown request, respectively.

## Repeating the measurements

The current driver runs 75 workloads when both edge binaries are supplied.
The original 58 remain identifiable by name. `start-scan` includes VM
creation, its first complete scan and disposal. `compile-start-scan` also
compiles the source in the timed region. The additional alarm and history
measurements alternate two prepared snapshots. One or all sampled values
change on every call. The alarm transition case swaps which half of the
rules are active, leaving the cleared half unacknowledged.

`comparison/paired.tsv` divides each baseline time by its matching native
time, then reports the minimum, median, maximum and number of wins for each
statistic. Use its median for the typical speedup when load varies between
pairs. The command's stdout retains the ratio of the two independent
medians for comparison with older results. The file `comparison/samples.tsv`
contains execution order and all input times.

From the current checkout build release binaries using the repository
profiles. To measure the historical baseline, set `OLD` to a separate,
disposable checkout of `d00966f` with its locked dependencies and original
submodule already present. Only the historical benchmark driver needs
the [compatibility patch](d00966f.patch). The current backend and its
normal tests require no historical checkout.

```sh
cargo build --offline --locked --release -p server -p ia2-runtime
cargo build --offline --locked --release -p ia2-engine --example engine_bench
OLD_EXAMPLES="${OLD:?use a separate historical checkout}/crates/ironplc-bridge/examples"
mkdir -p "$OLD_EXAMPLES" "$OLD/examples/native_process/pous"
cp examples/native_process/pous/main.st "$OLD/examples/native_process/pous/"
cp crates/engine/examples/engine_bench.rs "$OLD_EXAMPLES/"
cp -R crates/engine/examples/workloads "$OLD_EXAMPLES/"
patch -d "$OLD_EXAMPLES" -p1 < docs/benchmarks/d00966f.patch
(
    cd "$OLD" || exit 1
    cargo build --offline --locked --release -p server -p ia2-runtime
    cargo build --offline --locked --release -p ironplc-bridge --example engine_bench
)
python3 -B scripts/bench-compare.py --pairs 11 \
    --base-engine "$OLD/target/release/examples/engine_bench" \
    --base-server "$OLD/target/release/server" \
    --base-edge "$OLD/target/release/ia2-runtime" \
    --out target/comparison > target/comparison.tsv
python3 -B scripts/bench-monitor.py --tags 32768 --readers 16 --frames 45 \
    --pairs 3 "$OLD/target/release/ia2-runtime" target/release/ia2-runtime
python3 -B scripts/bench-monitor.py --tags 32768 --readers 16 --frames 45 \
    --pairs 3 --panel --delta target/release/ia2-runtime
python3 -B scripts/bench-periodic.py --binary target/release/ia2-runtime
python3 -B scripts/bench-failsafe.py --binary target/release/ia2-runtime --devices 64
python3 -B scripts/soak-edge.py --binary target/release/ia2-runtime \
    --period-ms 10 --scans 1000000
```

For the status timing breakdown, add `--samples` to the first monitor
command and use `--pairs 8`. For `monitor-transport.tsv`, use the two
native builds. Set `--readers` to `clients_per_protocol` and `--frames`
to `messages / (2 × clients_per_protocol)`. For `monitor-burst.tsv`
use one release runtime with `--frames 24 --pairs 4` and add
`--panel --delta` for the panel group. For the retained-array comparison on macOS, run
`python3 -B scripts/bench-checkpoint.py --binary target/release/ia2-runtime --macos-budget-us 500`
once per observation. Add `--timing` to verify the two individual
deadline counters as in `first-write.tsv`. Omit the scheduling option on Linux. Start each
trial from the same machine state where practical. The script uses an
empty temporary project.

For the sparse SSE case run `scripts/bench-monitor.py` twice with
`--streams-only --tags 8192 --readers 12 --frames 320` and the same native
binary. Add `--delta` to one run. For the long macOS case use
`--period-ms 2 --scans 10000000 --macos-budget-us 500` on the timed
runner. The 1 ms operating point uses `--period-ms 1 --scans 10000000
--macos-budget-us 350`. Never use a production project or hardware to reproduce a
fault injection. These drivers construct their own temporary inputs.

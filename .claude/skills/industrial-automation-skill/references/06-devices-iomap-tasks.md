# Config shapes: devices, iomap, tasks

The JSON shapes below are the real content of this file. **One command pattern reaches all of them** — get → edit → set, whole-document:

```bash
cs get devices/<name> --etag-file device.etag   # read the full Device JSON
cs set devices/<name> --from - --if-match @device.etag  # replace the version you read
cs get iomap --etag-file iomap.etag
cs set iomap --from - --if-match @iomap.etag  # body starts at "mappings"
cs get tasks --etag-file tasks.etag
cs set tasks --from - --if-match @tasks.etag  # body starts at "tasks"
```

Field names are snake_case; a wrong shape 422s with the reason on stderr (exit 2) — read it before retrying. Two device actions have no porcelain and go through `cs api`:

Keep each version with its original content while editing. A new named device
needs no `--if-match`; an existing target needs that original version or an
explicit `--force` for a deliberate full replacement. On 412, re-read and
reapply the edit instead of supplying a fresh version for stale content.

```bash
echo '{"detected":[16,32,48]}'    | cs api POST /api/devices/<name>/esi-assemble --from -   # modular EtherCAT, decimal idents
echo '{"node_id":"ns=2;s=Line1"}' | cs api POST /api/devices/<name>/opcua-browse --from -   # omit node_id for ObjectsFolder
echo '{}'                         | cs api POST /api/devices/<name>/modbus-probe --from -   # live Modbus test: RTT, raw hex, 4 word orders
```

> **The device body is the full `Device`**: a top-level `"name"` (must equal `<name>`, else 400) **and** a `"protocol"` discriminator (`modbus` | `ethercat` | `opcua` | `canopen`), then that protocol's fields — exactly what `cs get devices/<name>` prints, so it round-trips. `iomap` / `tasks` have no envelope (bodies start at `mappings` / `tasks`). Alarm *definitions* live in `alarms.toml` on the same pattern (`cs get alarms --etag-file alarms.etag` / `cs set alarms --from - --if-match @alarms.etag`); shape + sim/alarm workflow are in `09-sim-alarms.md`.

---

## Modbus device

Write a tagged `transport` with a `kind`. Old flat TCP `host` and `port` still
load together when `transport` is absent. Never mix both shapes. Use
station IDs 1–247 for serial and gateway traffic. Direct TCP also accepts
0 and 255. Use a positive port, timeout, polling interval and baud rate.

### TCP

Both the probe and the runtime apply a single connection deadline to DNS,
IPv6 and IPv4. Only the selected socket exchanges Modbus frames. Use a
literal IP address to target a specific endpoint.

```json
{
  "name": "hmi", "protocol": "modbus",
  "transport": { "kind": "tcp", "host": "192.168.1.50", "port": 502 },
  "slave_id": 1, "poll_interval_ms": 100,
  "channels": [
    { "name": "estop", "kind": "discrete_input",   "address": 0 },
    { "name": "start", "kind": "discrete_input",   "address": 1 },
    { "name": "valve", "kind": "coil",             "address": 0 },
    { "name": "level", "kind": "holding_register", "address": 0, "access": "read" },
    { "name": "temp",  "kind": "input_register",   "address": 0 }
  ]
}
```

### RTU (serial)
```json
{
  "name": "flow_meter", "protocol": "modbus",
  "transport": { "kind": "rtu", "serial_device": "/dev/cu.usbserial-A1B2",
                 "baud_rate": 9600, "data_bits": "eight", "stop_bits": "one", "parity": "none" },
  "slave_id": 1, "poll_interval_ms": 200,
  "channels": [ { "name": "valve", "kind": "coil", "address": 0 } ]
}
```

- `serial_device`: macOS `/dev/cu.usbserial-*`, Linux `/dev/ttyUSB0`, Windows `COM3`. Use one RTU device per port. The validator treats `COM21`, `com21` and `\\.\COM21` as one port, including projects edited on another OS. Unix device paths keep their case.
- `data_bits` `five|six|seven|eight` (def `eight`) · `stop_bits` `one|two` (def `one`) · `parity` `none|even|odd` (def `none`). Defaults are 8-N-1, so `{ "kind":"rtu", "serial_device":"…", "baud_rate":9600 }` suffices.
- `rs485` (optional, **Linux only**): half-duplex direction control (`TIOCSRS485`) for RTS-gated USB-485 adapters — add it when the port opens but every request times out with baud/parity/slave/wiring correct. Shape `{ "rts_on_send": true, "rx_during_tx": false, "delay_rts_before_send_ms": 0, "delay_rts_after_send_ms": 0 }`; omit for auto-direction adapters. Windows can edit this option for a Linux target. A Windows local run or probe refuses to open a port with this option enabled. Still silent after enabling → suspect the adapter itself.

### Channel `kind`
| kind | Modbus fn | read | write |
|---|---|---|---|
| `coil` | 01/05 | ✓ | ✓ |
| `discrete_input` | 02 | ✓ | ✗ |
| `holding_register` | 03/06 | ✓ | ✓ |
| `input_register` | 04 | ✓ | ✗ |

`address` is 0-based. An iomap `direction: output` against a read-only channel is a type error.

### Register data types, word orders & closed-loop tuning

Start with [modbus_loopback](../../../../examples/modbus_loopback/) on a
private server. Confirm its built-in demo listener bound the loopback port
before running `track.toml` and `limits.toml`. They write a valve command and simulated
flow to the slave. Never substitute a physical device address.
Register channels accept optional fields (defaults: `u16`, `hi_lo`, `access: "write"`, `failsafe: { "mode": "zero" }`):
```json
{ "name": "flow",  "kind": "input_register",   "address": 2,  "data_type": "f32", "word_order": "hi_lo" },
{ "name": "total", "kind": "input_register",   "address": 30, "data_type": "u32", "word_order": "lo_hi" },
{ "name": "valve", "kind": "holding_register", "address": 10, "data_type": "u16",
  "scale": { "raw_min": 0, "raw_max": 10000, "eng_min": 0, "eng_max": 100, "clamp": true },
  "deadband": 0.2, "failsafe": { "mode": "value", "value": 0 } },
{ "name": "run_bit", "kind": "holding_register", "address": 20, "data_type": "u16", "bit": 3 }
```
- `data_type`: `u16` (def) | `i16` | `u32` | `i32` | `f32`. 32-bit types span **two consecutive registers** from `address`.
- `word_order` (32-bit only): `hi_lo` = ABCD (IA2 default) | `lo_hi` = CDAB | `byte_swap_hi_lo` = BADC | `byte_swap_lo_hi` = DCBA. Use `POST /api/devices/<name>/modbus-probe` to see all four decodings side by side from live raw bytes. Coils/discretes ignore both.
- `scale`: optional linear engineering scaling `{ raw_min, raw_max, eng_min, eng_max, clamp? }` — maps raw counts (e.g. `0..10000`) to/from engineering units (`REAL`, e.g. `0..100%`) transparently inside the adapter.
- `bit` (`0..15`, 16-bit registers only): extracts a single bit as `BOOL` on read and writes a mask with FC22. If the device replies Illegal Function, the adapter reads the current word with FC03 and writes the modified word with FC06. This two-frame fallback needs a single writer for the whole register. A failed read cancels the write.
- `deadband` (writable registers): suppresses redundant bus writes when `|new - last| < deadband` (prevents PID jitter flooding slow RS-485 links).
- `failsafe` (writable channels): `{ "mode": "zero" }` (default) | `{ "mode": "value", "value": <f64> }` (e.g. safe 50% damper position) | `{ "mode": "hold" }` (leave actuator as-is on stop/trip).
- `access`: `write` (default) | `read`. The register KIND alone does not grant write permission — couplers routinely map read-only measurements into HOLDING registers (the NX6 maps its DI word and AIs there; see `examples/nx6_modbus`). Mark those `"read"`: writes to them are rejected up front, and the shutdown/trip **failsafe sweep** skips them instead of drawing an Illegal-data-address exception. `validate_iomap` errors on an Output binding to an `access="read"` channel and warns when an input-only writable register is still marked writable.
- **Closed-loop device timing/resilience** (all optional): `poll_interval_ms` (positive, effective minimum 5 ms TCP / 10 ms RTU), `timeout_ms` (positive), `reconnect_backoff_ms` (effective minimum 10 ms), `inter_frame_delay_ms` (RS-485 settle), `max_span_gap` (default 8; 0 = no gap bridging), `unhealthy_after_failures` (positive, default 3, set 1 for the first failed poll), `output_refresh_ms` (periodic re-push of unchanged outputs for slave power-cycle recovery).
- **Virtual health channels**: every Modbus device automatically exposes read-only input channels `_healthy` (`BOOL`) and `_poll_age_ms` (`DINT`) so PLC logic can directly interlock on link loss or stale measurements.

Before the first successful poll, expect `_healthy = FALSE` and
`_poll_age_ms = 2147483647` on every invocation. Map the age to DINT.
Narrow integers saturate at their positive maximum. Check both health
and age before using an input, which may still hold an initial or restored
value. On a startup failure, look for zero polls and the first error in
`device_health[].modbus.last_error`. Initial retries wait 1, 2, 4, 8, 16,
then 30 seconds between passes. The configured reconnect backoff applies
after startup.

To check the actual refresh rate, sample `device_health[].modbus.poll_count`
twice and divide the difference by elapsed seconds. Check `last_good_age_ms`
and `poll_overruns` as well. After the second successful poll,
`max_poll_gap_ms` records the longest interval between good reads, including
reconnection time. A normal scan rate can coexist with slow inputs.
Windows normally runs connected Modbus devices on a dedicated I/O thread
at relative priority +1. A scan priority override of 0 or 1 leaves the I/O
priority unchanged. This also applies to the reconnect worker when it handles
Modbus. Look for priority or timer warnings in the host log.

When columns extend beyond the viewport, use the left and right arrows
beside Add channel to reach tuning and variable links. Previous and Next
change the page of channels. The Web editor keeps temporarily inactive
tuning on the same unsaved row.
Changing an input area back to a holding register still requires explicitly
selecting write access. Saving a read-only channel removes its stop policy.
For projects edited before v0.4.0 r2, compare stop policies, deadbands,
scaling and packed bit numbers with a known-good backup before running.
Changing access or register type and then changing it back could discard
settings in those builds. Upgrading cannot recover a value already lost.

Reserve the entire address range of each writable channel, including both
words of a 32-bit register. Distinct bits in a 16-bit register can have
different writers. Use `access: read` on aliases that only read back.
Overlapping writable bits are invalid even without an I/O mapping.
Scale only numeric registers. Both spans must be finite and non-zero.
Reversed ranges are supported. Bit channels cannot have positive deadbands.
Do not put a failsafe on a read-only channel.

A range probe requires both `kind` and `address`. The optional `count` is
1–125 registers or 1–2000 bits, within offsets 0–65535. Never send explicit
nulls. A range is a read-only request. `{}` reads the configured channels
or holding register 0 when there are none. Stop the local run and wait for
device teardown before a serial probe. HTTP 409 indicates contention.
A floating-point `decoded` reading can use scientific notation. Compare
`raw_hex` when checking register order or an exact wire value.

A configured probe and a running device use the same **read spans**. The adapter splits rejected ranges at gaps before trying individual addresses. Set `max_span_gap = 0` for instruments with read-sensitive gaps. Send the saved device ETag as `If-Match` to `POST /api/devices/<name>/modbus-probe` to pin the probe to that version. On HTTP 412, re-read the device before probing. The probe has a 15 s total budget.

A poll only publishes a complete image. Failed reads retain the previous image, so monitor `_poll_age_ms` even before `_healthy` trips. Under sustained overruns a pending output batch gets a turn after a read cycle. `inter_frame_delay_ms` applies between requests, including across reads, writes and fallback attempts. RTU always waits at least 3.5 character times through 19,200 baud and 1.75 ms above it. Reconnect and output refresh timers do not wait for the next input poll.

The mailbox keeps the latest encoded command per channel. Contiguous outputs can share FC15 (coils) or FC16 (holding registers). Devices explicitly rejecting a batch use per-channel writes, with FC16 still required for a two-word value. A timeout or mismatched acknowledgement drops the link. The failed frame is unconfirmed. The next scan may resubmit its command. Unsent commands stay queued until superseded, cleared by stop or sent after reconnection. Check `device_health[].modbus` on `/api/runtime/status` for poll RTT, overruns, confirmed ordinary write frames, coalesced commands and errors. A write acknowledgement does not establish physical feedback.

Stop and Trip keep declaration order. Group adjacent outputs of the same
kind in the project when practical. The adapter combines them only up
to a multi-channel FC15 or FC16 size already acknowledged on this
connection. Reconnection clears both limits. Exceptions 01, 02 and 03
on a group switch that function to per-channel writes. A 32-bit channel
still needs FC16. A missing reply aborts the sweep. Test the full
request spacing, including fallback, on a private station. Even a
responsive peer can run out of time before all stop values are sent.

Within one PROGRAM invocation each Modbus device supplies one input
image and accepts output changes as a group. Several wire requests can
still be required. A non-finite reading leaves the prior complete image
in place with stale inputs. Rejected outputs set `_healthy` false and
appear in `unconfirmed_outputs` and `output_error` until that channel
succeeds. An unrelated success cannot clear the error. Use the actual
scheduled `instance` for each mapping, even when two instances share the
same PROGRAM. An input slot has one source. A command may feed multiple
distinct outputs.

---

## EtherCAT device

```json
{
  "name": "servo_bus", "protocol": "ethercat", "nic": "_sim",
  "cycle_us": 1000, "dc_sync": "off", "dc_static_sync_iterations": 0,
  "slaves": [
    { "index": 0, "name": "EK1100", "vendor_id": 2, "product_id": 72100946 },
    { "index": 1, "name": "SV660N", "vendor_id": 1048576, "product_id": 786701, "dc_sync": "sync0",
      "init_sdo": [ { "index": 24672, "sub_index": 0, "value": 8, "bits": 8 } ] }
  ],
  "channels": [
    { "name": "do_0", "slave_index": 0, "direction": "rx_pdo", "pdo_index": 28672, "sub_index": 1,
      "bit_length": 1, "data_type": "bool", "pdi_byte_offset": 0, "pdi_bit_offset": 0 }
  ]
}
```

- `nic`: `"_sim"` (or `""`) → in-memory simulator, including on Windows. The Windows build rejects physical EtherCAT NICs. A real name (`"eth0"`) → real `ethercrab` master, **Linux + `CAP_NET_RAW` only**.
- `dc_sync` (def `"off"`): `"off"` = free-run (IO couplers). `"sync0"` = SYNC0 pulse at `cycle_us` — **servo drives (SV660N) need it to reach OP** or SAFE-OP→OP times out. `slaves[].dc_sync` overrides per-SubDevice for mixed buses (bus `"off"`, servo `"sync0"`); the bus goes DC if *any* slave is `"sync0"`, and `"off"` slaves free-run inside it.
- `dc_static_sync_iterations` (def `0`): init-time drift compensation (FRMW burst). `0` is right for short buses; on a non-RT host one lost frame aborts init with `Timeout(Pdu)`. Raise to `1000`–`10000` on long DC buses.
- `slaves[].init_sdo`: CoE writes applied in **PRE-OP on every connect**, in order, before PDO mapping — how non-persisting drives get set each power-up (SV660N needs `0x6060 = 8`; PDO remap goes here too). Each entry `{ index, sub_index, value, bits (8|16|32) }`, decimal (`24672` = `0x6060`). A failed write aborts init.
- `direction`: `tx_pdo` (slave→master = **input**) | `rx_pdo` (master→slave = **output**). `data_type`: `bool` `u8` `i8` `u16` `i16` `u32` `i32` `real`.
- `pdi_byte_offset`/`pdi_bit_offset`: the entry's spot in the process image — **required for real hardware** (from the ESI/datasheet; sim ignores them; `bit_length < 8` uses the bit offset, which must be 0–7 — whole bytes go in `pdi_byte_offset`; `POST /api/project/validate` flags a larger value on a real NIC; a `_sim` NIC is not checked). `pdo_index`/`sub_index` are documentation-only.
- **Capacity**: up to **128 subdevices / 4 KiB image** per device (a 1000-point project ≈ 660 B). One device = one NIC = one bus.

### Bring-up mode (`bringup`)
Default `{ "mode": "auto" }` discovers process data from runtime CoE (`0x1C12`/`0x1C13`) — fine for fixed-PDO servos and slices. **ESI-driven modular couplers** (assembled module PDOs never appear over runtime CoE) need `{ "mode": "esi_modular", "esi_path": "esi/coupler.xml" }`; drop the vendor ESI at `<project>/esi/coupler.xml`, then assemble channels from it + the detected module idents (decimal, from the `0xF050` scan) in slot order:

```bash
echo '{"detected":[16,32,48]}' | cs api POST /api/devices/coupler/esi-assemble --from -
```

That parses the ESI, concatenates each module's PDO entries into the I/O images, and **replaces** the device's `channels` (names `m<slot>_<entry>`, slot-namespaced) so iomap can bind them. Author and verify offline in `nic:"_sim"`; real-bus `esi_modular` cyclic I/O is validated against the physical coupler separately.

### In-cycle electronic gear (`[[gear]]`)
B-tier motion. Rather than computing a follower's `target_position` in the PLC scan, an EtherCAT device carries `[[gear]]` entries so the **cyclic loop** generates the follower target every bus cycle, SYNC0-aligned — removing the scan-plane phase jitter that dominates inter-axis sync error at speed. Authored in the device TOML (a table-array, not the JSON body):

```toml
[[gear]]
slave_index        = 1        # follower axis
target_pos_offset  = 0        # 0x607A i32 follower output PDI — loop-owned
actual_pos_offset  = 4        # 0x6064 i32 follower input PDI
status_word_offset = 8        # 0x6041 u16 — gates on Operation Enabled
master = { kind = "virtual" }  # software accumulator, +master_vel counts/cycle
# master = { kind = "axis", slave_index = 2, actual_pos_offset = 4 }   # or gear off a real leader
```

Nine virtual channels carry the slow plane and bind in `iomap` without
fabricated PDO entries. Seven parameters accept Output bindings and Input
echoes: `gear_engage`, `ratio_num`, `ratio_den`, `ratio_step`, `phase_ofs`,
`master_vel`, `gear_max_travel`. The two feedback channels, `gear_engaged`
and `gear_trip`, accept Input only. A trip clears engagement in the same gear
tick. Names are overridable per gear. Static
validation and both adapters share this routing catalog; unknown names,
feedback writes, and names colliding with PDOs or other gear fields remain
errors. The schema's `ratio_apply_channel` / `ratio_ack_channel` names are
reserved but **not routed by the device facade**; do not bind them in iomap.
I/O diagnostics are per mapping row: a name collision makes the whole device
unroutable, so it marks **every mapping row naming that device** — gear rows
and plain PDO rows alike — and those rows report the collision instead of
their own channel error until it is fixed. Devices not referenced by iomap are
outside this check; a clean map does not replace connect-time device
validation.

**Safety is enforced inside the loop** (no slow-plane mistake bypasses it):
the engine shadows `actual_position` until Operation Enabled (no jump at
enable); engage is refused unless `max_travel > 0`; ratio/phase latch at the
engage edge (mid-run edits inert until re-engage); travel past `±max_travel`
clamps then trips to a hold that clears only when engage drops; enable loss
forces a re-arm. The loop **owns `target_position` — leave it unmapped in
`iomap`** (any PLC write is overwritten each cycle). Static validation now
enforces that: an Output mapping onto an RxPDO covering the engine's four
target bytes on the follower slave is an error, not a silent discard. Reading
those bytes is a separate matter — they are controller→device, so an Input
mapping onto them fails the ordinary direction rule. Sim example and
bounded-trip scenario: `examples/eg_gear_incycle`. Simulation does not prove
physical timing, PDO layout, or machine safety; those remain bench gates.

---

## IoMap

```json
{
  "mappings": [
    { "application": "main", "variable": "estop_in",   "device": "hmi", "channel": "estop", "direction": "input"  },
    { "application": "main", "variable": "valve_open", "device": "hmi", "channel": "valve", "direction": "output" }
  ]
}
```

**Five fields, all required:** `application` (POU the variable lives in — **skipping it is the #1 422**), `variable` (IEC name in that POU), `device` (a name from `cs ls devices`), `channel` (a channel on it), `direction` (`input` = channel→variable, read before run_round | `output` = variable→channel, written after). Bindings that name an unknown device/variable/channel warn-skip at run time (they don't fail the run); a wrong *shape* 422s the `set`.

**Four optional metadata fields** (omit them and old files round-trip byte-identical): `unit` (engineering unit, e.g. `"%"`), `min` / `max` (meaningful engineering range), `description` (natural-language meaning, e.g. `"Tank level setpoint"`). The runtime never interprets them; they feed generated surfaces — `cs hmi generate` inherits them (setpoint inputs get the range, value nodes get the unit, descriptions become labels) and `cs get devices/<n>/describe` exports them into the agent reference file. Nonsense metadata is caught at validate time: `/api/project/validate` (`cs api POST /api/project/validate`) errors on non-finite bounds or `min > max` (naming the mapping index) and warns when a range is attached to a boolean channel. Write-range *enforcement* is a separate mechanism (`[governance]` in `project.toml` — see `09-sim-alarms.md`).

---

## Tasks (tasks.toml)

```json
{
  "tasks":    [ { "name": "fast", "interval_ms": 50, "priority": 1 } ],
  "programs": [ { "instance": "main_inst", "program": "main", "task": "fast" } ]
}
```

- `tasks[].interval_ms` sets the period. IA2 executes due instances in priority and declaration order. All programs on a task share a release time. After an overrun that task waits one period from the last program's completion. Other tasks keep their own clocks.
- `programs[].program` is a **PROGRAM**-kind POU. `instance` names it and `task` references a `tasks[].name`. `cs run` runs the whole schedule. With two or more instances, only `VAR_GLOBAL CONSTANT` globals are allowed (see `01-mental-model.md` fact 2).

---

## OPC UA device (southbound to an existing DCS)

When the site's DCS/PLC owns the physical I/O, IA2 sits **above** it: read PV tags, write SP/command tags; the DCS keeps base regulatory control and safety.

```json
{
  "name": "dcs", "protocol": "opcua",
  "endpoint_url": "opc.tcp://10.0.0.10:4840",
  "auth": { "kind": "anonymous" }, "poll_interval_ms": 500,
  "channels": [
    { "name": "ft0202_pv",  "node_id": "ns=2;s=FT0202.PV",  "data_type": "f64", "access": "read" },
    { "name": "fv0203_cmd", "node_id": "ns=2;s=FV0203.CMD", "data_type": "f64", "access": "write", "failsafe": 0.0 }
  ]
}
```

- `auth`: `{ "kind": "anonymous" }` or `{ "kind": "user_password", "username": "...", "password": "..." }`. Session security policy is None in v1 (trusted segments / DA-gateway hops).
- `node_id`: full NodeId — `ns=2;s=Tag.Path` or `ns=3;i=1042`. Don't retype from UaExpert: `cs api POST /api/devices/<name>/opcua-browse --from -` (`{"node_id":"…"}`, omit for ObjectsFolder) walks the live address space with type hints.
- `data_type`: `bool` `i16` `u16` `i32` `u32` `f32` `f64` (f64 narrows to REAL's f32). `access`: `read` polls into a mirror (ONE bulk Read per interval for ALL tags) | `write` gets a direct Write on output.
- `failsafe`: written on shutdown/trip. **Leave unset by default** — the DCS keeps authority; set it only for tags exclusively IA2's.
- **OPC DA** (classic COM/DCOM): not spoken — route through a DA→UA gateway (KEPServerEX, Matrikon) and point IA2 at its UA endpoint.

---

## CANopen device (CiA 301 node on a CAN bus)

IA2 is the master side of a point-to-point conversation with one node; per-channel transport picks the lane.

```json
{
  "name": "servo", "protocol": "canopen", "interface": "can0", "node_id": 34,
  "poll_interval_ms": 100, "heartbeat_timeout_ms": 3000, "start_on_connect": true,
  "channels": [
    { "name": "statusword",      "index": 24641, "sub_index": 0, "data_type": "u16", "access": "read",  "transport": { "kind": "tpdo", "slot": 1, "byte_offset": 0 } },
    { "name": "controlword",     "index": 24640, "sub_index": 0, "data_type": "u16", "access": "write", "transport": { "kind": "rpdo", "slot": 1, "byte_offset": 0 } },
    { "name": "target_velocity", "index": 24831, "sub_index": 0, "data_type": "i32", "access": "write", "transport": { "kind": "sdo" }, "failsafe": 0 }
  ]
}
```

- `interface`: SocketCAN name (`can0`) on a Linux edge, or `"_sim"` (default on creation). Ops bring the real one up: `ip link set can0 up type can bitrate 500000`.
- `index`/`sub_index`: object-dictionary address, decimal (`24641` = `0x6041`); editor renders hex.
- `transport`: `{"kind":"sdo"}` polls/writes via SDO at `poll_interval_ms` (config-rate lane — setpoints, parameters). `tpdo`/`rpdo` ride process data on the CiA 301 predefined COB-IDs (`slot` 1–4, `byte_offset` into the ≤8-byte frame) using the node's existing mapping. Objects >4 bytes (segmented SDO) unsupported — bind a scalar.
- `heartbeat_timeout_ms`: no heartbeat this long → unhealthy (inputs freeze at last-known); `0` disables (SDO failures flip health instead).
- A healthy heartbeat is not a channel measurement. Unreceived inputs remain stale, and after link loss each channel needs a new TPDO/SDO sample before it becomes fresh again; heartbeat recovery alone does not revive its old value.
- `start_on_connect`: NMT Start so a pre-operational node enters Operational (PDOs only run there). Leave on unless another master owns NMT.
- `failsafe`: as OPC UA — only `write` channels with a value are written on trip; the adapter never sends NMT Stop (other tools may share the bus).

---

## Northbound (northbound.toml — MQTT to supOS / Tier0)

How the **edge runtime** publishes live data up to the plant platform. MQTT only. `cs get northbound --etag-file northbound.etag` / `cs set northbound --from - --if-match @northbound.etag`, or edit `northbound.toml`; the edge applies it at startup (redeploy/restart to change).

```json
{
  "mqtt": {
    "enabled": true, "broker_host": "10.0.0.5", "broker_port": 1883,
    "client_id": "", "username": "", "password": "", "topic_prefix": "",
    "publish_interval_ms": 1000, "qos": 0, "allow_write": false
  }
}
```

- `topic_prefix` defaults to `ia2/<project>`; `client_id` to `ia2-<project>`.
- The retained `<prefix>/status` is `online`, `offline` or `degraded`. A terminal scan fault, lost snapshot task or oversized frame stops the snapshot feed and sets `degraded`.
- Use `run_id` and `sequence` in `<prefix>/snapshot` to identify stale data. Wide integer readings outside the JSON safe range are typed IEC strings.
- If already enabled, `<prefix>/write` accepts a non-retained message such as `{"name":"sp_flow","value":12.5,"run_id":"<current run id>"}`. Use typed strings for wide integers. Never retain commands. A missing run ID leaves a write unguarded. Check `/audit` for the outcome and the [edge contract](../../../../docs/edge-deploy.md#mqtt-publishing-and-writes) for replay limits.
- `allow_write` is **off by default** — making the link a control path is an explicit decision. Writes are one-shot (program can overwrite next scan); latch setpoints in program logic.

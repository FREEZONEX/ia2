# HMI — generating operator screens

A screen is one JSON document under the project's `hmi/` directory,
addressed by slug like a POU (`cs get hmi/overview`). You author it the way
you author everything else in IA2: through the CLI against the running
server, with the IDE reflecting every change live. The intended rhythm is
**generate a baseline, then reshape it element by element** — each `cs hmi
op` batch renders immediately in any open canvas with a brief spawn
animation on exactly the nodes you touched, so the human watches the screen
assemble as you work. Prefer many small op batches over one big save: the
live feedback is the point, and atomic batches keep every intermediate
state valid.

## The workflow

Read `VarValue.numeric` for live bindings and plots. Null is a gap.
Integers beyond the JavaScript safe range still have exact display text
in `value`. Only legacy snapshots omit `numeric` and need the typed text
fallback. `access` restricts HMI commands to variables marked `write`
when that field is present. A toggle needs binary feedback. A relative
step needs a finite reading. The runtime applies write policy again and
the panel reports the applied value after a clamp. A device delivery
warning can accompany a successful VM write.

For live data, inspect `VarValue.input.stale` as well as feed liveness. Mapped
inputs identify their `device` and `channel`; stale inputs are last-known, not
fresh measurements. HMI bindings/interlocks treat them as unknown, affected
nodes show a quality warning, and trends leave a gap. Unrelated healthy values
remain usable. This is direct input provenance, not dependency tracking through
PLC calculations. Device loss also raises `__device/<name>` automatically after
1 s; see [alarms and history](09-sim-alarms.md).

On the IDE and standalone screens, binary status symbols and buttons with
`bind.on` show **Unknown** for absent or unusable feedback and **Stale**
when the mapped input or scan has expired. Alarm-only indicators (`bind.alarm`
without `bind.on`) follow `bind.alarm` for quality, and row symbols (`indicator`,
`switch`) place the quality chip inline so icons and alarm badges stay visible.
Small glyphs use a question mark or clock. A current fault can be visible while
its equipment state is unknown.

`cs hmi generate overview` builds a deterministic operator screen from
PROGRAM instances, I/O metadata and alarms. The signal diagram pairs
commands and feedback within each instance. Each arrow follows its own
tag. A command alone leaves the equipment state unknown. Review the
pairings before use. Draw material pipes only from a verified process
diagram and use measured flow for their animation.

The diagram highlights up to four machines, a vessel and three process
values. Horizontal `analog` symbols show PV and SP together. The generator
uses declared ranges or 0–100 for percentages. Unscaled tank readings
omit fill and unscaled analog values omit the rail. Set `lo` and `hi` only
when the normal band is known. Cards below contain PROGRAM and device
tags, with editable controls for eligible commands and setpoints.
Declared and mapped inputs are read-only. Trend, alarm list and operation
panels appear when applicable. The Controls view keeps status indicators
and hides diagram copies (`geometry: true` on indicators or text).
See [the device-free loop example](../../../../examples/loop_overview).

If the screen already exists, generate returns 409 unless you pass
`--force`. Never force over a curated screen without asking.

Before writing ops, run `cs get hmi/overview --etag-file overview.etag > overview.json`
and review that document. `cs get hmi-symbols` prints the palette contract (each built-in symbol's
bindable keys, props and default size); `cs check hmi/overview` validates
structure and warns about bindings that name variables no POU declares.
In the following sequences, use the captured version for the first batch and
the saved version for each dependent batch. Stop the sequence if an edit fails.

```bash
# move the trend, retitle the screen
echo '[{"op":"update_node","id":"trend_main","patch":{"x":24,"y":520,"w":1232}},
      {"op":"set_meta","title":"Carbonation — Overview"}]' | cs hmi op overview --from - --if-match @overview.etag --etag-file overview.etag

# add a tank wired to a level variable
echo '[{"op":"add_node","node":{"id":"tank_t201","type":"symbol","symbol":"tank",
       "x":80,"y":90,"w":140,"h":200,
       "props":{"label":"T-201","unit":"%"},
       "bind":{"value":"level_pct","alarm":"level_hh"}}}]' | cs hmi op overview --from - --if-match @overview.etag --etag-file overview.etag

# a valve the operator can command, with confirmation
echo '[{"op":"add_node","node":{"id":"valve_yv201","type":"symbol","symbol":"valve",
       "x":260,"y":250,"w":48,"h":48,"props":{"label":"YV-201"},
       "bind":{"open":"yv201_fb"},
       "action":{"tap":{"kind":"toggle","variable":"yv201_cmd","confirm":true}}}}]' \
  | cs hmi op overview --from - --if-match @overview.etag --etag-file overview.etag
```

The three op kinds beyond `add_node`: `update_node` shallow-merges a patch
(object fields like `bind`/`action`/`props` merge one level, scalars
replace, `null` deletes a key; `id` and `type` are immutable — remove and
re-add to change a node's type), `remove_node` deletes a node and its
subtree, `set_meta` edits title/level/grid. A batch is atomic: one bad op
rejects the whole batch with a message naming the op index, and the
document on disk is untouched. An outdated screen version gets HTTP 412 and
exit 2. Keep the operations, reload the screen and reconcile the edits before
retrying. The CLI writes `--etag-file` only after a successful edit. Use
`--force` only for an intentional edit of an existing screen without checking
its version. The IDE retains conflicting drafts for review.

Close the loop visually. After a few batches, render the screen and look
at it the way the Pencil workflow looks at a canvas: open
`http://127.0.0.1:3001/?project=NAME&hmi=overview` (or the vite dev port)
headless, screenshot, and judge your own layout — overlaps, crowding,
reading order, whether color is carrying state or decoration. Iterate with
more ops. When the program is running, bindings go live and the screenshot
shows real values, which is the strongest self-review available.

## The document model, briefly

Nodes are a closed set: `group` (absolute positioning only — flow
layouts are retired; lay children out with coordinates), `text`,
`value`, `symbol`, `trend`, `alarmbar`, `alarmlist`
(`{"type":"alarmlist","max_rows":N}` — an alarm-summary table with
per-row ack and pages of N rows, default eight. **Next** and **Previous**
page through all results. A returned alarm still needs acknowledgement
if it was unacknowledged. The list waits for the first poll and blocks
acknowledgement after a poll failure until the next successful poll.
After a missing ACK reply, it rechecks the list without repeating the command),
`button`, `input`, `nav`, `shape` (`rect` / `ellipse` / `line` / `polyline`;
`line`/`polyline` also support `radius` for rounded orthogonal pipe corners,
`casing: true` for double-wall process pipes, `arrow: true` for flow direction
heads, and `bind.flow` for animated directional flow streaks).
Arrange and Fit use the fixed document grid (default 1280×800, snap 8).
Order the nodes for reading in Controls as well as placing them on the grid. `bind` maps a prop to a variable — a bare
name in the common case, or `{"variable":"x_raw","expr":"x / 100",
"format":"%.1f"}` for scaling; names resolve exactly like the Monitor's,
including `instance.variable` on multi-PROGRAM runs. When the same bare
name exists in more than one PROGRAM the renderer shows "—" rather than
guessing, and `check` tells you to qualify it. Expressions see only
the single bound value `x` on purpose — logic that spans variables belongs
in a POU, not hidden in a screen. For a `WORD` status value such as `16#0027`,
a plain binding displays the original text and an expression can test a bit
with `x % 8 >= 4`. `BYTE`, `WORD`, `DWORD` and `LWORD` feedback also accepts
`2#` and `8#` notation. Arithmetic requires a value within the declared type's
width and JavaScript's safe integer range.

`action` is the only write path
(`write` / `toggle` / `pulse` / `set_value` / `nav`), every action is
declared in the reviewable document, and `confirm` defaults to true —
leave it on for anything that moves the plant. A pulse's 0-write is a
runtime-side guarantee (the request carries `pulse_ms`), so it survives
the operator's tab; keep `ms` under 10 s or check will tell you it's
really a toggle. Buttons also honour an optional `bind.on` — the button
lights while the bound value is truthy, so a toggle shows the state it
controls without a separate indicator. `bind.enable` gates a button or
input: 0 (or no live data) disables both the visual and the gesture —
hide Start while running with `{"variable":"running","expr":"!x"}`. The
`increment` action kind steps a setpoint from its LIVE value
(`{"kind":"increment","variable":"speed_sp","step":5,"min":0,"max":100}`)
— the widget's bounds are the safety envelope, and it refuses when no
live base exists. For a state toggle that should read as a switch rather
than a momentary button, use the `switch` symbol (rocker + ON/OFF
captions) with an `action.tap` toggle. `generate` also groups mapped
variables by device and qualifies shared names with `instance.variable`.
Regenerate after wiring changes. Check each qualified reference against
the actual instance, including tags published bare. A stale or ambiguous
binding cannot provide a write value. Older hosts omit `instances` in
snapshots, so use the exact published name on those hosts.

## Revalidating operator writes

The standalone panel requests `/events?delta=true` for variable values
and `/status?view=panel` for health, including a fresh request before
writing. Preserve both query strings through proxies. Full snapshots
and complete status also work. The panel projection omits the force
table and variable image, and reports only `attention` under `retain`.

On local screens, a change in device health triggers a status refresh.
Alarm bars share the read with the standalone header. The normal interval
is two seconds, with closely spaced changes coalesced. A new status
that disagrees with the latest snapshot about device problems triggers
one recheck 200 ms after the reply arrives. This gives the runtime time
to report recovery from a brief fault even when the first reply was slow.
Attached edge summaries retain their ten-second interval. Read actual
write receipts and feedback when checking an output. A refreshed alarm bar cannot
confirm delivery.

The canvas requires a connected feed with an advancing snapshot inside a
freshness budget: 2 seconds, or twice the runtime's scan cadence when that is
slower (capped at 30 s), because `scan_count` advances once per PLC scan and
`interval_ms` has no upper bound. The cadence is `scan_period_ms` from
`/status` where the runtime reports it, and the panel's own observed gaps
otherwise. Duplicate scans do not renew
freshness, one dropped frame does not widen the budget, and the learned cadence
is dropped on reconnect, restart or a stream repoint. Delayed status responses
from a previous connection/run cannot restore that old cadence. When the feed
exceeds its freshness budget, outstanding confirmations expire. After data
recovers, request the action again. Both no-confirm and
confirmed variable actions read fresh runtime status with a 2-second deadline,
then recheck connection/run generation, screen identity, Operate mode, current
`bind.enable` and the target variable's type before dispatch. A watchdog lock,
fault, pause, stopped runtime, stale data or missing enable binding value
refuses the action with a visible reason. Check the `CHECK I/O` badge and alarm bar for device issues. A rejected
Modbus output may coexist with current inputs. Other controls remain
available. A VM write receipt with `undelivered_device` names a device
with a known delivery issue. Never infer field action from the VM receipt. Reconnect does not send
an old confirmation or queue a retry. Navigation remains usable offline.

An IDE canvas attached to an edge is read-only. Navigation works. Pending
confirmations are cleared, and writes and alarm acknowledgements are disabled.
Trends use only live edge snapshots. Alarm lists show a standing count from
the edge status proxy when available. Use the standalone edge panel for
stored history, alarm details and acknowledgement. The local IDE and
standalone panel backfill only the displayed run. They resolve bindings
to published names and request the visible interval in batches. A trend
holds up to 4,096 points. Read `history/previous` separately for a prior
recording.

The confirmed value stays exactly as displayed; pulse reset remains runtime-side.
A document reload invalidates old controls/confirmations. These UI checks do not
replace PLC interlocks or establish safety timing. Even a no-confirm Stop is a
variable write subject to these availability checks; retain independent stopping
means. Test browser confirmation races with the component's mocked host/live feed;
PLC scenarios alone cannot exercise a browser's pending-confirmation state.

## Maps: values become colors and words, declaratively

A binding spec can carry `map` — an ordered rule list applied after
`expr`, first match wins: `{"eq":1,"out":"RUNNING"}` matches exactly,
`{"min":80,"out":"alarm"}` and `{"min":50,"max":80,"out":"warn"}` match
half-open `[min,max)` ranges, and an entry with no condition is the
catch-all (put it last). The matched `out` string is the binding's output,
and it is the only way a value becomes a color or a word — there is no
scripting. Generic bind keys the renderer honors on top of each node's
own: `visible` on every node (0 hides the element), `color` on
`text`/`value`/`tank`/`bar`/`led`/`pipe`, `text` on text nodes, and
`fill`/`stroke` on shapes. Color outputs should speak tokens — `ok`,
`warn`, `alarm`, `info`, `muted`, `fg`, `agent`, `process` (product tone),
`ink` (the running/open fill) — which track the design system; any other string passes through as a literal CSS color when a
brand truly needs it. `"format":"%s"` shows the raw value text, which is
how STRING variables reach a screen.

Capture and review the original screen and its version as above before
authoring the following operations.

```bash
# temperature readout that turns amber above 50 and red above 80
echo '[{"op":"update_node","id":"temp_val","patch":{"bind":{"color":{
  "variable":"temp_c","map":[
    {"min":80,"out":"alarm"},{"min":50,"out":"warn"},{"out":"ok"}]}}}}]' \
  | cs hmi op overview --from - --if-match @overview.etag --etag-file overview.etag

# a state word instead of a number
echo '[{"op":"add_node","node":{"id":"phase_lbl","type":"text","text":"—",
  "x":80,"y":120,"style":"title",
  "bind":{"text":{"variable":"phase","map":[
    {"eq":0,"out":"IDLE"},{"eq":1,"out":"FILLING"},{"eq":2,"out":"CARBONATING"},
    {"out":"?"}]}}}}]' | cs hmi op overview --from - --if-match @overview.etag --etag-file overview.etag
```

## Style: high-performance HMI, already built in

The built-in symbols implement ISA-101 / high-performance HMI with
ISA-5.1 glyph shapes on the Tier0 neutrals, so a generated screen is
compliant by construction: gray equipment on a light gray field, state
carried by form (dark ink fill = running / open / on, hollow = stopped /
closed / off), product in a muted blue, and colour only for abnormal
states — always paired with a shape (alarm red + the "!" badge, warn amber
+ a triangle). Preserve that when you compose —
resist decorating. One alarm bar per screen at the top; group by process
area, reading left-to-right in flow order; use `level` honestly (1 plant
overview → 4 diagnostic detail) and `nav` nodes to descend, rather than
cramming levels together.

Seventeen symbols (see `cs get hmi-symbols` for each one's contract). Beyond the
original nine, reach for: `analog` — the moving analog indicator ISA-101
prefers over gauges (scale + shaded normal band via `lo`/`hi` props + live
pointer + `sp` bind for the setpoint tick); `bar` — linear fill, `h`/`v`;
`led` — headline numeric on a quiet plate for the one number the room reads
from across the floor; `sparkline` — axis-less inline history; `pipe` —
process line whose `flow` bind animates travel (sign flips direction, zero
is still); `fan` and `conveyor` — turn/travel while running. `valve` takes
`orientation: v` for vertical lines; `tank` takes a `color` bind/prop to
recolour the product. Text nodes
take `color`/`size`/`align`/`weight` props; shapes take
`fill`/`stroke`/`stroke_width`/`rx`/`dash`. Motion is state, not
decoration: fan blades turn slowly, flowing lines and running conveyors
travel, levels ease — and all of it is also legible from fill and shape
alone (reduced-motion clients
drop the animation, not the meaning).

The IDE lists a broken screen by slug with level 0 for repair. The panel
omits it. Check a file by its exact slug. Screen reads allow 16 MiB per
file. Listing and project validation accept 4,096 screens and 64 MiB in
total. HTTP 413 indicates the input is too large. HTTP 429 on a read
means the download or processing slots are busy.

## The screens travel with the project — the edge serves them

`cs deploy <edge>` ships the whole project directory, `hmi/` included —
plus the built web assets when the IDE server has them — so whatever
screens exist at deploy time are exactly what the edge box has. The
standard systemd unit starts the runtime with `--static-dir`, which
serves a standalone operator panel on the runtime's port. Keep regular
files inside the web bundle. Both `/hmi` and `/hmi/` list the deployed
screens and `/hmi/<screen>` renders one live against that
runtime's own `/events` and `/write` — same canvas, same confirm flows
as the IDE, no IDE required. The default bind is loopback (the ssh-tunnel
trust perimeter), so reach it through the tunnel `cs api POST
/api/edges/<edge>/attach` opens (`detach` to close), or widen
`--bind` in the unit as a deliberate ops decision when operator tablets
need direct access. The panel is read-only as a document (no arrange, no
ops); to change a screen, edit it in the project and redeploy.

## Visual validation in the IDE

Ordinary forms open in **Controls**. Mixed screens with framed equipment
open in **Overview**. Check that the control sections reflow when the pane
narrows. Supported frames become vertical process diagrams. Tap a device
to inspect its sheet and verify command and feedback separately. The sheet
reuses declared controls. When tanks share a reading, including case variants
or bare and qualified names, verify that the meter keeps its setpoint
controls. After closing and reopening a sheet, check
the canvas for delayed errors from the previous action.
Check the original drawing with Fit and verify
that unsupported mixed diagrams can pan independently. For a verified linear
model, the rectangle's optional `props.processPath` lists symbol IDs and
`props.processFlows` lists existing arrow IDs, one per segment. Do not infer
material flow from a command or placement. See docs/hmi-design.md.
To keep a diagram together, put its static rectangle first and follow it with its contents,
including the labels. Keep all extents inside the frame. Unframed or
ambiguous drawings open in **Fit**. Choose **Controls** for touch-sized
actions and readings without passive geometry. Choose **Fit** to inspect
the authored screen, then **100%** to check actual sizes. Draft inputs and
trend scale survive resizing and view changes. Set `"shared_scale":true` on a trend to start its pens on a
common Y axis, for example a setpoint and feedback in the same units.
Omit it for independent per-series scales. On a trend, tap a point or focus the plot and use the arrow keys.
**Operate** permits configured writes, while **Arrange** only
edits layout. Switching modes invalidates pending confirmations and actions
still checking runtime status. Request the action again after returning to
Operate. An unsuccessful write, layout save or alarm acknowledgment stays visibly failed.

On matching builds the canvas sends the snapshot's `run_id` with a
write, and the alarm list binds each ACK to the run it polled. A changed
ID invalidates pending actions. After a 409 check the new program and
its feedback before requesting any new action. Legacy feeds without
IDs cannot detect a replacement during transport.

HMI numeric action values must be safe JavaScript integers for 64-bit
integer targets. The IDE monitor and `cs runtime write` accept exact
integer text above that range. LREAL travels as a typed literal. Read
the applied-value notice after a clamp and check device feedback.

Alarm lists show active or unacknowledged alarms by default. **Show all** includes
cleared and never-raised definitions; a never-raised timestamp is a dash. Check
both themes, the smallest intended window, trend bounds, and real changing values
before calling an HMI visually validated. Software simulation is not fieldbus proof.


Runtime output-latch status carries `failsafe_status` separately from
`watchdog_tripped`: pending attempts, adapter acknowledgements, and unconfirmed
device/error rows. Panels show these results alongside the latch cause; a
healthy transport or latch flag is not proof of physical safety. Simulated
acknowledgement verifies the software contract only. An omitted/null report
means acknowledgement is unavailable, not that every device was confirmed.
After Stop the IDE reports the retired run's output inhibition from
`teardown.watchdog_tripped` and `teardown.latch_reason`. Match the
project and run ID and wait for `teardown.pending` to clear.

## Grouped operating parameters

Use a native `operation` node with `group` set to the project operation
ID. The node reads engineering field labels, units and constraints
from the shared runtime endpoint. Enter ends field editing. Check and
Submit are explicit actions, refresh starts a new draft, and Start
references the PLC-accepted version. Keep Stop accessible during Check,
Submit and Start, and keep its confirmation visible. The UUID lookup
updates as the receipt advances and labels its last verified value during
a connection loss. Use the operation
ID when comparing a panel receipt with the CLI.
[Schema and behavior](../../../../docs/hmi-design.md#operation-node)

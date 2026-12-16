# Examples

Real, runnable IA2 examples. The project rows open with
`cs project open examples/<name>` (or the IDE's Open dialog);
`agent-harness/` is a runnable benchmark, not an openable project.

| Project | What it teaches |
|---|---|
| [`modbus_loopback/`](modbus_loopback) | Track 72% and 28% through the built-in Modbus TCP demo slave. Includes an editable operator screen and a setpoint tracking scenario. |
| [`loop_overview/`](loop_overview) | Generate a device-free HMI showing pump command and feedback, process values, trend and alarm history. |
| `sim_smoke/` | The **`cs sim` reference**: a tiny tank integrator, an `alarms.toml` high-level alarm, and `scenarios/fill.toml` proving fill → alarm → no-overflow. Run it: `cs project open examples/sim_smoke && cs sim run examples/sim_smoke/scenarios/fill.toml`. Also exercised by the cargo e2e test (`crates/cli/tests/sim_e2e.rs`). |
| `axis_capture_sim/` | Capture and replay of a simulated synchronized EtherCAT axis. The PLC consumes a request without enabling the axis. |
| `eg_gear_incycle/` | EtherCAT electronic gearing — on-the-fly, phase-continuous gear-ratio change against the `_sim` NIC. |
| [`native_st/`](native_st) | Calls across nested POU directories, named types, CASE dispatch, stateful blocks and timer behavior. |
| [`native_alarms/`](native_alarms) | Exact thresholds above 2^53, hysteresis, acknowledgement and journal entries. |
| [`native_channels/`](native_channels) | Indexed standard and user blocks, independent timers, private state and restoration by row and column. |
| [`native_selection/`](native_selection) | Lazy selectors, call counts, descending loops and arithmetic faults. |
| [`native_calendar/`](native_calendar) | Checked duration and civil-time operations including dates before 1970. |
| [`native_data/`](native_data) | Structured values, multidimensional indexing and variable-length reference parameters. |
| [`native_faults/`](native_faults) | Locate a bad subscript or division in ST. Follow a call from a ladder rung through an FBD block and an SFC action to the failing operator. |
| [`native_bulk/`](native_bulk) | Sparse edits, independent frame captures and full array assignment. |
| [`native_retain/`](native_retain) | Private, qualified retained cells and pulse recovery. |
| [`native_writes/`](native_writes) | Exact numeric and calendar writes, governance limits and two program instances. |
| `write_governance/` | Device-free scenario proving writes above/below the allowlist range are clamped and in-range values reach the program unchanged. |
| `execution_budget/` | Device-free scenario proving finite scans, an arming alarm, and termination of an ST infinite loop with `expect_fault`. |
| `nx6_modbus/` | Modbus-RTU (RS-485) wiring against a field-verified remote-IO coupler: meter-checked register map, iomap, task schedule. |
| `watchdog_latch/` | The **scan-watchdog latch** fixture: proves the overrun watchdog holds outputs off instead of quietly resuming. `burn_n` ships as 0 so a healthy host is the negative control; `scenarios/latch.toml` injects the stall (`inject` step) and asserts the latch (`expect_watchdog`). Run it: `cs project open examples/watchdog_latch && cs sim run examples/watchdog_latch/scenarios/latch.toml`. Bench procedure: `docs/bench/watchdog-latch-runbook.md`. |
| `supervisory-demo/` | The DCS-supervision shape: OPC UA southbound to a fake DCS (`cargo run -p iomap-opcua --example fake_dcs`), MQTT northbound config, an edge entry. |
| `agent-harness/` | The **replayable agent benchmark**: runner + grader + five tasks proving a coding agent can drive the full IA2 skill workflow offline (orient → author → check → sim proof → honest report). Not a `cs project open`-able project. Run it: `cd examples/agent-harness && ./run.sh claude-code t1-guided`; full story in `agent-harness/README.md`. |

Every example is plain text (TOML + ST + JSON; the harness adds bash)
— read them like code, copy them as starting points. If a doc
references an example that
isn't in this table, that's a bug (see `MEMORY/principles.md` § 3).

- `retain_recovery`: declared first-start defaults and a durable scalar checkpoint.
- `retain_required`: terminal startup rejection for missing required RETAIN state;
  run from a fresh copy. Both are device-free and exercised by the CLI sim e2e.

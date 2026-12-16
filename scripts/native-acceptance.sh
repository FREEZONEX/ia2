#!/usr/bin/env bash
# Invoked by python3 scripts/ia2_local.py [debug|release] in a private server.
set -euo pipefail
[[ -n "$IA2_AGENT_SESSION" && "$SRV" == http://127.0.0.1:* ]]
[[ "$HOME" == "$IA2_ACCEPTANCE_HOME" && "$HOME" == */ia2-local-* ]]
projects=(
    modbus_loopback native_alarms native_blocks native_bulk native_calendar
    native_channels native_data native_faults native_instances native_labels native_limits
    native_math native_refs native_selection native_st native_strings native_retain
    native_process native_recipes native_tasks native_writes
    axis_capture_sim cycle_handoff device_health eg_gear_incycle execution_budget
    loop_overview operation_smoke retain_recovery retain_required sim_smoke
    watchdog_latch write_governance
)
for project in control "${projects[@]}"; do
    [[ ! -e "$HOME/$project" ]]
done
cs --server "$SRV" api GET /health
cs --server "$SRV" ls projects
for project in "${projects[@]}"; do
    cp -R "examples/$project" "$HOME/$project"
done
# Both TCP fixtures use ports reserved by this invocation.
python3 - <<'PY'
from pathlib import Path
import os
transport = '[transport]\nkind = "tcp"\nhost = "127.0.0.1"\nport = '
for path, old, port in [
    ("modbus_loopback/devices/demo.toml", "5502", os.environ["IA2_DEMO_PORT"]),
    ("device_health/devices/bus0.toml", "65534", os.environ["IA2_UNAVAILABLE_PORT"]),
]:
    device = Path.home() / path
    text = device.read_text()
    if list(device.parent.iterdir()) != [device] or text.count(transport + old + "\n") != 1:
        raise RuntimeError(f"review changed transport before running {path}")
    device.write_text(text.replace(transport + old, transport + port))
PY
mkdir -p "$HOME/control/scenarios"
cp -R library/process-control/pous "$HOME/control/"
cp library/process-control/scenarios/demo-level.toml "$HOME/control/scenarios/"
printf 'name = "control"\nversion = "0.1"\n' > "$HOME/control/project.toml"
sed 's/"Main"/"demo_main"/' examples/native_st/tasks.toml > "$HOME/control/tasks.toml"
for project in control "${projects[@]}"; do
    directory="$HOME/$project"
    options=(--server "$SRV" --project "$project")
    sources=()
    while IFS= read -r -d '' source; do
        sources+=("$source")
    done < <(find "$directory/pous" -type f -name '*.st' -print0)
    cs "${options[@]}" check "${sources[@]}"
    cs "${options[@]}" project check "$directory"
    cs --server "$SRV" project open "$directory"
    if [[ -d "$directory/devices" ]]; then
        # Check what IA2 actually parsed before allowing a scan to run.
        cs "${options[@]}" --json ls devices | python3 -c '
import json, os, sys
project = sys.argv[1]
ports = {"modbus_loopback": int(os.environ["IA2_DEMO_PORT"]),
         "device_health": int(os.environ["IA2_UNAVAILABLE_PORT"])}
for device in json.load(sys.stdin):
    if device["protocol"] == "ethercat" and device["nic"] == "_sim":
        continue
    if device["protocol"] == "modbus" and project in ports:
        tcp = device["transport"]
        if (tcp["kind"], tcp["host"], tcp["port"]) == ("tcp", "127.0.0.1", ports[project]):
            continue
    raise RuntimeError(f"refusing non-simulated device in {project}")
' "$project"
    fi
    if [[ "$project" == eg_gear_incycle ]]; then
        # In logical time the negative limit is reached at exactly tick 10.
        # An extra cycle of stale engagement moves the entire rearm sequence.
        cs "${options[@]}" --json sim run --virtual "$directory/scenarios/rearm.toml" | python3 -c '
import json, sys
r = json.load(sys.stdin)
if (not r["ok"] or r["simulated_devices"] != ["servo"] or r["simulated_us"] != 232000
        or r["gear_ticks"] != 116 or r["invocations"] != 117):
    raise SystemExit(f"Unexpected gear run {r}")
'
    fi
    for scenario in "$directory"/scenarios/*.toml; do
        cs "${options[@]}" sim run "$scenario"
        cs "${options[@]}" runtime status --json | python3 -c '
import json, sys
r = json.load(sys.stdin)
if r["running"] or r["forces"]:
    sys.exit(f"runtime still active: {r}")
print("Stopped, no forces.", r.get("last_error") or "")
'
    done
    if [[ "$project" == native_alarms || "$project" == native_tasks || "$project" == native_math ]]; then
        python3 -B scripts/native_receipts.py "--${project#native_}"
    fi
    if [[ "$project" == native_st ]]; then
        cs "${options[@]}" runtime ack sample_ready
    fi
    if [[ "$project" == native_faults ]]; then
        python3 -B scripts/acceptance_faults.py
        if [[ "${IA2_ACCEPTANCE_WEB:-}" == 1 ]]; then
            node apps/web/scripts/check-native-faults.mjs
        fi
    fi
    if [[ "$project" == native_channels ]]; then
        python3 -B scripts/native_receipts.py --channels
    fi
    if [[ "$project" == native_instances ]]; then
        python3 -B scripts/native_receipts.py --instances
    fi
    if [[ "$project" == native_recipes ]]; then
        python3 -B scripts/native_receipts.py --recipes
    fi
    if [[ "$project" == native_retain ]]; then
        python3 -B scripts/native_receipts.py --paused-checkpoint
    fi
    if [[ "$project" == native_st || "$project" == native_writes ]]; then
        python3 -B scripts/native_receipts.py --scenarios "$project"
    fi
    if [[ "$project" == native_writes ]]; then
        cs "${options[@]}" run
        python3 -B scripts/native_receipts.py
        if [[ "${IA2_ACCEPTANCE_WEB:-}" == 1 ]]; then
            node apps/web/scripts/check-native-monitor.mjs
        fi
        cs "${options[@]}" stop
    fi
    cs "${options[@]}" get runtime/alarms
    cs "${options[@]}" project close
done
cs --server "$SRV" ls projects

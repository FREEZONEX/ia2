(* Device-free level and temperature model. All feedback is simulated. *)
PROGRAM mixer
VAR
    tank_level_pct : REAL := 42.0;
    tank_level_sp : REAL := 62.0;
    temp_c : REAL := 32.0;
    temp_sp : REAL := 47.0;
    inlet_pump_cmd : BOOL := TRUE;
    inlet_pump_fb : BOOL;
    agitator_cmd : BOOL := TRUE;
    agitator_running : BOOL;
    outlet_valve_open : BOOL;
    tank_level_hh : BOOL;
END_VAR

IF NOT inlet_pump_cmd OR tank_level_pct >= tank_level_sp THEN
    inlet_pump_fb := FALSE;
ELSIF tank_level_pct < tank_level_sp - 4.0 THEN
    inlet_pump_fb := TRUE;
END_IF;
outlet_valve_open := tank_level_pct > 5.0;
agitator_running := agitator_cmd AND tank_level_pct > 15.0;

IF inlet_pump_fb THEN
    tank_level_pct := tank_level_pct + 0.4;
END_IF;
IF outlet_valve_open THEN
    tank_level_pct := tank_level_pct - 0.1;
END_IF;
tank_level_hh := tank_level_pct > 80.0;
temp_c := temp_c + (temp_sp - temp_c) * 0.012;
END_PROGRAM

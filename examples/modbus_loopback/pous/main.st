(* Loopback demonstration only. No field devices. *)
PROGRAM main
VAR
    run_request : BOOL;
    flow_sp : REAL := 60.0;

    bus_ok : BOOL;
    poll_age_ms : DINT;
    fresh : BOOL;
    enable_cmd : BOOL;
    enable_fb : BOOL;
    valve_cmd : REAL;
    valve_fb : REAL;
    sim_flow : REAL;
    flow_fb : REAL;
    flow_error : REAL;
    tracking : BOOL;
END_VAR

(* Controller. Use the measurement read back from HR1. *)
fresh := bus_ok AND (poll_age_ms <= 200);
enable_cmd := run_request AND fresh AND (flow_sp >= 0.0) AND (flow_sp <= 100.0);
flow_error := flow_sp - flow_fb;
IF enable_cmd THEN
    valve_cmd := flow_sp + 0.7 * flow_error;
    IF valve_cmd > 100.0 THEN
        valve_cmd := 100.0;
    ELSIF valve_cmd < 0.0 THEN
        valve_cmd := 0.0;
    END_IF;
ELSE
    valve_cmd := 0.0;
END_IF;

(* First-order flow model. Only C0 and HR0 readbacks drive this state. *)
IF fresh AND enable_fb THEN
    sim_flow := sim_flow + 0.08 * (valve_fb - sim_flow);
ELSE
    sim_flow := 0.92 * sim_flow;
END_IF;

tracking := enable_cmd AND enable_fb AND (flow_error >= -0.5) AND (flow_error <= 0.5);
END_PROGRAM

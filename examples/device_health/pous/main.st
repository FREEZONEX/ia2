PROGRAM main
VAR
    input_value : INT;
    (* Deliberately optimistic initializers. This fixture never receives a reply. *)
    bus_ok : BOOL := TRUE;
    poll_age_ms : DINT := 5;
    incorrect_scans : DINT;
    ticks : DINT;
END_VAR
ticks := ticks + 1;
IF bus_ok OR (poll_age_ms <> 2147483647) THEN
    incorrect_scans := incorrect_scans + 1;
END_IF;
END_PROGRAM

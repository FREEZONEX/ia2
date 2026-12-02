PROGRAM main
VAR
    staged_speed, staged_ramp, staged_hold : DINT;
    commit_request, commit_seen, accepted_version : DINT;
    accepted_speed, accepted_ramp, accepted_hold : DINT;
    start_request, start_seen, run_version, run_state : DINT;
    stop_request, stop_seen : DINT;
    stop_feedback, commit_ready, start_ready : BOOL;
    issued_start_count, issued_stop_count, elapsed_ticks : DINT;
    usable_version : DINT;
    running_speed, running_ramp, running_hold : DINT;
    active_axis_a, active_axis_b, guard_tripped : BOOL;
    test_permission : BOOL := TRUE;
    test_feedback_online : BOOL := TRUE;
    test_mute_start, test_hold_commit, test_reject_commit, test_external_plan, pilot : BOOL;
END_VAR

(* The simulated machine owns its interlocks and all feedback. Stop is
   evaluated before Commit or Start and discards both request markers. *)
IF stop_request > stop_seen THEN
    stop_seen := stop_request;
    issued_stop_count := issued_stop_count + 1;
    usable_version := 0;
    commit_request := 0;
    start_request := 0;
    IF run_state = 1 THEN
        run_state := 4;
    END_IF;
ELSE
    IF run_state = 1 THEN
        IF NOT test_permission THEN
            run_state := 3;
            guard_tripped := TRUE;
        ELSE
            elapsed_ticks := elapsed_ticks + 1;
            IF elapsed_ticks >= running_ramp + running_hold THEN
                run_state := 2;
            END_IF;
        END_IF;
    END_IF;

    (* PLC-local version change stands in for a separate engineering source. *)
    IF test_external_plan AND (run_state <> 1) THEN
        accepted_speed := 5000;
        accepted_ramp := 25;
        accepted_hold := 40;
        accepted_version := accepted_version + 1;
        usable_version := 0;
        test_external_plan := FALSE;
    END_IF;

    IF (commit_request > commit_seen) AND NOT test_hold_commit THEN
        commit_seen := commit_request;
        IF (run_state <> 1) AND test_permission AND NOT test_reject_commit
            AND (commit_request > accepted_version)
            AND (staged_speed >= 1000) AND (staged_speed <= 120000)
            AND (staged_ramp >= 10) AND (staged_ramp <= 100)
            AND (staged_hold >= 10) AND (staged_hold <= 225)
            AND (1000 * staged_ramp >= staged_speed)
            AND (staged_ramp + staged_hold <= 250) THEN
            accepted_speed := staged_speed;
            accepted_ramp := staged_ramp;
            accepted_hold := staged_hold;
            accepted_version := commit_request;
            usable_version := commit_request;
            guard_tripped := FALSE;
        END_IF;
        commit_request := 0;
    END_IF;

    IF start_request > start_seen THEN
        IF NOT test_mute_start THEN
            start_seen := start_request;
            IF test_permission AND (run_state <> 1) AND (start_request = usable_version) THEN
                usable_version := 0;
                running_speed := accepted_speed;
                running_ramp := accepted_ramp;
                running_hold := accepted_hold;
                run_version := start_request;
                run_state := 1;
                elapsed_ticks := 0;
                issued_start_count := issued_start_count + 1;
            END_IF;
        END_IF;
        start_request := 0;
    END_IF;
END_IF;

active_axis_a := run_state = 1;
active_axis_b := active_axis_a;
stop_feedback := test_feedback_online AND NOT active_axis_a AND NOT active_axis_b;
commit_ready := (run_state <> 1) AND test_permission;
start_ready := commit_ready AND (usable_version > 0);
END_PROGRAM

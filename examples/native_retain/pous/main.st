(* Both channels own a private counter. Only its count survives restarts. *)
FUNCTION_BLOCK PartCounter
VAR_INPUT
    advance, clear : BOOL;
END_VAR
VAR_OUTPUT
    total : DINT;
END_VAR
VAR RETAIN
    count : DINT;
END_VAR
VAR
    edge : R_TRIG;
END_VAR
edge(CLK := advance);
IF clear THEN
    count := 0;
ELSIF edge.Q THEN
    count := count + 1;
END_IF;
total := count;
END_FUNCTION_BLOCK

FUNCTION_BLOCK Channel
VAR_INPUT
    pulse, clear : BOOL;
END_VAR
VAR_OUTPUT
    actual : DINT;
END_VAR
VAR
    parts : PartCounter;
END_VAR
parts(advance := pulse, clear := clear, total => actual);
END_FUNCTION_BLOCK

PROGRAM Main
VAR RETAIN
    momentary, overridden : BOOL;
END_VAR
VAR
    left, right : Channel;
    leftPulse, rightPulse, resetBoth : BOOL;
    leftCount, rightCount : DINT;
    count : DINT := 17;
    idle : BOOL;
END_VAR
left(pulse := leftPulse, clear := resetBoth, actual => leftCount);
right(pulse := rightPulse, clear := resetBoth, actual => rightCount);
idle := NOT (leftPulse OR rightPulse OR resetBoth);
END_PROGRAM

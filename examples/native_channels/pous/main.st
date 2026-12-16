(* Six independent counters. Only the selected unit accepts a part.
   The selector executes once, even when an input changes its source. *)
FUNCTION Choose : DINT
VAR_INPUT column : DINT; END_VAR
VAR_IN_OUT evaluations : DINT; END_VAR
evaluations := evaluations + 1;
Choose := column;
END_FUNCTION

FUNCTION AcceptPart : BOOL
VAR_INPUT present : BOOL; END_VAR
VAR_IN_OUT cursor : DINT; END_VAR
cursor := cursor + 1;
AcceptPart := present;
END_FUNCTION

FUNCTION_BLOCK Station
VAR_INPUT
    part, clear : BOOL;
    tag : WSTRING[12];
END_VAR
VAR_IN_OUT events : DINT; END_VAR
VAR_OUTPUT
    total : DINT;
    caption : WSTRING[16];
END_VAR
VAR edge : R_TRIG; END_VAR
VAR RETAIN pieces : DINT; END_VAR
edge(CLK := part);
IF clear THEN
    pieces := 0;
ELSIF edge.Q THEN
    pieces := pieces + 1;
    events := events + 1;
END_IF;
caption := CONCAT(tag, "线");
total := pieces;
END_FUNCTION_BLOCK

PROGRAM Channels
VAR
    stations : ARRAY[-1..0, 2..4] OF Station;
    counters : ARRAY[-1..0] OF CTU;
    delays : ARRAY[-1..0] OF TON;
    row : DINT := -1;
    column : DINT := 2;
    r, c, cursor, reads, events, selected, first, last, view : DINT;
    pulse, resetAll, ready, cleared, reached, otherReached, labelsOk, upperDone : BOOL;
    result : WSTRING[16];
    countLow, countHigh : INT;
    tally : ARRAY[-1..0] OF INT;
END_VAR

IF NOT ready OR resetAll THEN
    FOR r := LOWER_BOUND(stations, 1) TO UPPER_BOUND(stations, 1) DO
        FOR c := LOWER_BOUND(stations, 2) TO UPPER_BOUND(stations, 2) DO
            stations[r,c](part := FALSE, clear := resetAll, tag := "空", events := events);
        END_FOR;
    END_FOR;
    ready := TRUE;
    events := 0;
END_IF;
cleared := resetAll;

cursor := column;
reads := 0;
stations[row, Choose(cursor, reads)](
    part := AcceptPart(pulse, cursor), clear := resetAll,
    tag := SEL(row = 0, "甲", "乙"), events := events,
    total => selected, caption => result);
first := stations[-1,2].total;
last := stations[0,4].total;
view := stations[row,column].total;
labelsOk := result = stations[row,column].caption AND
            result = SEL(row = 0, "甲线", "乙线");

FOR r := -1 TO 0 DO
    counters[r](CU := r = row AND pulse, R := resetAll, PV := 10, CV => tally[r]);
    delays[r].IN := r = row AND pulse;
END_FOR;
delays[-1](PT := T#50ms);
delays[0](PT := T#50ms, Q => upperDone);
countLow := tally[-1];
countHigh := counters[0].CV;
reached := delays[row].Q;
otherReached := delays[-1 - row].Q;
END_PROGRAM

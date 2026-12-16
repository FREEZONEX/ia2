(* Count the terms of a sampled ramp. The last counter, wrapped
   narrow accumulator and running remainder are all observable. *)
FUNCTION RampCheck : BOOL
VAR_INPUT stress : BOOL; increment : DINT; END_VAR
VAR
    total, reduced, offset, i : DINT;
    chunk, small : SINT;
    position, count : ULINT;
    scratch, lastRaw : DINT;
END_VAR

FOR i := 99 TO -3 BY increment DO total := total + i; END_FOR;
RampCheck := (i = -6) AND (total = 1680);
FOR i := 1 TO 256 DO reduced := (reduced + i) MOD 1000; END_FOR;
FOR i := -1 TO -256 BY -1 DO offset := (i + offset) MOD -1000; END_FOR;
RampCheck := RampCheck AND reduced = 896 AND offset = -896;

(* Wrap before applying MOD. The compiler must retain the intermediate
   store in the second loop, even though the statement shape is similar. *)
small := 119;
FOR chunk := 1 TO 5 DO small := (small + 11) MOD 100; END_FOR;
FOR i := 1 TO 12 DO
    lastRaw := scratch + i;
    scratch := lastRaw MOD 10;
END_FOR;
RampCheck := RampCheck AND small = 18 AND lastRaw = 18 AND scratch = 8;

FOR position := ULINT#18446744073709551610 TO ULINT#18446744073709551614 DO
    count := count + position;
END_FOR;
RampCheck := RampCheck AND count = ULINT#18446744073709551596
             AND position = ULINT#18446744073709551615;

IF stress THEN
    FOR i := 1 TO 3000000 DO reduced := (reduced + i) MOD 1000; END_FOR;
    RampCheck := reduced = 896;
END_IF;
END_FUNCTION

(* A selector must execute once. Unselected calls, divisions and
   subscripts must have no effects. There are no field devices. *)
FUNCTION ReadChannel : DINT
VAR_INPUT channel : DINT; END_VAR
VAR_IN_OUT calls : DINT; END_VAR
calls := calls + 1;
ReadChannel := channel;
END_FUNCTION

TYPE
    Reading : STRUCT
        count : INT;
        good : BOOL;
    END_STRUCT;
END_TYPE

PROGRAM Selection
VAR
    channel, selects, reads, chosen, sizeSeen, fields : DINT;
    upper, safe, zero, folded : BOOL;
    caption : WSTRING[12];
    buffer : ARRAY[1..2] OF DINT := [12, 48];
    standby, sample, backup, current : Reading;
    firstChannel : DINT := 1;
    lastChannel : DINT := 7;
    stride : DINT := 2;
    visits, total, nextChannel, operands : DINT;
    cursor : SINT;
    stopAt : DINT := 20;
    endSample, stepSample : DINT;
    exponent : INT := -3;
    base : DINT := 2;
    correctPower, logicalValues : BOOL;
    fraction : REAL := 0.25;
    negative : LREAL := -2.75;
    negativeZero : LREAL := -0.0;
    foldedFraction : BOOL := LREAL_TO_BOOL(LREAL#-0.125);
    initial : DINT := MUX(1, 10, 20, 30);
    initialGuard : BOOL := TRUE OR_ELSE FALSE;
    totalsOk, largeRamp : BOOL;
    rampStep : DINT := -3;
END_VAR
selects := 0;
reads := 0;
chosen := MUX(K := ReadChannel(channel, selects),
              IN2 := ReadChannel(48 / channel, reads),
              IN0 := -1,
              IN1 := ReadChannel(buffer[channel], reads));
caption := MUX(DINT_TO_BYTE(channel), "停", CONCAT("取", "样"), "备用通道");
sizeSeen := LEN(caption);
standby.count := 2;
sample.count := 4;
backup.count := 6;
current := MUX(channel, standby, sample, backup);
fields := current.count;
upper := channel = 2 AND_THEN 48 / channel = 24;
safe := channel = 0 OR_ELSE buffer[channel] > 0;
zero := channel = 0 AND_THEN TRUE;
folded := initialGuard AND initial = 20;
correctPower := EXPT(base, exponent) = 0.125 AND BYTE#2 ** exponent = 0.125;

(* Converting a real value to BOOL tests for zero before rounding. *)
logicalValues := foldedFraction AND REAL_TO_BOOL(fraction)
                 AND LREAL_TO_BOOL(negative) AND NOT LREAL_TO_BOOL(negativeZero)
                 AND NOT REAL_TO_BOOL(REAL#0.0) AND REAL_TO_BOOL(REAL#2.0)
                 AND REAL_TO_INT(fraction) = 0 AND LREAL_TO_INT(negative) = -3;

(* Sample the three expressions once. Changes made inside the body
   must not affect the step or the limit of this traversal. *)
endSample := lastChannel;
stepSample := stride;
operands := 0;
visits := 0;
total := 0;
FOR cursor := ReadChannel(firstChannel, operands)
        TO ReadChannel(endSample, operands)
        BY ReadChannel(stepSample, operands) DO
    endSample := -100;
    stepSample := 0;
    visits := visits + 1;
    IF cursor = stopAt THEN EXIT; END_IF;
    IF cursor = 3 THEN CONTINUE; END_IF;
    total := total + cursor;
END_FOR;
nextChannel := cursor;
totalsOk := RampCheck(largeRamp, rampStep);
END_PROGRAM

PROGRAM Calibrate
VAR
    raw : ARRAY[-2..4] OF REAL := [0.0, 0.0, 4097.0, 3.0, 5.0, -3.0, 6.0];
    adjusted : ARRAY[0..5] OF REAL;
    sensor, dependent, indexed, afterScale : DINT;
    top : DINT := 4;
    gain : REAL := 2.5;
    bias : REAL := -1.5;
    firstReading, lastReading, rounded : REAL;
    wideRaw : ARRAY[0..31] OF LREAL := [134217729.0];
    wideAdjusted : ARRAY[0..31] OF LREAL;
    wideRounded : LREAL;
END_VAR
VAR_TEMP
    localRow : ARRAY[0..3] OF DINT := [2, 3, 4, 5];
    positionRow : ARRAY[0..3] OF DINT;
END_VAR
(* The rounded REAL product is 16785408.0. A fused operation would return 1.0. *)
FOR sensor := 0 TO 0 DO
    adjusted[sensor] := raw[sensor] * 4097.0 + (-16785408.0);
END_FOR;
rounded := adjusted[0];
(* (2^27 + 1)^2 rounds down by one in LREAL before subtraction. *)
FOR sensor := 0 TO 31 DO
    wideAdjusted[sensor] := wideRaw[sensor] * LREAL#134217729.0 + LREAL#-18014398777917440.0;
END_FOR;
wideRounded := wideAdjusted[0];
FOR sensor := 1 TO top DO
    adjusted[sensor] := raw[sensor] * gain + bias;
END_FOR;
FOR sensor := top TO 1 BY -1 DO
    adjusted[sensor] := adjusted[sensor] * 2.0 + 1.0;
END_FOR;
afterScale := sensor;
firstReading := adjusted[1];
lastReading := adjusted[4];
(* Both coefficients below change during the loop. *)
FOR sensor := 0 TO 3 DO
    localRow[sensor] := localRow[sensor] * localRow[0] + 1;
END_FOR;
FOR sensor := 0 TO 3 DO
    positionRow[sensor] := localRow[sensor] * sensor + 1;
END_FOR;
dependent := localRow[3];
indexed := positionRow[3];
END_PROGRAM

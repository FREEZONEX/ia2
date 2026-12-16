(* Update one raw sample and recalibrate the bank with the current coefficients. *)
PROGRAM main
VAR src, dst : ARRAY[0..8191] OF REAL;
    i, position : DINT;
    gain : REAL := 2.5;
    bias : REAL := -1.5;
    view : REAL;
END_VAR
position := (position + 17) MOD 8192;
src[position] := DINT_TO_REAL(position);
FOR i := 0 TO 8191 DO
    dst[i] := src[i] * gain + bias;
END_FOR;
view := dst[position];
END_PROGRAM

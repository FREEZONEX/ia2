(* Fill, change a single moving sample, copy and sum the entire bank. *)
PROGRAM main
VAR src, dst : ARRAY[0..8191] OF DINT;
    cycles, position, i, checksum, view : DINT;
END_VAR
cycles := (cycles MOD 65536) + 1;
FOR i := 0 TO 8191 DO
    src[i] := cycles;
END_FOR;
position := (cycles * 137) MOD 8192;
src[position] := cycles + 41;
FOR i := 0 TO 8191 DO
    dst[i] := src[i];
END_FOR;
checksum := 0;
FOR i := 0 TO 8191 DO
    checksum := checksum + dst[i];
END_FOR;
view := dst[position];
END_PROGRAM

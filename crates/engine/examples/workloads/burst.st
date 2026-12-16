PROGRAM main
VAR src, dst : ARRAY[0..16383] OF DINT;
    cycles, cell, i, view : DINT;
END_VAR
cycles := (cycles MOD 65536) + 1;
FOR i := 0 TO 31 DO
    cell := (cycles * 137 + i * 503) MOD 16384;
    src[cell] := cycles + i;
END_FOR;
dst := src;
src[cell] := 0;
view := dst[cell];
END_PROGRAM

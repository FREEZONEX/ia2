PROGRAM main
VAR src, dst : ARRAY[0..16383] OF DINT;
    cycles, cell, previous, view, stale : DINT;
END_VAR
cycles := (cycles MOD 65536) + 1;
cell := (cycles * 137) MOD 16384;
src[cell] := cycles;
dst := src;
src[cell] := 0;
view := dst[cell];
stale := stale + dst[previous];
previous := cell;
END_PROGRAM

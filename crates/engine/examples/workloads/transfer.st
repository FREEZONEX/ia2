PROGRAM main
VAR src, dst : ARRAY[0..16383] OF DINT;
    cycles, view : DINT;
END_VAR
cycles := cycles + 1;
src[16383] := cycles;
dst := src;
src[16383] := 0;
view := dst[16383];
END_PROGRAM

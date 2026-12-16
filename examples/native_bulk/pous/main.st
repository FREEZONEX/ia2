(* Calibrate one point, take a value snapshot, then reuse the workspace.
   The receiver has a different initial value and a separate writer. *)
TYPE Trace : ARRAY[-512..511] OF DINT; END_TYPE

FUNCTION SetPoint : DINT
VAR_IN_OUT point : DINT; END_VAR
VAR_INPUT requested : DINT; END_VAR
point := requested;
SetPoint := point;
END_FUNCTION

PROGRAM Main
VAR
    source : Trace := [200(0), 11];
    saved : Trace := [200(0), -7];
    reading : DINT := 25;
    useBackup : BOOL;
    actual, copied, original, initialPoint, clean, total, i : DINT;
    shadow, blank : Trace;
    emptyPoint : DINT;
    probeIndex : DINT := 511;
    resetOK : BOOL;
END_VAR
VAR_TEMP
    scratch : Trace := [2(13), 5];
    marker : DINT := -17;
    nextFrame : Trace;
END_VAR
IF useBackup THEN
    actual := SetPoint(source[-4], -30);
ELSE
    actual := SetPoint(source[-4], reading);
END_IF;
saved := source;
source[-4] := 0;
copied := saved[-4];
original := source[-4];
initialPoint := saved[-312];
clean := saved[67];
total := 0;
FOR i := -512 TO 511 DO
    total := total + saved[i];
END_FOR;
(* The next copy must undo this write, even when the source never changes here. *)
saved[67] := 9;
shadow := blank;
emptyPoint := shadow[511];
(* Temporary frames regain both the prefix and the unwritten tail.
   The marker separates two large zero runs in the initial image. *)
resetOK := (scratch[-512] = 13) AND (scratch[-510] = 5)
    AND (scratch[probeIndex] = 0) AND (marker = -17)
    AND (nextFrame[-512] = 0) AND (nextFrame[511] = 0);
scratch[-512] := reading;
scratch[probeIndex] := actual;
marker := 0;
nextFrame := scratch;
nextFrame[511] := 1;
END_PROGRAM

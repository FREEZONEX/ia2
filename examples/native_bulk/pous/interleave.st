(* A multiplexed rack reports one group of inputs per pass. Decode only
   that group, then inspect the selected samples in reverse wire order. *)
PROGRAM Interleave
VAR
    firstWire : DINT;
    wirePitch : DINT := 3;
    wire, afterDecode, afterReview : DINT;
    wireRaw, wireCode : ARRAY[0..255] OF DINT;
    wireHot : ARRAY[0..255] OF BOOL;
    trims : ARRAY[0..255] OF REAL := [1.0, 0.0, 0.0, 16777216.0, 0.0, 0.0, -16777216.0];
    trimSum : REAL;
    hotWires, wireSum, wireOne : DINT;
    hotAddresses, rackOffset, signature : DINT;
END_VAR

FOR wire := 0 TO 255 DO wireRaw[wire] := wire; END_FOR;
FOR wire := 0 TO 255 DO wireCode[wire] := -1; END_FOR;
FOR wire := firstWire TO 255 BY wirePitch DO
    wireCode[wire] := wireRaw[wire] * 4 + 1;
END_FOR;
afterDecode := wire;
wireOne := wireCode[1];

hotWires := 0;
hotAddresses := 0;
signature := 0;
wireSum := 0;
trimSum := 0.0;
(* At pitch 3, adding trims in ascending order would round 1 + 2^24
   down to 2^24 and lose the residual. The reverse sum must be 1. *)
FOR wire := afterDecode - wirePitch TO firstWire BY -wirePitch DO
    wireHot[wire] := FALSE;
    IF wireCode[wire] >= 801 THEN
        wireHot[wire] := TRUE;
        hotWires := hotWires + 1;
        hotAddresses := hotAddresses + wire + 1;
    END_IF;
    (* A weighted checksum distinguishes swapped samples with equal sums. *)
    signature := signature + (wireCode[wire] + rackOffset + wirePitch * wire) * wire;
    wireSum := wireSum + wireCode[wire];
    trimSum := trimSum + trims[wire];
END_FOR;
afterReview := wire;
END_PROGRAM

(* Two independently triggered captures of a rolling work area.
   A consumer can mark its local copy without modifying the source. *)
TYPE Frame : ARRAY[-17..495] OF DINT; END_TYPE
FUNCTION RecordPoint : DINT
VAR_IN_OUT value : DINT; END_VAR
VAR_IN_OUT CONSTANT echo : DINT; END_VAR
VAR_INPUT reading : DINT; END_VAR
value := reading;
RecordPoint := echo;
END_FUNCTION

PROGRAM Capture
VAR
    work : Frame := [17, 18];
    first : Frame := [17, 18];
    second : Frame := [4];
    takeFirst, takeSecond : BOOL := TRUE;
    markFirst, stampEnds, initialized : BOOL;
    startupHead, startupSample : DINT;
    position, width, request, idx : DINT;
    currentPoint, firstPoint, secondPoint, lastEdit : DINT;
END_VAR
(* Before the first capture, change one cell on each side. *)
IF NOT initialized THEN
    first[position - 17] := -99;
    work[(position + 1) MOD 513 - 17] := 73;
END_IF;
IF markFirst THEN
    lastEdit := RecordPoint(first[position - 17], first[position - 17], -99);
END_IF;
FOR idx := 0 TO width - 1 DO
    lastEdit := RecordPoint(work[(position + idx) MOD 513 - 17],
                            work[(position + idx) MOD 513 - 17], request + idx);
END_FOR;
(* A header and a trailer surround the rolling samples. A consumer's
   private change to the trailer must also disappear on recapture. *)
IF stampEnds THEN
    work[-17] := request;
    work[495] := -request;
    first[495] := -7;
END_IF;
IF takeFirst THEN first := work; END_IF;
IF takeSecond THEN second := work; END_IF;
IF NOT initialized THEN
    startupHead := first[-17];
    startupSample := first[-16];
    initialized := TRUE;
END_IF;
currentPoint := work[position - 17];
firstPoint := first[position - 17];
secondPoint := second[position - 17];
END_PROGRAM

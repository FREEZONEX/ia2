PROGRAM Process256
VAR
    scanNo, phaseShift, channel, highCount : DINT;
    frameCode, traceCode, firstCode, markCode : DINT;
    raw : ARRAY[0..255] OF DINT;
    scaled : ARRAY[0..255] OF REAL;
    high : ARRAY[0..255] OF BOOL;
    total : REAL;
END_VAR

(* After 127 * 8192 scans all raw values and latches return to zero. *)
IF scanNo = 1040384 THEN
    scanNo := 0;
    traceCode := 0;
    markCode := 0;
END_IF;
scanNo := scanNo + 1;
phaseShift := scanNo MOD 127;
frameCode := 0;
highCount := 0;
total := REAL#0.0;

FOR channel := 0 TO 255 DO
    raw[channel] := (raw[channel] + phaseShift + 37 * channel + 19) MOD 4096;
    scaled[channel] := DINT_TO_REAL(raw[channel]) * REAL#0.25 - REAL#512.0;
    IF scaled[channel] >= REAL#320.0 THEN
        high[channel] := TRUE;
    ELSIF scaled[channel] < REAL#256.0 THEN
        high[channel] := FALSE;
    END_IF;
    IF high[channel] THEN
        highCount := highCount + 1;
        frameCode := frameCode + channel + 1;
    END_IF;
    total := total + scaled[channel];
    frameCode := (frameCode + raw[channel] * (channel + 1)) MOD 1000003;
END_FOR;

traceCode := (traceCode * 37 + frameCode + highCount) MOD 1000003;
IF scanNo = 1 THEN
    firstCode := traceCode;
END_IF;
IF scanNo = 256 THEN
    markCode := traceCode;
END_IF;
END_PROGRAM

TYPE FilterRow : ARRAY[-35..31] OF DINT; END_TYPE

FUNCTION ShiftByTap : DINT
VAR_IN_OUT row : FilterRow; offset : DINT; END_VAR
VAR j : DINT; END_VAR
(* The source offset can itself be an element being updated. *)
FOR j := -35 TO 31 DO
    row[j] := row[j] + offset + 1;
END_FOR;
ShiftByTap := row[31];
END_FUNCTION

PROGRAM BankFilter
VAR
    readings, taps : FilterRow;
    levels : ARRAY[-35..31] OF REAL;
    flagged : ARRAY[-35..31] OF BOOL;
    cursor, selectedCount, balance, tailValue, tapResult : DINT;
    windowEnd : DINT := -28;
    windowIndex, windowCode : DINT;
    divisor : DINT := 16;
    area : REAL;
END_VAR

FOR cursor := -35 TO 31 DO taps[cursor] := cursor; END_FOR;
tapResult := ShiftByTap(taps, taps[-4]);

(* One full group and three trailing points. The initial values
   make the first signed wrap and the order of REAL additions observable. *)
selectedCount := 0;
balance := -2147483647;
area := REAL#16777216.0;
FOR cursor := -35 TO 31 DO
    readings[cursor] := (cursor * 37 - 117) MOD divisor;
    levels[cursor] := DINT_TO_REAL(readings[cursor]) * REAL#0.25;
    IF levels[cursor] < REAL#-2.0 THEN
        flagged[cursor] := TRUE;
    ELSIF levels[cursor] > REAL#2.0 THEN
        flagged[cursor] := TRUE;
    ELSE
        flagged[cursor] := FALSE;
    END_IF;
    IF flagged[cursor] THEN
        selectedCount := selectedCount + 1;
        balance := balance + cursor - 3;
    END_IF;
    balance := (balance + readings[cursor] * (cursor + 36)) MOD 257;
    area := area + levels[cursor];
END_FOR;
tailValue := readings[31];

(* Integrate only the unflagged channels in the selected window. *)
windowCode := 0;
FOR windowIndex := -35 TO windowEnd DO
    IF flagged[windowIndex] THEN CONTINUE; END_IF;
    windowCode := windowCode + readings[windowIndex] * (windowIndex + 36);
END_FOR;
END_PROGRAM

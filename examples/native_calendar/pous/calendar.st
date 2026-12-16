(* All civil times are timezone-independent. Exercise folding and live
   arithmetic on both sides of the epoch, with no field devices. *)
FUNCTION RecordSelection : DINT
VAR_IN_OUT visits : DINT; END_VAR
visits := visits + 1;
RecordSelection := 99;
END_FUNCTION

PROGRAM Calendar
VAR
    epoch : DT := DT#1970-01-01-00:00:00;
    stamp : DT;
    dayPart : DATE;
    wall : TOD;
    offsetMs : DINT := -1;
    combined : BOOL;
    previous : BOOL;
    midnight : BOOL;
    negative : BOOL;
    elapsedMs : DINT;
    leapDays : DINT;
    folded : BOOL := (D#2024-03-01-D#2024-02-28 = T#2d);
    divisor : DINT;
    quotient : DINT;
    visits : DINT;
    result : DINT;
    caption : WSTRING[20];
    lengthSeen : DINT;
END_VAR

stamp := ADD_DT_TIME(epoch, DINT_TO_TIME(offsetMs));
dayPart := DT_TO_DATE(stamp);
wall := DT_TO_TOD(stamp);
previous := dayPart = D#1969-12-31;
midnight := wall = TOD#00:00:00;
combined := CONCAT_DATE_TOD(dayPart, wall) = stamp;
negative := SUB_TOD_TOD(TOD#00:00:00, TOD#01:30:00) = T#-1h_30m;
elapsedMs := TIME_TO_DINT(stamp - epoch);
leapDays := TIME_TO_DINT(SUB_DATE_DATE(DATE#2024-03-01, D#2024-02-28)) / 86400000;

(* A skipped branch must not trap or mutate the VAR_IN_OUT value. *)
quotient := SEL(divisor = 0, 42 / divisor, 7);
visits := 0;
result := SEL(G := divisor <> 0, IN1 := RecordSelection(visits), IN0 := -1);
caption := SEL(divisor = 0, "运行", CONCAT("等", "待中"));
lengthSeen := LEN(caption);
END_PROGRAM

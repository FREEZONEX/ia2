(* A device-free pair of independently writable PROGRAM instances. *)
PROGRAM Station
VAR CONSTANT
    Fixed : INT := 5;
END_VAR
VAR
    Tick : DINT;
    Enabled : BOOL;
    Narrow : INT;
    Count : UDINT;
    Capped : UDINT;
    Gain : REAL;
    Echo : UDINT;
    Running : BOOL;
    FullWidth : ULINT := 18446744073709551615;
    MaxExact : ULINT := 9007199254740991;
    Outside : ULINT := 9007199254740993;
    Low : LINT := -9007199254740993;
    Flags : DWORD := 16#FE0012AB;
    Sample : LREAL := -0.15625;
    Delay : LTIME := LT#1250us;
    DayMark : DATE := D#2024-02-29;
    Guarded : ULINT;
    WideFlags : LWORD;
    ClockMark : DT;
    DayTime : TOD;
    ExactCeiling, LotId : ULINT;
    SignedPoint : LINT;
    FloatLimit, NoFloat : LREAL;
    RealLimit : REAL;
    LabelText : WSTRING[20] := "加料$T";
END_VAR

Tick := Tick + 1;
Echo := Count;
Running := Enabled AND (Narrow > Fixed);
END_PROGRAM

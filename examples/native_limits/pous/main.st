(* One set of channel limits for both programs, layouts and loops. *)
VAR_GLOBAL CONSTANT
    FirstLane : DINT := -2;
    LaneCount : DINT := 5;
    LastLane : DINT := FirstLane + LaneCount - 1;
    Weights : ARRAY[FirstLane..LastLane] OF DINT := [1, 2, 3, 4, 5];
END_VAR

TYPE
    Readings : ARRAY[FirstLane..LastLane] OF DINT;
    Lane : DINT(FirstLane..LastLane) := FirstLane;
END_TYPE

FUNCTION SumBank : DINT
VAR_IN_OUT CONSTANT data : ARRAY[*] OF DINT; END_VAR
VAR i : DINT; END_VAR
FOR i := LOWER_BOUND(data, 1) TO UPPER_BOUND(data, 1) DO
    SumBank := SumBank + data[i];
END_FOR;
END_FUNCTION

(* The type and its default refer to the global FirstLane. The explicit
   array initializer and the inline record use the local constant. *)
FUNCTION ProbeScope : DINT
VAR CONSTANT FirstLane : DINT := 1; END_VAR
VAR
    buffer : Readings := [FirstLane, 2, 3, 4, 5];
    selected : Lane;
    packet : STRUCT
        marks : ARRAY[FirstLane..LastLane] OF WSTRING[FirstLane + 1];
    END_STRUCT;
END_VAR
packet.marks[FirstLane] := "校准";
ProbeScope := buffer[selected] * 100 + LOWER_BOUND(packet.marks, 1) * 10 + LEN(packet.marks[FirstLane]);
END_FUNCTION

PROGRAM Measure
VAR_EXTERNAL CONSTANT
    FirstLane : DINT;
    Weights : ARRAY[-2..2] OF DINT;
END_VAR
VAR RETAIN bank : Readings; END_VAR
VAR
    gain : DINT := 1;
    total, cursor : DINT;
    lastSample : DINT;
END_VAR
FOR cursor := FirstLane TO LastLane DO
    bank[cursor] := Weights[cursor] * gain;
END_FOR;
total := SumBank(bank);
lastSample := bank[LastLane];
END_PROGRAM

PROGRAM Calibrate
VAR CONSTANT
    RowCount : DINT := Weights[FirstLane + 1];
    StopRow : DINT := RowCount - 1;
END_VAR
VAR
    readingsByRow : ARRAY[0..StopRow, FirstLane..LastLane] OF DINT;
    row, index, checksum, scopeResult : DINT;
    label : WSTRING[LaneCount + 1];
    labelLength : DINT;
END_VAR
checksum := 0;
FOR row := 0 TO StopRow DO
    FOR index := FirstLane TO LastLane DO
        readingsByRow[row, index] := (row + 1) * Weights[index];
        checksum := checksum + readingsByRow[row, index];
    END_FOR;
END_FOR;
scopeResult := ProbeScope();
label := "通道标定完毕";
labelLength := LEN(label);
END_PROGRAM

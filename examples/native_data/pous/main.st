(* Exercise typed bulk copies, indirect field access and by-reference
   arrays of different shapes. The fixture has no project devices. *)
TYPE
    Stamp : STRUCT
        code : INT := 7;
        valid : BOOL := TRUE;
    END_STRUCT;
    Sample : STRUCT
        meta : Stamp;
        taps : ARRAY[-1..1] OF DINT := [10, 20, 30];
    END_STRUCT;
    Samples : ARRAY[-1..0, 3..4] OF Sample;
END_TYPE

FUNCTION TapTotal : DINT
VAR_IN_OUT CONSTANT items : ARRAY[*] OF DINT; END_VAR
VAR cursor : DINT; END_VAR
FOR cursor := LOWER_BOUND(items, 1) TO UPPER_BOUND(items, 1) DO
    TapTotal := TapTotal + items[cursor];
END_FOR;
END_FUNCTION

FUNCTION UpdateTap : DINT
VAR_IN_OUT grid : ARRAY[*, *] OF Sample; END_VAR
VAR_INPUT row, col, pos, reading : DINT; END_VAR
grid[row, col].taps[pos] := reading;
grid[row, col].meta.code := 42;
UpdateTap := grid[row, col].taps[pos];
END_FUNCTION

FUNCTION Score : DINT
VAR_INPUT item : Sample; END_VAR
VAR_OUTPUT saved : Sample; END_VAR
VAR_TEMP work : Sample := (meta := (code := 2)); END_VAR
work.meta.code := work.meta.code + 1;
saved := item;
Score := TapTotal(item.taps) + work.meta.code;
END_FUNCTION

FUNCTION Calibrated : Sample
VAR_INPUT item : Sample; END_VAR
Calibrated := item;
Calibrated.taps[1] := item.taps[1] + 9;
END_FUNCTION

PROGRAM Main
VAR
    row : DINT := -1;
    col : DINT := 3;
    pos : DINT := -1;
    reading : DINT := 11;
    source : Samples := [(meta := (code := 4), taps := [1, 2, 3]),
                         (meta := (code := 5))];
    grid, saved : Samples;
    temp, selected : Sample;
    repeated : ARRAY[1..5] OF DINT := [2(4), 3(-1)];
    calibratedTap, copiedTap, repeatedTotal : DINT;
    fixed : ARRAY[5..6] OF DINT := [40, 60];
    answer, total, alternate, untouched, copied, restored : DINT;
    beforeCode, afterCode, secondCode : INT;
    valid : BOOL;
    edge : ARRAY[LINT#-9223372036854775808..LINT#-9223372036854775807, -1..0] OF DINT;
    firstIndex : LINT := LINT#-9223372036854775808;
    finalColumn : DINT := 0;
    addressesOk : BOOL;
END_VAR
(* The same offsets must work with either or both subscripts computed at runtime. *)
edge[firstIndex,-1] := 41;
edge[LINT#-9223372036854775807,finalColumn] := 43;
addressesOk := edge[LINT#-9223372036854775808,-1] = 41
               AND edge[firstIndex + LINT#1,finalColumn] = 43
               AND edge[firstIndex,finalColumn] = 0;
grid := source;
beforeCode := grid[row,col].meta.code;
answer := UpdateTap(grid, row, col, pos, reading);
total := Score(item := grid[row,col], saved => saved[row,col]);
alternate := TapTotal(fixed);
afterCode := saved[row,col].meta.code;
secondCode := grid[-1,4].meta.code;
valid := saved[row,col].meta.valid;
temp := saved[row,col];
grid[row,col] := grid[0,4];
grid[row,col].taps[pos] := -500;
copied := temp.taps[pos];
restored := saved[row,col].taps[pos];
untouched := source[row,col].taps[pos];
(* The unselected branch must not evaluate an out-of-range subscript. *)
selected := SEL(valid, grid[row, col + 100], Calibrated(temp));
calibratedTap := selected.taps[1];
copiedTap := temp.taps[1];
repeatedTotal := TapTotal(repeated);
END_PROGRAM

(* Source coordinates and field names are the persistent identities.
   The channel's saved samples and the last selection have separate lives. *)
TYPE
    Calibration : STRUCT
        serial : ULINT := 9;
        offset : LREAL := 0.125;
        enabled : BOOL;
    END_STRUCT;
    Recipe : STRUCT
        trim : Calibration;
        points : ARRAY[-2..0] OF INT := [4, 5, 6];
    END_STRUCT;
    RecipeBank : ARRAY[-1..0, 2..4] OF Recipe;
END_TYPE

FUNCTION_BLOCK LastSaved
VAR_INPUT save : BOOL; END_VAR
VAR_IN_OUT CONSTANT current : Recipe; END_VAR
VAR_OUTPUT point : INT; END_VAR
VAR RETAIN previous : Recipe; END_VAR
IF save THEN previous := current; END_IF;
point := previous.points[-1];
END_FUNCTION_BLOCK

PROGRAM Main
VAR RETAIN
    bank : RecipeBank;
END_VAR
VAR
    row : DINT := -1;
    column : DINT := 2;
    reading : INT;
    update, active : BOOL;
    selected, firstPoint, lastPoint, remembered : INT;
    number : ULINT;
    correction : LREAL;
    book : LastSaved;
END_VAR
IF update THEN
    bank[row,column].points[-1] := reading;
    bank[row,column].trim.enabled := TRUE;
    bank[row,column].trim.offset := LREAL#-0.0625;
    bank[row,column].trim.serial := ULINT#18446744073709551614;
END_IF;
book(save := update, current := bank[row,column], point => remembered);
firstPoint := bank[-1,2].points[-1];
lastPoint := bank[0,4].points[-1];
selected := bank[row,column].points[-1];
active := bank[row,column].trim.enabled;
number := bank[row,column].trim.serial;
correction := bank[row,column].trim.offset;
END_PROGRAM

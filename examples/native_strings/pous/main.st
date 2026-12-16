(* This function is only enabled in the budget scenario. *)
FUNCTION StressSearch : DINT
VAR
    text : STRING[65535] := 'a';
    i, count : DINT;
END_VAR
FOR i := 1 TO 16 DO
    text := CONCAT(text, text);
END_FOR;
FOR i := 1 TO 1024 DO
    count := count + FIND(text, 'aaaaab');
END_FOR;
StressSearch := count;
END_FUNCTION

PROGRAM Main
VAR
    codes : ARRAY[1..2] OF STRING[8] := ['ÀE42', 'AZ71'];
    station : DINT := 1;
    prefix : STRING[12] := REPLACE('lb-00', 'AB', 2, 1);
    stopAt : DINT := FIND(CONCAT("升", "降"), "降");
    label : WSTRING[12] := "等待出料";
    output : WSTRING[12];
    packed : STRING[6];
    pos : DINT := 1;
    huge : ULINT := ULINT#18446744073709551615;
    namedOk, wideOk, endsOk, selectedOk : BOOL;
    stress : BOOL;
    total : DINT;
END_VAR
namedOk := prefix = 'AB-00' AND stopAt = 2 AND
           LEN(STR := codes[station]) = 4 AND
           RIGHT(SIZE := huge, STR := codes[station]) = codes[station] AND
           LEFT(STR := codes[station], SIZE := 0) = '' AND
           FIND(STR2 := '', STR1 := codes[station]) = 1;
packed := CONCAT(STR1 := codes[station], STR2 := codes[station]);
selectedOk := (station = 1 AND packed = 'ÀE42ÀE') OR
              (station = 2 AND packed = 'AZ71AZ');
output := INSERT(POS := 2, STR2 := "确认", STR1 := label);
wideOk := FIND(output, "确认") = 3 AND FIND(output, "完成") = 0 AND
          DELETE(STR := output, POS := 3, LEN := 2) = label AND
          REPLACE(STR1 := output, STR2 := "中", L := huge, P := 3) = "等待中";
endsOk := INSERT(label, "！", LEN(label)) = "等待出料！" AND
          MID(STR := label, POS := LEN(label) + 1, LEN := huge) = "" AND
          REPLACE(label, "中", 0, 5) = "等待出料中";
total := LEN(MID(label, 2, pos));
IF stress THEN
    total := StressSearch();
END_IF;
END_PROGRAM

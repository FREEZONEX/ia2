(* A copied label keeps its own text after a later edit or a second call. *)
TYPE
    Label : STRUCT
        batch : DINT := 12;
        caption : WSTRING[10] := "待检";
        code : ARRAY[1..2] OF STRING[4] := [2('AB')];
        count : INT := 1;
    END_STRUCT;
    Rack : ARRAY[-1..1] OF Label;
END_TYPE

FUNCTION Marked : Label
VAR_INPUT source : Label; END_VAR
VAR_TEMP scratch : Label := (caption := "留样"); END_VAR
Marked := source;
Marked.caption := CONCAT(source.caption, scratch.caption);
Marked.code[2] := 'EDIT';
Marked.count := source.count + 1;
scratch.caption := "不应保留";
source.code[1] := 'VOID';
END_FUNCTION

FUNCTION Update : DINT
VAR_IN_OUT labels : ARRAY[*] OF WSTRING[5]; END_VAR
VAR_INPUT index : DINT; END_VAR
labels[index] := CONCAT(labels[index], "已通过");
Update := LEN(labels[LOWER_BOUND(labels, 1)]);
END_FUNCTION

FUNCTION_BLOCK Printer
VAR_INPUT original : Label; END_VAR
VAR_OUTPUT result : Label; END_VAR
result := Marked(original);
END_FUNCTION_BLOCK

FUNCTION_BLOCK Codes
VAR_INPUT leftCode, rightCode : STRING[4]; END_VAR
VAR_OUTPUT joined : STRING[8]; END_VAR
joined := CONCAT(leftCode, rightCode);
END_FUNCTION_BLOCK

PROGRAM Main
VAR
    recipe : Rack := [2((batch := 19, caption := "甲", code := ['R1', 'R2'])),
                      (batch := 38, caption := "乙", count := 5)];
    duplicate, output : Rack;
    names : ARRAY[-1..1] OF WSTRING[5] := [3("号")];
    namesCopy : ARRAY[-1..1] OF WSTRING[5];
    printer : Printer;
    codesByRow : ARRAY[-1..1] OF Codes;
    swapped : BOOL;
    id : DINT := -1;
    next : DINT := 1;
    alt : BOOL;
    firstLength, batch : DINT;
    copiesOk, textOk, callsOk, selectedOk, resetOk : BOOL;
    a, b, selected : Label;
END_VAR
VAR_TEMP
    temp : Rack := [3((caption := "待机"))];
END_VAR
duplicate := recipe;
duplicate[id].code[1] := 'LONGER';
duplicate[id].caption := "测";
duplicate[id].count := 30;
duplicate[next] := duplicate[id];
duplicate[next].caption := "完成";
duplicate[next].code[2] := 'NEXT';
copiesOk := recipe[-1].caption = "甲" AND recipe[0].code[1] = 'R1' AND
            recipe[1].caption = "乙" AND duplicate[id].code[1] = 'LONG' AND
            duplicate[id].caption = "测" AND duplicate[next].caption = "完成" AND
            duplicate[next].count = 30 AND duplicate[id].code[2] <> 'NEXT';

names[id] := "号";
firstLength := Update(names, id);
namesCopy := names;
namesCopy[id] := "改";
textOk := names[id] = "号已通过" AND namesCopy[id] = "改" AND names[next] = "号";
names[id] := "号";

codesByRow[id](leftCode := 'AB', rightCode := 'CD');
codesByRow[id](leftCode := codesByRow[id].rightCode, rightCode := codesByRow[id].leftCode);
swapped := codesByRow[id].joined = 'CDAB';

a := Marked(recipe[id]);
b := Marked(recipe[next]);
printer(original := recipe[id], result => output[next]);
printer(original := recipe[next], result => output[id]);
batch := output[next].batch;
callsOk := output[next].caption = a.caption AND output[id].caption = b.caption AND
           output[next].code[2] = 'EDIT' AND a.code[1] = recipe[id].code[1] AND
           output[next].count = recipe[id].count + 1 AND
           a.caption = CONCAT(recipe[id].caption, "留样") AND
           b.caption = CONCAT(recipe[next].caption, "留样");
selected := SEL(alt, a, b);
a.caption := "旧";
b.caption := "旧";
selectedOk := selected.caption = output[SEL(alt, next, id)].caption AND
              selected.code[2] = 'EDIT';
resetOk := temp[id].caption = "待机" AND temp[id].code[1] = 'AB' AND temp[id].batch = 12;
temp[id].caption := "清空";
temp[id].code[1] := 'VOID';
temp[id].batch := 0;
END_PROGRAM

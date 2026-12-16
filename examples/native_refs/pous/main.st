(* A selected feed keeps its identity while another argument changes
   the selector. Both a mutable pin and a read-only pin can name it. *)
TYPE Feed : STRUCT
    readings : ARRAY[-1..1] OF DINT := [7, 11, 13];
    stamp : WSTRING[12] := "未验";
    cursor : DINT;
END_STRUCT; END_TYPE

FUNCTION NextFeed : DINT
VAR_IN_OUT index : DINT; END_VAR
NextFeed := index;
index := index + 1;
END_FUNCTION

FUNCTION Amend : DINT
VAR_IN_OUT value : DINT; END_VAR
VAR_IN_OUT CONSTANT observed : DINT; END_VAR
VAR_INPUT increment : DINT; END_VAR
value := value + increment;
Amend := observed;
END_FUNCTION

FUNCTION Visit : DINT
VAR_IN_OUT values : ARRAY[*] OF DINT; i : DINT; END_VAR
VAR_IN_OUT CONSTANT observed : DINT; END_VAR
FOR i := LOWER_BOUND(values, 1) TO UPPER_BOUND(values, 1) DO
    Visit := Visit + Amend(values[i], values[i], 1) + observed;
END_FOR;
END_FUNCTION

FUNCTION Sign : BOOL
VAR_IN_OUT mark : WSTRING[12]; END_VAR
VAR_IN_OUT CONSTANT readBack : WSTRING[12]; END_VAR
mark := CONCAT(mark, "验");
Sign := mark = readBack;
END_FUNCTION

FUNCTION_BLOCK Inspector
VAR_IN_OUT line : Feed; END_VAR
VAR_OUTPUT calls, result : DINT; checked : BOOL; END_VAR
calls := calls + 1;
result := Visit(line.readings, line.cursor, line.cursor);
checked := Sign(line.stamp, line.stamp);
END_FUNCTION_BLOCK

PROGRAM Main
VAR
    feeds : ARRAY[2..3] OF Feed;
    station : ARRAY[2..3] OF Inspector;
    channel : DINT := 3;
    baseline, selected, fixed, peek, first, second, cursor, total, calls : DINT;
    signedOk, textOk : BOOL;
    ticket, acknowledged : DINT;
END_VAR
IF ticket <> acknowledged THEN
    selected := channel;
    (* Same template address, different calling conventions. *)
    baseline := Amend(feeds[2].readings[-1], feeds[2].readings[-1], 0);
    fixed := Amend(feeds[2].readings[0], feeds[2].readings[0], 1);
    peek := Amend(feeds[selected].readings[0], feeds[selected].readings[0],
                  NextFeed(selected));
    station[channel](line := feeds[channel], checked => signedOk,
                     result => total, calls => calls);
    textOk := LEN(feeds[channel].stamp) = 2 + calls;
    first := feeds[2].readings[0];
    second := feeds[3].readings[0];
    cursor := feeds[channel].cursor;
    acknowledged := ticket;
END_IF;
END_PROGRAM

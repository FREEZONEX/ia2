(* Device-free acceptance fixture. Each filter owns a timer and an edge.
   The ring uses a negative lower bound. The last step of bounds.toml
   intentionally faults before an invalid sample can be published. *)
TYPE
    Phase : (Idle, Sampling, Ready);
    Stats : STRUCT
        total : DINT;
        count : DINT;
    END_STRUCT;
END_TYPE

FUNCTION Bump : DINT
VAR_INPUT amount : DINT; END_VAR
VAR_IN_OUT target : DINT; END_VAR
VAR local : DINT := 1; END_VAR
local := local + 1;
target := target + amount;
Bump := local;
END_FUNCTION

FUNCTION_BLOCK Debounce
VAR_INPUT active : BOOL; END_VAR
VAR_OUTPUT valid : BOOL; events : DINT; END_VAR
VAR delay : TON; edge : R_TRIG; END_VAR
delay(IN := active, PT := T#120ms, Q => valid);
edge(CLK := valid);
IF edge.Q THEN
    events := events + 1;
END_IF;
END_FUNCTION_BLOCK

PROGRAM Main
VAR
    batchState : Batch;
    classifier : Classifier;
    item, grade, band, route, visits : DINT;
    raw : DINT;
    withDefault, withArgument, initialLevel, finalLevel : INT;
    request : BOOL;
    counters : LotCounters;
    command, applied : INT;
    submitted, remaining, inLot : INT;
    full, empty : BOOL;
    second : BOOL;
    one, two : Debounce;
    filtered, other : BOOL;
    pulses, others : DINT;
    state : Phase := Phase#Idle;
    statusCode : DINT;
    sample : ARRAY[-1..1] OF DINT := [2, 3, 5];
    index : DINT;
    pos : DINT;
    sum : DINT;
    data : Stats;
    result : DINT;
    consecutive : DINT;
    nested : DINT;
    reading : DINT;
    message : WSTRING[20];
    size : DINT;
END_VAR
VAR_TEMP scratch : DINT := 40; END_VAR

classifier(item := item, grade => grade, band => band, route => route, visits => visits);
batchState(raw := raw, fallback => withDefault, measured => withArgument,
           original => initialLevel, adjusted => finalLevel);
counters(advance := command = 1 OR command = 3,
         withdraw := command = 2 OR command = 3,
         clear := command = 5,
         load := command = 4 OR command = 5,
         submitted => submitted, remaining => remaining, inLot => inLot,
         full => full, empty => empty);
applied := command;

one(active := request, valid => filtered, events => pulses);
two(active := second, valid => other, events => others);

IF NOT request THEN
    state := Phase#Idle;
ELSIF filtered THEN
    state := Phase#Ready;
ELSE
    state := Phase#Sampling;
END_IF;
CASE state OF
    Phase#Idle: statusCode := 0;
    Phase#Sampling: statusCode := 1;
    Phase#Ready: statusCode := 2;
END_CASE;

data.total := 0;
FOR pos := -1 TO 1 DO
    result := Bump(amount := sample[pos], target := data.total);
END_FOR;
sum := data.total;
scratch := scratch + result;
consecutive := scratch;
nested := NextValue(sum) + Pipeline(sum);
message := CONCAT("采样", "完成");
size := LEN(message);
reading := sample[index];
END_PROGRAM

TYPE
    Reading : STRUCT
        value : DINT;
        enabled : BOOL;
    END_STRUCT;
    Readings : ARRAY[-3..3] OF Reading;
END_TYPE

FUNCTION Capture : Reading
VAR_IN_OUT samples : ARRAY[*] OF Reading; END_VAR
VAR_INPUT pos, x : DINT; active : BOOL; END_VAR
Capture := samples[pos];
samples[pos].value := x;
samples[pos].enabled := active;
END_FUNCTION

(* Workload for a differential, device-free scan through persistent state. *)
FUNCTION Accumulate : DINT
VAR_INPUT amount : DINT; END_VAR
VAR_IN_OUT total : DINT; END_VAR
VAR bonus : DINT := 1; END_VAR
bonus := bonus + 1;
total := total + amount;
Accumulate := total + bonus;
END_FUNCTION
FUNCTION_BLOCK Channel
VAR_INPUT signal : BOOL; END_VAR
VAR_OUTPUT valid : BOOL; age : TIME; hits : UDINT; END_VAR
VAR onDelay : TON; rising : R_TRIG; END_VAR
onDelay(IN := signal, PT := T#7ms, Q => valid, ET => age);
rising(CLK := valid);
IF rising.Q THEN hits := hits + 1; END_IF;
END_FUNCTION_BLOCK

PROGRAM P
VAR
    x : DINT;
    y : DINT := 1;
    ns : INT;
    bits : DWORD;
    a, b, clear, load : BOOL;
    inc, dec, okA, okB : BOOL;
    updown : CTUD;
    tally : INT;
    upper, lower : BOOL;
    leftChannel, rightChannel : Channel;
    ageA, ageB : TIME;
    countA, countB : UDINT;
    pos : DINT;
    samples : ARRAY[-3..3] OF DINT;
    logbook, saved : Readings;
    previous : Reading;
    previousX, savedX, actualX : DINT;
    previousFlag, savedFlag, actualFlag : BOOL;
    i, idx, sum, nested, branches, seq, r : DINT;
    shifted, rolled : DWORD;
    quotient, residual : DINT;
    txt, fragment : WSTRING[32];
    found, length : DINT;
    f, f2 : REAL;
    uptime : LINT;
END_VAR
VAR_TEMP scratch : DINT := 42; END_VAR
uptime := uptime + 1;
leftChannel(signal := a, valid => okA, age => ageA, hits => countA);
rightChannel(signal := b, valid => okB, age => ageB, hits => countB);
updown(CU := a, CD := b, R := clear, LD := load, PV := 9, QU => upper, QD => lower, CV => tally);
saved := logbook;
previous := Capture(logbook, pos, x, a);
previousX := previous.value;
previousFlag := previous.enabled;
savedX := saved[pos].value;
savedFlag := saved[pos].enabled;
actualX := logbook[pos].value;
actualFlag := logbook[pos].enabled;
samples[pos] := x;
sum := scratch;
FOR i := 3 TO -3 BY -1 DO
    IF i = 2 THEN CONTINUE; END_IF;
    nested := Accumulate(amount := samples[i], total := sum);
END_FOR;
scratch := 0;
idx := 0;
r := 0;
WHILE idx < ns MOD 7 DO
    idx := idx + 1;
    IF idx = 5 THEN EXIT; END_IF;
    r := r + idx;
END_WHILE;
CASE pos OF
    -3..-2: branches := x * y;
    -1, 0: branches := x + y;
    1: branches := x - y;
    ELSE branches := -x;
END_CASE;
seq := SEL(a, x, y);
shifted := SHL(bits, ns) XOR SHR(bits, ns);
rolled := ROL(bits, ns) OR ROR(bits, ns);
quotient := x / y;
residual := x MOD y;
txt := SEL(b, "春夏秋冬", "风雨云山");
fragment := MID(txt, 2, ns MOD 3 + 1);
txt := CONCAT(fragment, txt);
found := FIND(txt, "云");
length := LEN(txt);
f := DINT_TO_REAL(x);
f2 := f * 2.0 + DINT_TO_REAL(y);
END_PROGRAM

(* Each observation samples one independent signal channel. The ten
   standard blocks see the same two inputs, preset and timestamp. *)
FUNCTION_BLOCK Channel
VAR_INPUT
    signal, other, clear, load : BOOL;
    preset : INT;
    delay : TIME;
END_VAR
VAR_OUTPUT
    rising, falling, setWins, resetWins : BOOL;
    delayed, held, pulsing : BOOL;
    ageOn, ageOff, agePulse : TIME;
    taken, leftToGo, total : INT;
    maxTaken, noneLeft, upper, lower : BOOL;
END_VAR
VAR
    leading : R_TRIG;
    trailing : F_TRIG;
    memorySet : SR;
    memoryReset : RS;
    onDelay : TON;
    offDelay : TOF;
    pulse : TP;
    arrived : CTU;
    remaining : CTD;
    balance : CTUD;
END_VAR
leading(CLK := signal, Q => rising);
trailing(CLK := signal, Q => falling);
memorySet(S1 := signal, R := other, Q1 => setWins);
memoryReset(S := signal, R1 := other, Q1 => resetWins);
onDelay(IN := signal, PT := delay, Q => delayed, ET => ageOn);
offDelay(IN := signal, PT := delay, Q => held, ET => ageOff);
pulse(IN := signal, PT := delay, Q => pulsing, ET => agePulse);
arrived(CU := signal, R := clear, PV := preset, CV => taken, Q => maxTaken);
remaining(CD := other, LD := load, PV := preset, CV => leftToGo, Q => noneLeft);
balance(CU := signal, CD := other, R := clear, LD := load, PV := preset,
    CV => total, QU => upper, QD => lower);
END_FUNCTION_BLOCK

PROGRAM Bank
VAR
    channels : ARRAY[-1..1] OF Channel;
    selected, ticket, acknowledged : DINT;
    inputA, inputB, clear, load, twice, nextA, nextB : BOOL;
    duration : TIME := T#50ms;
    preset : INT := 3;
    firstEdge, rising, falling, setWins, resetWins : BOOL;
    delayed, held, pulsing : BOOL;
    ageOn, ageOff, agePulse : TIME;
    taken, leftToGo, total : INT;
    maxTaken, noneLeft, upper, lower : BOOL;
END_VAR

(* The caller may change pins in separate scans. Only a new ticket
   invokes the selected instance. A second call reuses the other pins. *)
IF ticket <> acknowledged THEN
    channels[selected](signal := inputA, other := inputB,
        clear := clear, load := load, preset := preset,
        delay := duration, rising => firstEdge);
    IF twice THEN
        channels[selected](signal := nextA, other := nextB);
    END_IF;
    rising := channels[selected].rising;
    falling := channels[selected].falling;
    setWins := channels[selected].setWins;
    resetWins := channels[selected].resetWins;
    delayed := channels[selected].delayed;
    held := channels[selected].held;
    pulsing := channels[selected].pulsing;
    ageOn := channels[selected].ageOn;
    ageOff := channels[selected].ageOff;
    agePulse := channels[selected].agePulse;
    taken := channels[selected].taken;
    leftToGo := channels[selected].leftToGo;
    total := channels[selected].total;
    maxTaken := channels[selected].maxTaken;
    noneLeft := channels[selected].noneLeft;
    upper := channels[selected].upper;
    lower := channels[selected].lower;
    acknowledged := ticket;
END_IF;
END_PROGRAM

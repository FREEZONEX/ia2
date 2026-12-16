(* The two instance names end in distinct lowercase letters, ς and σ. *)
PROGRAM Feed
VAR RETAIN
    value : DINT;
END_VAR
VAR
    Mirrored : DINT;
END_VAR
Mirrored := value;
END_PROGRAM

PROGRAM Spare
VAR RETAIN
    Value : DINT;
END_VAR
VAR
    idle : BOOL;
END_VAR
idle := Value = 0;
END_PROGRAM

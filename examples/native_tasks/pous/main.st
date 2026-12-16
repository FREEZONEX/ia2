(* The two counters advance together even when the second program takes
   longer and the task has to move its next release after an overrun. *)
PROGRAM Source
VAR RETAIN frames : DINT; END_VAR
frames := frames + 1;
END_PROGRAM

PROGRAM Encoder
VAR RETAIN frames : DINT; END_VAR
VAR i, digest : DINT; END_VAR
frames := frames + 1;
digest := frames MOD 12347;
FOR i := 1 TO 4000 DO
    digest := (digest * 13 + i) MOD 12347;
END_FOR;
END_PROGRAM

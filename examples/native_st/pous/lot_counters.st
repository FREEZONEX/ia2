(* Rising edges on advance and withdraw update the three counters.
   A simultaneous pair contributes no net change to the lot count. *)
FUNCTION_BLOCK LotCounters
VAR_INPUT
    advance, withdraw, clear, load : BOOL;
END_VAR
VAR_OUTPUT
    submitted, remaining, inLot : INT;
    full, empty : BOOL;
END_VAR
VAR
    arrived : CTU;
    toGo : CTD;
    lot : CTUD;
END_VAR

arrived(CU := advance, R := clear, PV := 2, CV => submitted);
toGo(CD := withdraw, LD := load, PV := 2, CV => remaining);
lot(CU := advance, CD := withdraw, R := clear, LD := load, PV := 2,
    CV => inLot, QU => full, QD => empty);
END_FUNCTION_BLOCK

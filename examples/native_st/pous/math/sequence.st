(* The same function is called at two different depths. *)
FUNCTION NextValue : DINT
VAR_INPUT x : DINT; END_VAR
NextValue := x + 1;
END_FUNCTION

FUNCTION Pipeline : DINT
VAR_INPUT x : DINT; END_VAR
Pipeline := NextValue(x);
END_FUNCTION

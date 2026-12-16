TYPE
    Level : INT (0..20);
END_TYPE

FUNCTION Adjust : INT
VAR_INPUT CONSTANT increment : INT := 2; END_VAR
VAR_IN_OUT target : Level; END_VAR
VAR_IN_OUT CONSTANT reference : Level; END_VAR
target := reference + increment;
Adjust := target;
END_FUNCTION

FUNCTION_BLOCK Batch
VAR_INPUT raw : DINT; END_VAR
VAR_OUTPUT measured, adjusted, original, fallback : INT; END_VAR
VAR
    base, next : Level;
    before, after : ARRAY[1..2] OF Level;
END_VAR
base := raw;
fallback := Adjust(target := next, reference := base);
measured := Adjust(increment := 5, target := next, reference := base);
before[1] := base;
before[2] := next;
after := before;
adjusted := after[2];
original := after[1];
END_FUNCTION_BLOCK

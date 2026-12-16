FUNCTION_BLOCK SampleChannel
VAR_INPUT position, width : DINT; END_VAR
VAR_OUTPUT scaled : DINT; END_VAR
VAR samples : ARRAY[1..3] OF DINT := [18, 33, 42]; END_VAR
scaled := 10 + Ratio(samples[position], width);
END_FUNCTION_BLOCK

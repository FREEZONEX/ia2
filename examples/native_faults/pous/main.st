PROGRAM Acquisition
VAR
    channels : ARRAY[1..2] OF SampleChannel;
    active : DINT := 2;
    pick : DINT := 1;
    divisor : DINT := 3;
    reading, completed : DINT;
END_VAR
channels[active](position := pick, width := divisor);
reading := channels[active].scaled;
completed := completed + 1;
END_PROGRAM

(* A channel bank with two different index origins. The last two
   functions exercise intentional aliases into a four-element buffer. *)
TYPE SampleRow : ARRAY[-4..251] OF DINT; END_TYPE
TYPE ScratchRow : ARRAY[0..3] OF DINT; END_TYPE

FUNCTION AccumulateAt : DINT
VAR_IN_OUT buffer : ScratchRow; sum : DINT; END_VAR
VAR j : DINT; END_VAR
FOR j := 0 TO 3 DO
    sum := sum + buffer[j];
END_FOR;
AccumulateAt := sum;
END_FUNCTION

FUNCTION AdvanceAt : DINT
VAR_IN_OUT buffer : ScratchRow; cursor : DINT; END_VAR
FOR cursor := 0 TO 3 DO
    buffer[cursor] := 9;
END_FOR;
AdvanceAt := cursor;
END_FUNCTION

PROGRAM ChannelBank
VAR
    channels : SampleRow;
    target : ARRAY[0..255] OF DINT;
    recorded : ARRAY[0..255] OF DINT;
    beginAt, channel, afterLoop, channelTotal, checksum, probe, inspected : DINT;
    endAt : DINT := 63;
    stride : DINT := 1;
    channelValue : DINT := 77;
    recordNow : BOOL := TRUE;
    aliasSum, aliasCursor, untouched : DINT;
END_VAR
VAR_TEMP
    a, b : ScratchRow := [2,3,4,5];
END_VAR
FOR channel := beginAt TO endAt BY stride DO
    channels[channel] := channelValue;
END_FOR;
FOR channel := beginAt TO endAt BY stride DO
    target[channel] := channels[channel];
END_FOR;
IF recordNow THEN recorded := target; END_IF;
inspected := recorded[probe];
channelTotal := 0;
FOR channel := beginAt TO endAt BY stride DO
    channelTotal := channelTotal + target[channel];
END_FOR;
FOR channel := beginAt TO endAt BY stride DO
    target[channel] := channel;
END_FOR;
checksum := 0;
FOR channel := beginAt TO endAt BY stride DO
    checksum := checksum - target[channel];
END_FOR;
afterLoop := channel;
aliasSum := AccumulateAt(a, a[1]);
aliasCursor := AdvanceAt(b, b[1]);
untouched := b[2];
END_PROGRAM

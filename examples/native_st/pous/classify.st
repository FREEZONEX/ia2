(* Each CASE reads its selector once. A single scan includes dense signed
   labels, a gap, nested sparse labels and the full unsigned range. *)
FUNCTION Pick : DINT
VAR_INPUT item : DINT; END_VAR
VAR_IN_OUT visits : DINT; END_VAR
visits := visits + 1;
Pick := item;
END_FUNCTION

FUNCTION_BLOCK Classifier
VAR_INPUT item : DINT; END_VAR
VAR_OUTPUT grade, band, route, visits : DINT; END_VAR
VAR magnitude : ULINT; END_VAR
visits := 0;
CASE Pick(item, visits) OF
    -3..-2: grade := 1;
    -1, 1: grade := 2;
    2..4: grade := 3;
    ELSE
        CASE item OF
            -2147483648..-1000: grade := 4;
            1000..2147483647: grade := 5;
            ELSE grade := 0;
        END_CASE;
END_CASE;
magnitude := DINT_TO_ULINT(item);
CASE magnitude OF
    0: band := 10;
    18446744073709551614..18446744073709551615: band := 20;
    1..2147483647: band := 30;
    ELSE band := 40;
END_CASE;
(* Route 1000 is unassigned. An intermediate value such as -999 must
   also take the default route. *)
CASE item OF
    -1000: route := 1;
        0: route := 2;
     2000: route := 3;
     4000: route := 4;
    ELSE route := 0;
END_CASE;
END_FUNCTION_BLOCK

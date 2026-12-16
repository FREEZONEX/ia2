(* Zero crossings and an out-of-domain sample in a calibration curve. *)
PROGRAM Calibration
VAR
    squared : LREAL := -1.0;
    phase : LREAL := 4.0;
    negativeZero : LREAL := -0.0;
    root, peak, trough, wave, selected : LREAL;
    invalid : BOOL;
    rawRoot, corrected : REAL;
    fraction : REAL := 0.1201171875;
    folded : REAL := EXPT(REAL#0.1201171875, REAL#1.375);
END_VAR

root := SQRT(squared);
rawRoot := SQRT(LREAL_TO_REAL(squared));
invalid := root <> root;
selected := MAX(root, LREAL#0.0);
trough := MIN(LREAL#0.0, negativeZero);
peak := MAX(negativeZero, LREAL#0.0);
wave := SIN(phase);
corrected := EXPT(fraction, REAL#1.375);
END_PROGRAM

//! Seeded source mutation through the public parse → check → build → scan path.
//! Arguments are the number of trials and an optional nonzero seed. An
//! unexpected panic reports the source and the seed for one-trial replay.
//! This driver does not measure coverage or guarantee distinct inputs.
use ia2_st::{build, check, parse, PouKind, Trap};
use std::{hint::black_box, time::Instant};

const SEEDS: &[&str] = &[
        "PROGRAM P VAR x:INT:=23; y:REAL; m:BOOL; END_VAR m:=x>0; IF m THEN x:=x+1; y:=INT_TO_REAL(x); END_IF; END_PROGRAM",
        "PROGRAM P VAR a:ARRAY[-1..4] OF DINT:=[2,3,4]; i:INT; x:DINT; END_VAR i:=-1; x:=a[i]; a[i+1]:=x; END_PROGRAM",
        "TYPE Ph:(Low,High); S:STRUCT a:INT; b:Ph; END_STRUCT; END_TYPE PROGRAM P VAR y:S:=(a:=2,b:=High); r:INT; END_VAR CASE y.b OF High:r:=y.a; Low:r:=0; END_CASE; END_PROGRAM",
        "PROGRAM P VAR timer:TON; flag:BOOL; st:TIME; END_VAR timer(IN:=TRUE, PT:=T#1m3s, Q=>flag); st:=timer.ET; END_PROGRAM",
        "FUNCTION F:INT VAR_IN_OUT a:INT; END_VAR a:=a+10; F:=a; END_FUNCTION PROGRAM P VAR x,y:INT; END_VAR y:=F(x); END_PROGRAM",
        "PROGRAM P VAR m:WSTRING[20]; n:INT; s:STRING[15]; END_VAR m:=CONCAT(\"你好\",\"OK\"); n:=LEN(m); s:=MID('sample',3,1); END_PROGRAM",
        "PROGRAM P VAR a:DATE; tm:TOD; x:DT; END_VAR a:=D#2024-02-29; tm:=TOD#03:58:00.456; x:=DT#2001-12-31-23:59:59; END_PROGRAM",
        "VAR_GLOBAL m:INT:=8; END_VAR PROGRAM P VAR_EXTERNAL m:INT; END_VAR VAR k:INT; END_VAR k:=m+1; END_PROGRAM",
        "PROGRAM P VAR i:INT; x:LINT; END_VAR FOR i:=1 TO 8 BY 2 DO x:=x+i; END_FOR; END_PROGRAM",
        "FUNCTION_BLOCK Tr VAR_INPUT active:BOOL; END_VAR VAR_OUTPUT q:BOOL; END_VAR VAR edge:R_TRIG; END_VAR edge(CLK:=active); q:=edge.Q; END_FUNCTION_BLOCK PROGRAM P VAR t:Tr; out:BOOL; END_VAR t(active:=TRUE, q=>out); END_PROGRAM",
        "PROGRAM P VAR n:UDINT; x:REAL; END_VAR n:=UDINT#16#FFFFFFFF; x:=3.1416E-10; END_PROGRAM",
        "TYPE Item: STRUCT m:DINT; f:INT; END_STRUCT; END_TYPE PROGRAM P VAR a:ARRAY[1..2] OF Item := [(m:=1),(m:=2)]; b:Item; i:DINT:=1; END_VAR b:=a[i]; a[i+1]:=b; END_PROGRAM",
        "FUNCTION Last:DINT VAR_IN_OUT CONSTANT src:ARRAY[*] OF DINT; END_VAR Last:=src[UPPER_BOUND(src,1)]; END_FUNCTION PROGRAM P VAR a:ARRAY[-3..2] OF DINT:=[6(2)]; v:DINT; END_VAR v:=Last(a); END_PROGRAM",
        include_str!("../../../examples/native_bulk/pous/main.st"),
        include_str!("../../../examples/native_bulk/pous/capture.st"),
        include_str!("../../../examples/native_bulk/pous/sweep.st"),
        include_str!("../../../examples/native_data/pous/main.st"),
        include_str!("../../../examples/native_selection/pous/main.st"),
        "PROGRAM P VAR a:ARRAY[-2..2] OF TON; i:INT; q:BOOL; END_VAR a[i](IN:=TRUE, PT:=T#5ms); q:=a[i].Q; END_PROGRAM",
        "FUNCTION_BLOCK Relay VAR_OUTPUT value:INT; END_VAR VAR RETAIN n:INT; END_VAR n:=n+1; value:=n; END_FUNCTION_BLOCK PROGRAM P VAR a:ARRAY[0..1] OF Relay; i:INT; x:INT; END_VAR a[i](value=>x); END_PROGRAM",
        include_str!("../../../examples/native_channels/pous/main.st"),
        include_str!("../../../examples/native_recipes/pous/main.st"),
        include_str!("../../../examples/native_labels/pous/main.st"),
        include_str!("../../../examples/native_limits/pous/main.st"),
        include_str!("../../../examples/native_refs/pous/main.st"),
        include_str!("../../../examples/native_strings/pous/main.st"),
        include_str!("../../../examples/native_blocks/pous/bank.st"),
        include_str!("workloads/cycle.st"),
        include_str!("../../../examples/native_bulk/pous/calibration.st"),
        "VAR_GLOBAL grid:ARRAY[1..5] OF DINT; END_VAR FUNCTION Width:DINT VAR_EXTERNAL grid:ARRAY[1..5] OF DINT; END_VAR Width:=UPPER_BOUND(grid,1); END_FUNCTION PROGRAM P VAR value:DINT; END_VAR value:=Width(); END_PROGRAM",
    ];
const FRAGMENTS: &[&str] = &[
    ";",
    "(",
    ")",
    "=",
    "=>",
    ":=",
    "#",
    "'",
    "\"",
    "$",
    "(*",
    "*)",
    "VAR",
    "VAR_INPUT",
    "VAR_TEMP",
    "CONSTANT",
    "END_VAR",
    "CASE",
    "TRUE",
    "-",
    "-1",
    "-9223372036854775808",
    "18446744073709551615",
    "65535",
    "65536",
    "32767",
    "-32769",
    "1.0E+999",
    "2#1010",
    "WSTRING",
    "1",
    "0",
    "-0",
    "_",
    "T#5us",
    "3.0",
    "TON",
    "IN",
    "**",
    "SHL",
    "XOR",
    "AND_THEN",
    "OR_ELSE",
    "MUX",
    "SEL",
    "EXPT",
    "a",
    "m",
    "P",
    "dt",
    " ",
    ":",
    "+",
    ",",
    "[]",
    "..",
    "*",
    "/",
    "@",
    "$D800",
    "🙂",
    "中",
    "$$",
    "DT#",
    "UDINT",
    "..",
    "MOD",
    "VAR_EXTERNAL",
    "ARRAY[1..3] OF",
    "NOT",
    "RETURN",
    "'a'",
    "\"a\"",
    "END_PROGRAM",
    "[*]",
    "LOWER_BOUND",
    "[",
    "VAR_IN_OUT",
    "2(1)",
    "[3..4]",
    "65535(0)",
    "]",
];

fn advance(s: &mut u64) -> usize {
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    *s as usize
}

fn mutate(seed: &mut u64) -> String {
    let mut text = SEEDS[advance(seed) % SEEDS.len()].to_owned();
    for _ in 0..(1 + advance(seed) % 3) {
        let i = text.floor_char_boundary(advance(seed) % (text.len() + 1));
        let j = text.ceil_char_boundary((i + advance(seed) % 8).min(text.len()));
        let insert = FRAGMENTS[advance(seed) % FRAGMENTS.len()];
        match advance(seed) % 6 {
            0 => text.replace_range(i..j, ""),
            1 => text.insert_str(i, &insert.repeat(5)),
            2 => text.replace_range(i..j, insert),
            3 => text.insert_str(i, insert),
            4 => {
                let piece = text[i..j].to_owned();
                text.insert_str(i, &piece)
            }
            _ => {
                let start = text[..i]
                    .rfind(|c: char| !c.is_ascii_alphanumeric())
                    .map_or(0, |idx| text.ceil_char_boundary(idx + 1));
                let end = i + text[i..]
                    .find(|c: char| !c.is_ascii_alphanumeric())
                    .unwrap_or(text.len() - i);
                text.replace_range(start..end, insert)
            }
        }
    }

    text
}

#[derive(Debug, Eq, PartialEq)]
enum Outcome {
    Syntax,
    Semantic,
    Completed,
    Trapped,
}

fn exercise(text: &str) -> Outcome {
    let Ok(file) = parse(0, "sample.st", text) else {
        return Outcome::Syntax;
    };
    if !check(std::slice::from_ref(&file), None).is_empty() {
        return Outcome::Semantic;
    }
    let Some(entry) = file
        .pous
        .iter()
        .find(|p| p.kind == PouKind::Program)
        .map(|p| p.name.text)
    else {
        return Outcome::Semantic;
    };
    let Ok(programs) = build(&[file], &[entry]) else {
        return Outcome::Semantic;
    };
    let p = &programs[0];
    let mut vm = p.start().expect("checked program");
    if let Err(error) = vm.run_round(100) {
        assert!(
            !matches!(
                error,
                Trap::InvalidEntry
                    | Trap::InvalidSlot
                    | Trap::ZeroCallDepth
                    | Trap::CallDepth
                    | Trap::Retired
            ),
            "internal error {error:?}"
        );
        assert_eq!(vm.run_round(101), Err(Trap::Retired));
        return Outcome::Trapped;
    }
    for symbol in &p.debug().variables {
        let bits = vm.read_variable_raw(symbol.slot).expect("debug slot");
        black_box(symbol.render(bits, vm.string(symbol.slot)));
    }
    Outcome::Completed
}

fn main() {
    let mut args = std::env::args().skip(1);
    let n: usize = args
        .next()
        .as_deref()
        .unwrap_or("100000")
        .parse()
        .expect("trial count");
    let mut seed: u64 = args
        .next()
        .as_deref()
        .unwrap_or("15384012")
        .parse()
        .expect("seed");
    assert!(
        seed != 0 && n > 0 && args.next().is_none(),
        "usage: mutate [trials>0] [seed>0]"
    );
    for (i, source) in SEEDS.iter().enumerate() {
        assert_eq!(
            exercise(source),
            Outcome::Completed,
            "invalid corpus entry {i}"
        );
    }
    let start = Instant::now();
    let original = seed;
    let mut syntax = 0;
    let mut semantic = 0;
    let mut completed = 0;
    let mut traps = 0;
    for trial in 1..=n {
        let replay = seed;
        let text = mutate(&mut seed);
        match std::panic::catch_unwind(|| exercise(&text)) {
            Ok(Outcome::Syntax) => syntax += 1,
            Ok(Outcome::Semantic) => semantic += 1,
            Ok(Outcome::Completed) => completed += 1,
            Ok(Outcome::Trapped) => traps += 1,
            Err(payload) => {
                eprintln!("trial={trial} replay: mutate 1 {replay}\n{text}");
                std::panic::resume_unwind(payload)
            }
        }
        if trial % 5_000_000 == 0 {
            println!("{trial} elapsed={:?}", start.elapsed());
        }
    }
    println!("trials={n} seed={original} syntax={syntax} semantic={semantic} completed={completed} traps={traps} panics=0 elapsed={:?}",start.elapsed());
}

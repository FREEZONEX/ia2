//! Independent oracle for ST text operations. Exercise real lowering, calls,
//! mutable storage, named arguments and metering with simulated timestamps.
use ia2_st::compile;
use std::time::Instant;

// The high one is a length marker. All pairs of short strings, including
// the empty string, have a unique encoding. The alternating prefix supplies
// enough false candidates to exercise the periodic search fallback.
const SOURCE: &str = r#"
FUNCTION Decode : WSTRING[64]
VAR_INPUT code : ULINT; END_VAR
VAR bits : ULINT; END_VAR
bits := code;
WHILE bits > 1 DO
    Decode := CONCAT(Decode, SEL((bits MOD 2) = 0, "甲", "é"));
    bits := bits / 2;
END_WHILE;
END_FUNCTION

PROGRAM Main
VAR
    x, y, length : ULINT;
    pos : DINT;
    a, b, first, last, middle : WSTRING[64];
    joined, removed, inserted, replaced : WSTRING[128];
    decoy : WSTRING[96] := "甲é甲é甲é甲é甲é甲é甲é甲é甲é甲é甲é甲é甲é甲é甲é甲é甲é甲é甲é甲é甲é甲é甲é甲é甲é甲é甲é甲é甲é甲é甲é甲é";
    found, shifted, appended : DINT;
END_VAR
a := Decode(x);
b := Decode(y);
found := FIND(STR2 := b, STR1 := a);
shifted := FIND(CONCAT(decoy, a), b);
appended := FIND(CONCAT(CONCAT(decoy, a), b), b);
first := LEFT(a, length);
last := RIGHT(a, length);
middle := MID(a, length, pos + 1);
joined := CONCAT(a, b);
removed := DELETE(a, length, pos + 1);
inserted := INSERT(a, b, pos);
replaced := REPLACE(a, b, length, pos + 1);
END_PROGRAM
"#;

fn decode(mut code: u64) -> Vec<u16> {
    let mut out = Vec::new();
    while code > 1 {
        out.push(if code & 1 == 1 { '甲' } else { 'é' } as u16);
        code >>= 1;
    }
    out
}

fn find(a: &[u16], b: &[u16]) -> u64 {
    if b.is_empty() {
        return 1;
    }
    a.windows(b.len())
        .position(|w| w == b)
        .map_or(0, |i| i as u64 + 1)
}

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let random = args
        .first()
        .map_or(100_000, |s| s.parse::<u64>().expect("scans"));
    let mut seed = args
        .get(1)
        .map_or(20261213, |s| s.parse::<u64>().expect("seed"));
    assert!(args.len() <= 2, "usage: verify_text [random_scans] [seed]");
    let initial = seed;
    let mut next = || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        seed ^ (seed >> 33)
    };
    let p = compile(SOURCE).unwrap();
    let mut vm = p.start().unwrap();
    let slot = |name: &str| {
        p.debug()
            .variables
            .iter()
            .find(|v| v.name == name)
            .unwrap()
            .slot
    };
    let [x, y, n, i] = ["x", "y", "length", "pos"].map(slot);
    let [found, shifted, appended] = ["found", "shifted", "appended"].map(slot);
    let names = [
        "a", "b", "first", "last", "middle", "joined", "removed", "inserted", "replaced",
    ];
    let outputs = names.map(slot);
    let prefix = "甲é".repeat(32).encode_utf16().collect::<Vec<_>>();
    let exhaustive = (1 << 13) - 1;
    let patterns = (1 << 8) - 1;
    let total = exhaustive * patterns + random;
    let start = Instant::now();
    for scan in 0..total {
        let (data, pat) = if scan < exhaustive * patterns {
            (scan / patterns + 1, scan % patterns + 1)
        } else {
            (next() >> (next() % 64), next() >> (next() % 64))
        };
        let a = decode(data);
        let b = decode(pat);
        let pos = next() as usize % (a.len() + 1);
        let length = if scan % 8 == 0 {
            u64::MAX
        } else {
            next() % (a.len() as u64 + 2)
        };
        let count = length.min(a.len() as u64) as usize;
        let end = a.len().min(pos + count);
        for (slot, value) in [(x, data), (y, pat), (i, pos as u64), (n, length)] {
            vm.write_variable_raw(slot, value).unwrap();
        }
        vm.run_round(scan * 1000).unwrap();
        let mut text = prefix.clone();
        text.extend_from_slice(&a);
        for (slot, expected) in [(found, find(&a, &b)), (shifted, find(&text, &b))] {
            assert_eq!(
                vm.read_variable_raw(slot).unwrap(),
                expected,
                "scan {scan}, x={data}, y={pat}"
            );
        }
        text.extend_from_slice(&b);
        assert_eq!(
            vm.read_variable_raw(appended).unwrap(),
            find(&text, &b),
            "scan {scan}, x={data}, y={pat}"
        );
        let edit = |stop, replacement: &[u16]| {
            let mut result = a.clone();
            result.splice(pos..stop, replacement.iter().copied());
            result
        };
        let expected: [&[u16]; 9] = [
            &a,
            &b,
            &a[..count],
            &a[a.len() - count..],
            &a[pos..end],
            &[a.as_slice(), b.as_slice()].concat(),
            &edit(end, &[]),
            &edit(pos, &b),
            &edit(end, &b),
        ];
        for ((name, slot), value) in names.into_iter().zip(outputs).zip(expected) {
            assert_eq!(
                vm.string(slot).unwrap(),
                value,
                "{name} scan {scan}, x={data}, y={pat}"
            );
        }
    }
    println!(
        "scans={total} exhaustive={} random={random} seed={initial} outputs=12 elapsed={:?}",
        exhaustive * patterns,
        start.elapsed()
    );
}

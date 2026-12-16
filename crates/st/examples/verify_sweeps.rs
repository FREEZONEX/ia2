//! Run a bank of full and partial array loops through the public ST API.
//! A scalar model visits each selected index, including on backward scans.
use ia2_st::compile;
use std::time::Instant;

const N: usize = 367;
const LOW: i32 = -141;

struct Random(u64);
impl Random {
    fn word(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0
    }
    fn index(&mut self, n: usize) -> usize {
        (self.word() >> 32) as usize % n
    }

    fn interval(&mut self, scan: u64) -> (i32, i32, i32) {
        let high = LOW + N as i32 - 1;
        if scan.is_multiple_of(67) {
            return (LOW, high, 1);
        }
        if scan.is_multiple_of(73) {
            return (high, LOW, -1);
        }
        let mut first = self.index(N) as i32 + LOW;
        let mut last = self.index(N) as i32 + LOW;
        let stride = match self.index(16) {
            0 => 3,
            1 => -5,
            2..=7 => -1,
            _ => 1,
        };
        if self.index(16) > 0 && (first > last) == (stride > 0) {
            std::mem::swap(&mut first, &mut last);
        }
        (first, last, stride)
    }
}

fn source(ty: &str) -> String {
    let totals = if ty.contains("INT") {
        "FOR i := first TO last BY stride DO acc := acc + capture[i]; END_FOR;
         FOR i := first TO last BY stride DO leftSum := work[i] + leftSum; END_FOR;
         FOR i := first TO last BY stride DO less := less - source[i]; END_FOR;"
    } else {
        ""
    };
    let scale = if matches!(ty, "BOOL" | "DWORD") {
        ""
    } else {
        "FOR i := first TO last BY stride DO mapped[i] := capture[i] * gain + bias; END_FOR;
         scaled := mapped;
         FOR i := first TO last BY stride DO scaled[i] := scaled[i] * bias + gain; END_FOR;"
    };
    format!(
        "TYPE Row: ARRAY[-141..225] OF {ty}; END_TYPE
        PROGRAM Main
        VAR source, work, capture, touched, mapped, scaled: Row;
            first, last, stride, i, position : DINT;
            input, acc, leftSum, less, gain, bias: {ty};
            sync, edit : BOOL;
            points : ARRAY[-141..225] OF DINT;
        END_VAR
        FOR i := first TO last BY stride DO source[i] := input; END_FOR;
        FOR i := first TO last BY stride DO work[i] := source[i]; END_FOR;
        FOR i := first TO last BY stride DO points[i] := i; END_FOR;
        IF edit THEN
            capture[position] := input;
            FOR i := first TO last BY stride DO touched[i] := work[10]; END_FOR;
        END_IF;
        IF sync THEN capture := work; END_IF;
        {totals}
        {scale}
        END_PROGRAM"
    )
}

fn main() {
    let mut args = std::env::args().skip(1);
    let scans: u64 = args
        .next()
        .map_or(10000, |v| v.parse().expect("scans per type"));
    let seed = args.next().map_or(2026121304, |v| v.parse().expect("seed"));
    assert!(
        args.next().is_none() && scans > 0,
        "usage: verify_sweeps [scans_per_type] [seed]"
    );
    let mut rng = Random(seed);
    let start = Instant::now();
    let types = [
        ("SINT", 8, true),
        ("USINT", 8, false),
        ("INT", 16, true),
        ("UINT", 16, false),
        ("DINT", 32, true),
        ("UDINT", 32, false),
        ("LINT", 64, true),
        ("ULINT", 64, false),
        ("DWORD", 32, false),
        ("REAL", 32, false),
        ("LREAL", 64, false),
        ("BOOL", 1, false),
    ];
    for (ty, bits, signed) in types {
        let normalize = |v: u64| {
            if signed {
                (((v << (64 - bits)) as i64) >> (64 - bits)) as u64
            } else {
                v & (u64::MAX >> (64 - bits))
            }
        };
        let program = compile(&source(ty)).unwrap();
        let slot = |name: &str| {
            program
                .debug()
                .variables
                .iter()
                .find(|s| s.name == name)
                .unwrap()
                .slot
        };
        let vars = [
            "first", "last", "stride", "input", "sync", "position", "edit", "gain", "bias",
        ]
        .map(slot);
        let outs = ["i", "acc", "leftSum", "less"].map(slot);
        let rows = [
            "source", "work", "capture", "touched", "points", "mapped", "scaled",
        ]
        .map(slot);
        let scale = |x: u64, gain: u64, bias: u64| match ty {
            "REAL" => {
                let [v, g, b] = [x, gain, bias].map(|n| f32::from_bits(n as u32));
                let result = v * g + b;
                if result.is_nan() {
                    0x7fc0_0000
                } else {
                    u64::from(result.to_bits())
                }
            }
            "LREAL" => {
                let [v, g, b] = [x, gain, bias].map(f64::from_bits);
                let result = v * g + b;
                if result.is_nan() {
                    0x7ff8_0000_0000_0000
                } else {
                    result.to_bits()
                }
            }
            _ => normalize(x.wrapping_mul(gain).wrapping_add(bias)),
        };
        let mut vm = program.start().unwrap();
        let mut values = [[0u64; N]; 7];
        let mut actual = [0u64; N];
        let mut sums = [0u64; 3];
        let mut indices = Vec::with_capacity(N);
        for scan in 1..=scans {
            let (first, last, stride) = rng.interval(scan);
            let input = normalize(rng.word());
            let sync = rng.index(4) != 0;
            let position = rng.index(N);
            let edit = rng.index(3) == 0;
            let gain = normalize(rng.word());
            let bias = normalize(rng.word());
            let inputs = [
                first as u64,
                last as u64,
                stride as u64,
                input,
                sync as u64,
                (position as i32 + LOW) as u64,
                edit as u64,
                gain,
                bias,
            ];
            for (reg, value) in vars.into_iter().zip(inputs) {
                vm.write_variable_raw(reg, value).unwrap();
            }
            vm.run_round(scan * 1000).unwrap();

            let [source, work, capture, touched, points, mapped, scaled] = &mut values;
            indices.clear();
            let mut i = first;
            while if stride > 0 { i <= last } else { i >= last } {
                let k = (i - LOW) as usize;
                source[k] = input;
                work[k] = source[k];
                points[k] = i as u64;
                indices.push(k);
                i += stride;
            }
            if edit {
                capture[position] = input;
                for &k in &indices {
                    touched[k] = work[(10 - LOW) as usize];
                }
            }
            if sync {
                *capture = *work;
            }
            if ty.contains("INT") {
                for &k in &indices {
                    sums[0] = normalize(sums[0].wrapping_add(capture[k]));
                    sums[1] = normalize(sums[1].wrapping_add(work[k]));
                    sums[2] = normalize(sums[2].wrapping_sub(source[k]));
                }
            }
            if !matches!(ty, "BOOL" | "DWORD") {
                for &k in &indices {
                    mapped[k] = scale(capture[k], gain, bias);
                }
                *scaled = *mapped;
                for &k in &indices {
                    scaled[k] = scale(scaled[k], bias, gain);
                }
            }
            for (reg, expected) in outs.into_iter().zip([i as u64, sums[0], sums[1], sums[2]]) {
                assert_eq!(
                    vm.read_variable_raw(reg).unwrap(),
                    expected,
                    "{ty} scan={scan} slot={reg}"
                );
            }
            for (reg, model) in rows.into_iter().zip(&values) {
                vm.read_cells(reg + 1, &mut actual).unwrap();
                assert_eq!(&actual, model, "{ty} scan={scan} array={reg}");
            }
        }
    }
    let count = scans * types.len() as u64;
    println!(
        "ok seed={seed} scans={count} compared={} elapsed={:?}",
        count * (7 * N + 4) as u64,
        start.elapsed()
    );
}

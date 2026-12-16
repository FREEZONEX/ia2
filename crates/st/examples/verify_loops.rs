//! Compile and execute all signed and unsigned FOR widths. A scalar model
//! steps one term at a time and compares both exit cells or the first trap.
use ia2_st::{compile, Trap};
use std::time::Instant;

struct Domain {
    lo: i128,
    hi: i128,
}

impl Domain {
    fn wrap(&self, n: i128) -> i128 {
        (n - self.lo).rem_euclid(self.hi + 1 - self.lo) + self.lo
    }

    fn evaluate(
        &self,
        [mut i, end, stride, mut acc, term, divisor]: [i128; 6],
        form: usize,
    ) -> Result<[u64; 2], Trap> {
        if stride == 0 {
            return Err(Trap::ZeroStep);
        }
        while if stride > 0 { i <= end } else { i >= end } {
            acc = self.wrap(match form {
                0 | 1 => acc + i,
                2 | 3 => acc - i,
                4 | 5 => acc + term,
                6 | 7 => acc - term,
                8 => acc + acc,
                _ => unreachable!(),
            });
            if !form.is_multiple_of(2) {
                if divisor == 0 {
                    return Err(Trap::DivideByZero);
                }
                acc %= divisor;
            }
            i += stride;
            if !(self.lo..=self.hi).contains(&i) {
                return Err(Trap::OutOfRange);
            }
        }
        Ok([i as u64, acc as u64])
    }
}

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let repetitions = args
        .first()
        .map_or(10000, |s| s.parse::<u64>().expect("repetitions"));
    let mut seed = args
        .get(1)
        .map_or(20261213, |s| s.parse::<u64>().expect("seed"));
    assert!(
        args.len() <= 2 && repetitions > 0,
        "usage: verify_loops [scans_per_form] [seed]"
    );
    let original = seed;
    let mut next = || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        i128::from(seed ^ (seed >> 29))
    };
    let start = Instant::now();
    let mut scans = 0u64;
    let mut traps = 0u64;
    for (ty, width) in [
        ("SINT", 8),
        ("INT", 16),
        ("DINT", 32),
        ("LINT", 64),
        ("USINT", 8),
        ("UINT", 16),
        ("UDINT", 32),
        ("ULINT", 64),
    ] {
        let signed = !ty.starts_with('U');
        let size = 1i128 << width;
        let lo = if signed { -size / 2 } else { 0 };
        let d = Domain {
            lo,
            hi: lo + size - 1,
        };
        let expressions = [
            "acc+i",
            "(i+acc) MOD divisor",
            "acc-i",
            "(acc-i) MOD divisor",
            "term+acc",
            "(acc+term) MOD divisor",
            "acc-term",
            "(acc-term) MOD divisor",
            // Nonlinear. Never replace this with an invariant addend.
            "acc+acc",
        ];
        for (form, expr) in expressions.into_iter().enumerate() {
            let source = format!(
                "PROGRAM P VAR i, first, last, stride, acc, term, divisor: {ty}; END_VAR
                FOR i:=first TO last BY stride DO acc:={expr}; END_FOR; END_PROGRAM"
            );
            let p = compile(&source).unwrap();
            let slot = |name: &str| {
                p.debug()
                    .variables
                    .iter()
                    .find(|v| v.name == name)
                    .unwrap()
                    .slot
            };
            let inputs = ["first", "last", "stride", "acc", "term", "divisor"].map(slot);
            let outputs = ["i", "acc"].map(slot);
            let mut vm = p.start().unwrap();
            for trial in 0..repetitions {
                // Bound the counter span even when it straddles zero.
                let delta = next() % 97;
                let first = match trial % 6 {
                    0 => d.lo,
                    1 => d.hi - delta,
                    2 if signed => -delta / 2,
                    3 => 0,
                    _ => d.wrap(next()).min(d.hi - delta),
                };
                let mut values = [
                    first,
                    first + delta,
                    1 + next() % 7,
                    d.wrap(next()),
                    d.wrap(next()),
                    d.wrap(next()),
                ];
                if signed && next() & 1 != 0 {
                    values.swap(0, 1);
                    values[2] = -values[2];
                }
                if next() % 11 == 0 {
                    values.swap(0, 1)
                }
                if trial % 3 == 0 {
                    values[3] = next() % 11;
                    values[4] = next() % 7;
                    values[5] = 1 + next() % 43;
                }
                match trial % 101 {
                    10 => values[2] = 0,
                    11 => values[5] = 0,
                    12 => values[2] = d.hi,
                    13 if signed => values[2] = d.lo,
                    14 if signed => values[5] = -1,
                    _ => {}
                }
                for (slot, v) in inputs.into_iter().zip(values) {
                    vm.write_variable_raw(slot, v as u64).unwrap();
                }
                let expected = d.evaluate(values, form);
                let actual = vm
                    .run_round(scans * 1000)
                    .map(|()| outputs.map(|slot| vm.read_variable_raw(slot).unwrap()));
                assert_eq!(actual, expected, "trial={trial} {ty} {expr} {values:?}");
                scans += 1;
                if actual.is_err() {
                    traps += 1;
                    vm = p.start().unwrap();
                }
            }
        }
    }
    println!(
        "scans={scans} traps={traps} programs=72 seed={original} elapsed={:?}",
        start.elapsed()
    );
}

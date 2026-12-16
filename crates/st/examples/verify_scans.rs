//! Drive a real compiled program and an independent Rust model with the same
//! input stream and simulated clock. Each scan compares raw typed values,
//! including the contents of the UTF-16 buffer. No wall-time scheduler or I/O.
use ia2_st::{build, check, parse};
use std::time::Instant;
fn roll(seed: &mut u64) -> u64 {
    *seed = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    *seed ^ (*seed >> 23)
}
fn main() {
    let t = Instant::now();
    let count: u64 = std::env::args()
        .nth(1)
        .as_deref()
        .unwrap_or("1000000")
        .parse()
        .expect("number of scans");
    let mut seed: u64 = std::env::args()
        .nth(2)
        .as_deref()
        .unwrap_or("63864927")
        .parse()
        .expect("seed");
    let original = seed;
    assert!(
        count > 0 && std::env::args().len() <= 3,
        "usage: verify_scans [scans>0] [seed]"
    );
    let text = include_str!("workloads/cycle.st");
    let file = parse(0, "p", text).unwrap();
    let errors = check(std::slice::from_ref(&file), None);
    if !errors.is_empty() {
        panic!("check: {errors:?}")
    }
    let p = build(&[file], &["P"]).unwrap().remove(0);
    let mut vm = p.start().unwrap();
    let resolve = |name: &str| {
        p.debug()
            .variables
            .iter()
            .find(|s| s.name == name)
            .unwrap()
            .slot
    };
    let inputs = ["x", "y", "ns", "bits", "a", "b", "clear", "load", "pos"].map(resolve);
    let expected = [
        "uptime",
        "okA",
        "okB",
        "ageA",
        "ageB",
        "countA",
        "countB",
        "tally",
        "upper",
        "lower",
        "sum",
        "nested",
        "r",
        "branches",
        "seq",
        "shifted",
        "rolled",
        "quotient",
        "residual",
        "found",
        "length",
        "f",
        "f2",
        "previousX",
        "previousFlag",
        "savedX",
        "savedFlag",
        "actualX",
        "actualFlag",
    ];
    let outputs = expected.map(resolve);
    let string_slot = resolve("txt");
    let a_str = [0x6625, 0x590f, 0x79cb, 0x51ac];
    let b_str = [0x98ce, 0x96e8, 0x4e91, 0x5c71];
    let mut ring = [0i32; 7];
    let mut flags_by_pos = [false; 7];
    let mut prev = [false; 2];
    let mut prev_valid = [false; 2];
    let mut start = [None; 2];
    let mut hits = [0u32; 2];
    let mut tally = 0i16;
    let mut now = 0u64;
    for scan in 1..=count {
        let next = roll(&mut seed);
        let x = next as i32;
        let y = match (next >> 32) as i32 {
            0 => 1,
            v => v,
        };
        let bits = roll(&mut seed) as u32;
        let flags = roll(&mut seed);
        let ns = (flags % 64) as u32;
        let a = (flags >> 11) & 1 == 1;
        let b = (flags >> 13) & 1 == 1;
        let clear = (flags >> 23) & 31 == 0;
        let load = (flags >> 40) & 31 == 0;
        let pos = (bits % 7) as i32 - 3;
        now += (flags >> 31) % 5317;
        let values = [
            x as u64,
            y as u64,
            ns as u64,
            bits as u64,
            a as u64,
            b as u64,
            clear as u64,
            load as u64,
            pos as u64,
        ];
        for (&slot, value) in inputs.iter().zip(values) {
            vm.write_variable_raw(slot, value).unwrap();
        }
        if let Err(e) = vm.run_round(now) {
            panic!("scan {scan} failed {e:?} at {:?}", vm.location())
        }
        let inc = a && !prev[0];
        let dec = b && !prev[1];
        tally = if clear {
            0
        } else if load {
            9
        } else {
            (tally + (inc as i16) - (dec as i16)).clamp(0, 9)
        };
        let active = [a, b];
        let mut age = [0u64; 2];
        for channel in 0..2 {
            if active[channel] {
                let begin = *start[channel].get_or_insert(now);
                age[channel] = ((now - begin) / 1000).min(7);
            } else {
                start[channel] = None;
            }
            let valid = age[channel] == 7;
            if valid && !prev_valid[channel] {
                hits[channel] += 1
            }
            prev_valid[channel] = valid;
        }
        prev = active;
        let offset = (pos + 3) as usize;
        let previous = std::mem::replace(&mut ring[offset], x);
        let previous_flag = std::mem::replace(&mut flags_by_pos[offset], a);
        let sum = ring
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != 5)
            .fold(42i32, |acc, (_, v)| acc.wrapping_add(*v));
        let nested = sum.wrapping_add(2);
        let r = [0, 1, 3, 6, 10, 10, 10][(ns % 7) as usize];
        let branches = match pos {
            -3 | -2 => x.wrapping_mul(y),
            -1 | 0 => x.wrapping_add(y),
            1 => x.wrapping_sub(y),
            _ => x.wrapping_neg(),
        };
        let seq = if a { y } else { x };
        let shifted = bits.checked_shl(ns).unwrap_or(0) ^ bits.checked_shr(ns).unwrap_or(0);
        let rolled = bits.rotate_left(ns) | bits.rotate_right(ns);
        let f = x as f32;
        let f2 = f * 2.0 + y as f32;
        let txt = if b { b_str } else { a_str };
        let k = (ns % 3) as usize;
        let target = [txt[k], txt[k + 1], txt[0], txt[1], txt[2], txt[3]];
        let found = target
            .iter()
            .position(|&c| c == 0x4e91)
            .map_or(0, |i| i + 1);
        let oracle = [
            scan,
            prev_valid[0] as u64,
            prev_valid[1] as u64,
            age[0],
            age[1],
            hits[0] as u64,
            hits[1] as u64,
            tally as u64,
            (tally >= 9) as u64,
            (tally <= 0) as u64,
            sum as u64,
            nested as u64,
            r as u64,
            branches as u64,
            seq as u64,
            shifted as u64,
            rolled as u64,
            x.wrapping_div(y) as u64,
            x.wrapping_rem(y) as u64,
            found as u64,
            6,
            f.to_bits() as u64,
            f2.to_bits() as u64,
            previous as u64,
            previous_flag as u64,
            previous as u64,
            previous_flag as u64,
            x as u64,
            a as u64,
        ];
        for (j, &slot) in outputs.iter().enumerate() {
            let value = vm.read_variable_raw(slot).unwrap();
            if value != oracle[j] {
                panic!(
                    "mismatch scan={scan} name={} actual={value} expected={} inputs={values:?}",
                    expected[j], oracle[j]
                );
            }
        }
        assert_eq!(vm.string(string_slot).unwrap(), &target, "scan={scan}");
        if scan % 5000000 == 0 {
            println!("scan={scan} elapsed={:?}", t.elapsed())
        }
    }
    println!("ok scans={count} signals={} seed={original} last_seed={seed} simulated_us={now} elapsed={:?}",outputs.len()+1,t.elapsed());
}

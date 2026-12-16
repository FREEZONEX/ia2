//! Compare the whole native_blocks program with an independent, event-based
//! model. Drive actual raw VM slots, including two calls at a single instant.
//! Timers here accumulate deltas, unlike the VM's absolute start times.
use std::time::Instant;

const OUT: [&str; 19] = [
    "acknowledged",
    "firstEdge",
    "rising",
    "falling",
    "setWins",
    "resetWins",
    "delayed",
    "held",
    "pulsing",
    "ageOn",
    "ageOff",
    "agePulse",
    "taken",
    "leftToGo",
    "total",
    "maxTaken",
    "noneLeft",
    "upper",
    "lower",
];

#[derive(Default)]
struct Channel {
    last: u64,
    a: bool,
    b: bool,
    sr: bool,
    rs: bool,
    high: u64,
    hold: Option<u64>,
    pulse: Option<u64>,
    off_ms: u64,
    pulse_ms: u64,
    up: i32,
    down: i32,
    balance: i32,
}

struct Pins {
    clear: bool,
    load: bool,
    preset: i32,
    duration: u64,
}

fn advance(clock: &mut Option<u64>, display: &mut u64, elapsed: u64, limit: u64) {
    if let Some(age) = clock {
        *age += elapsed;
        *display = (*age / 1000).min(limit);
        if *display == limit {
            *clock = None;
        }
    }
}

impl Channel {
    fn call(&mut self, now: u64, a: bool, b: bool, p: &Pins, out: &mut [u64; OUT.len()]) {
        let elapsed = now - self.last;
        self.last = now;
        let rise = a && !self.a;
        let fall = !a && self.a;
        let withdraw = b && !self.b;
        if a || b {
            self.sr = a;
            self.rs = !b;
        }
        if p.clear {
            self.up = 0;
        } else if rise && self.up < p.preset {
            self.up += 1;
        }
        if p.load {
            self.down = p.preset;
        } else if withdraw && self.down > 0 {
            self.down -= 1;
        }
        self.balance = match (p.clear, p.load, rise as i32 - withdraw as i32) {
            (true, _, _) => 0,
            (_, true, _) => p.preset,
            (_, _, 1) if self.balance < p.preset => self.balance + 1,
            (_, _, -1) if self.balance > 0 => self.balance - 1,
            _ => self.balance,
        };
        if a {
            self.high = if rise { 0 } else { self.high + elapsed };
            self.hold = None;
            self.off_ms = 0;
        } else {
            self.high = 0;
            if fall {
                self.hold = Some(0);
            }
            advance(
                &mut self.hold,
                &mut self.off_ms,
                if fall { 0 } else { elapsed },
                p.duration,
            );
        }
        // TP ignores edges while its previous pulse is high. Count from
        // the occurrence of a new edge, including a zero-duration pulse.
        let armed = rise && self.pulse.is_none();
        if armed {
            self.pulse = Some(0);
        }
        advance(
            &mut self.pulse,
            &mut self.pulse_ms,
            if armed { 0 } else { elapsed },
            p.duration,
        );
        if !a && self.pulse.is_none() {
            self.pulse_ms = 0;
        }
        self.a = a;
        self.b = b;
        let on_ms = (self.high / 1000).min(p.duration);
        *out = [
            out[0],
            out[1],
            rise as u64,
            fall as u64,
            self.sr as u64,
            self.rs as u64,
            (a && on_ms == p.duration) as u64,
            (a || self.hold.is_some()) as u64,
            self.pulse.is_some() as u64,
            on_ms,
            self.off_ms,
            self.pulse_ms,
            self.up as u64,
            self.down as u64,
            self.balance as u64,
            (self.up >= p.preset) as u64,
            (self.down <= 0) as u64,
            (self.balance >= p.preset) as u64,
            (self.balance <= 0) as u64,
        ];
    }
}

fn main() {
    let start = Instant::now();
    let scans: u64 = std::env::args()
        .nth(1)
        .as_deref()
        .unwrap_or("1000000")
        .parse()
        .unwrap();
    let seed: u64 = std::env::args()
        .nth(2)
        .as_deref()
        .unwrap_or("928447")
        .parse()
        .unwrap();
    assert!(
        (1..=u32::MAX as u64).contains(&scans) && seed != 0 && std::env::args().len() <= 3,
        "usage: verify_blocks [scans] [nonzero seed]"
    );
    let program =
        ia2_st::compile(include_str!("../../../examples/native_blocks/pous/bank.st")).unwrap();
    let mut vm = program.start().unwrap();
    let slot = |name: &str| {
        program
            .debug()
            .variables
            .iter()
            .find(|s| s.name == name)
            .unwrap()
            .slot
    };
    let inputs = [
        "selected", "ticket", "inputA", "inputB", "clear", "load", "twice", "nextA", "nextB",
        "duration", "preset",
    ]
    .map(slot);
    let outputs = OUT.map(slot);
    let mut channels: [Channel; 3] = Default::default();
    let mut expected = [0; OUT.len()];
    // Cross the u32 millisecond and microsecond boundaries often in long runs.
    let mut now = (u32::MAX as u64) * 1000 - 20_000;
    let mut x = seed;
    let mut calls = 0u64;
    for step in 1..=scans {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let bit = |n: u32| (x >> n) & 1 == 1;
        let index = (x % 3) as usize;
        let delta = [
            0,
            1,
            999,
            1000,
            1001,
            1999,
            2000,
            2001,
            8000,
            8100,
            16000,
            50000,
            50001,
            150000,
            5000000,
            x >> 48,
        ][(x >> 4 & 15) as usize];
        now += delta;
        let delay: i64 = [
            -1,
            0,
            1,
            2,
            3,
            5,
            8,
            50,
            120,
            500,
            5000,
            10000,
            i32::MAX as i64,
            (x >> 48) as i64,
            (x >> 54) as i64,
            (x >> 60) as i64,
        ][(x >> 8 & 15) as usize];
        let p = Pins {
            clear: x >> 15 & 7 == 0,
            load: x >> 18 & 7 == 0,
            preset: [-32768, -1, 0, 1, 2, 8, 32767, (x >> 32) as i16 as i32]
                [(x >> 22 & 7) as usize],
            duration: delay.max(0) as u64,
        };
        let invoke = x >> 25 & 7 != 0;
        let twice = bit(28);
        let ticket = if invoke {
            step as i32 as u64
        } else {
            expected[0]
        };
        let pins = [
            (index as i64 - 1) as u64,
            ticket,
            bit(29) as u64,
            bit(30) as u64,
            p.clear as u64,
            p.load as u64,
            twice as u64,
            bit(32) as u64,
            bit(33) as u64,
            delay as u64,
            p.preset as u64,
        ];
        for (dst, value) in inputs.into_iter().zip(pins) {
            vm.write_variable_raw(dst, value).unwrap();
        }
        vm.run_round(now).unwrap();
        if invoke {
            expected[0] = ticket;
            let c = &mut channels[index];
            c.call(now, bit(29), bit(30), &p, &mut expected);
            expected[1] = expected[2];
            if twice {
                c.call(now, bit(32), bit(33), &p, &mut expected);
            }
            calls += 1 + twice as u64;
        }
        for ((slot, name), wanted) in outputs.into_iter().zip(OUT).zip(expected) {
            let seen = vm.read_variable_raw(slot).unwrap();
            if seen != wanted {
                panic!("scan={step} seed={seed} t={now} pins={pins:?} name={name} expected={wanted} actual={seen}");
            }
        }
        if step % 20_000_000 == 0 {
            println!("step={step} elapsed={:?}", start.elapsed());
        }
    }
    println!(
        "ok scans={scans} calls={calls} values={} seed={seed} elapsed={:?}",
        scans * OUT.len() as u64,
        start.elapsed()
    );
}

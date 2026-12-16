//! Release benchmark. Run from the workspace root. Batch times are ns/op.
mod workloads;
use ia2_engine::{check, compile};
use ia2_st::{run_scan, ScanOutcome};
use std::{hint::black_box, sync::atomic::AtomicBool, time::Instant};

fn measure<T>(label: &str, batch: usize, run: impl FnMut() -> T) {
    percentiles(label, batch, 1, run)
}

fn percentiles<T>(label: &str, batch: usize, stride: usize, mut run: impl FnMut() -> T) {
    let count = 100 * stride + 1;
    let mut samples = Vec::with_capacity(count);
    for n in 0..count + 5 {
        let start = Instant::now();
        for _ in 0..batch {
            black_box(run());
        }
        if n >= 5 {
            samples.push(start.elapsed().as_nanos() as f64 / batch as f64);
        }
    }
    samples.sort_unstable_by(f64::total_cmp);
    println!(
        "{label}\t{batch}\t{:.1}\t{:.1}\t{:.1}",
        samples[50 * stride],
        samples[95 * stride],
        samples[99 * stride]
    );
}
// Mix all states with a relatively prime increment. Separate sparse and
// dense CASE layouts. Validate an accumulated result after each workload.
// The CASE and array indices repeat after 65,536 cycles. Bound the
// counter before multiplication so long profiles cannot produce a negative
// index through signed overflow. All measured batches stay in the first lap.
fn dispatch(states: i32, stride: i32) -> String {
    use std::fmt::Write;
    let mut source = format!(
        "PROGRAM main VAR cycles, state, view, sum : DINT; END_VAR
        cycles := (cycles MOD 65536) + 1;
        state := ((cycles * 137) MOD {states}) * {stride};
        CASE state OF\n"
    );
    for i in 0..states {
        writeln!(source, "{}: view := {};", i * stride, (i * 37 + 17) % 601).unwrap();
    }
    source.push_str("ELSE view := -1; END_CASE; sum := (sum + view) MOD 1000000; END_PROGRAM");
    source
}

fn main() {
    let loops = "PROGRAM main VAR i, acc : DINT; END_VAR FOR i := 1 TO 256 DO acc := (acc + i) MOD 1000000; END_FOR; END_PROGRAM";
    let counter = "PROGRAM main VAR ticks : DINT; END_VAR ticks := ticks + 1; END_PROGRAM";
    let transfer = include_str!("workloads/transfer.st");
    let rotating = include_str!("workloads/rotating.st");
    let burst = include_str!("workloads/burst.st");
    let sweep = include_str!("workloads/sweep.st");
    let calibration = include_str!("workloads/calibration.st");
    let process = include_str!("../../../examples/native_process/pous/main.st");
    let small = dispatch(4, 1);
    let dense = dispatch(256, 1);
    let sparse = dispatch(256, 7919);
    let large = dispatch(1024, 1);
    let mixer = include_str!("../../../examples/loop_overview/pous/mixer.st");
    let gear = include_str!("../../../examples/eg_gear_incycle/pous/main.st");
    let mut files = std::fs::read_dir("library/process-control/pous")
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .filter(|p| p.extension().is_some_and(|s| s == "st"))
        .collect::<Vec<_>>();
    files.sort();
    assert!(!files.is_empty());
    let lib = files
        .iter()
        .map(|p| std::fs::read_to_string(p).unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    println!("workload\tbatch\tmedian_ns\tp95_ns\tp99_ns");
    for (name, src, batch) in [
        ("counter", counter, 5000),
        ("mixer", mixer, 1000),
        ("gear", gear, 1000),
        ("loop", loops, 50),
        ("library", lib.as_str(), 100),
        ("transfer", transfer, 64),
        ("rotating", rotating, 64),
        ("burst", burst, 64),
        ("sweep", sweep, 4),
        ("calibration", calibration, 4),
        ("process", process, 32),
        ("case4", small.as_str(), 256),
        ("case256", dense.as_str(), 256),
        ("sparse256", sparse.as_str(), 256),
        ("case1024", large.as_str(), 256),
    ] {
        let c = compile(src).unwrap();
        assert!(check(src).is_empty());
        measure(&format!("check/{name}"), 1, || check(black_box(src)));
        measure(&format!("compile/{name}"), 1, || {
            compile(black_box(src)).unwrap()
        });
        if matches!(
            name,
            "counter" | "library" | "transfer" | "rotating" | "sweep" | "process"
        ) {
            // Short startups can finish in only a few clock ticks.
            // Observe 100 samples above P99 and time each start separately.
            percentiles(&format!("start-scan/{name}"), 1, 100, || {
                first_scan(black_box(&c))
            });
            measure(&format!("compile-start-scan/{name}"), 1, || {
                first_scan(&compile(black_box(src)).unwrap())
            });
        }
        let mut vm = c.start().unwrap();
        let stop = AtomicBool::new(false);
        let mut us = 0;
        measure(&format!("scan/{name}"), batch, || {
            us += 1000;
            let outcome = run_scan(black_box(&mut vm), us, &stop).unwrap();
            assert_eq!(outcome, ScanOutcome::Completed);
        });
        let values = c
            .debug()
            .variables
            .iter()
            .filter(|s| s.scalar.is_some())
            .map(|v| (v.name.as_str(), vm.read_variable_raw(v.slot).unwrap()))
            .collect::<std::collections::BTreeMap<_, _>>();
        verify(name, us / 1000, &values);
    }
    workloads::monitors();
}

fn verify(name: &str, cycles: u64, values: &std::collections::BTreeMap<&str, u64>) {
    if name == "process" {
        // Independent integer reference in scripts/bench-periodic.py.
        assert_eq!(cycles, 3392);
        assert_eq!(values["scanNo"], cycles);
        assert_eq!(values["frameCode"], 634682);
        assert_eq!(values["traceCode"], 713616);
        assert_eq!(values["highCount"], 50);
        assert_eq!(values["total"] as u32, (-448.0_f32).to_bits());
    }
    let states = match name {
        "case4" => 4,
        "case256" | "sparse256" => 256,
        "case1024" => 1024,
        _ => 0,
    };
    if states > 0 {
        let sum = (1..=cycles)
            .map(|i| ((i * 137 % states) * 37 + 17) % 601)
            .sum::<u64>()
            % 1_000_000;
        assert_eq!(values["cycles"], cycles);
        assert_eq!(values["sum"], sum);
    }
    if name == "sweep" {
        assert_eq!(values["i"], 8192);
        assert_eq!(values["view"], cycles + 41);
        assert_eq!(values["checksum"], cycles * 8192 + 41);
    }
    if name == "calibration" {
        let position = (cycles * 17) % 8192;
        let value = position as f32 * 2.5 - 1.5;
        assert_eq!(values["i"], 8192);
        assert_eq!(values["position"], position);
        assert_eq!(values["view"], u64::from(value.to_bits()));
    }
    if name == "burst" {
        assert_eq!(values["view"], cycles + 31);
    }
    if name == "rotating" {
        assert_eq!(values["stale"], 0);
    }
    if name == "transfer" || name == "rotating" {
        assert_eq!(values["cycles"], cycles);
        assert_eq!(values["view"], cycles);
    }
    let fields = values
        .iter()
        .map(|(name, bits)| format!("{name}={bits}"))
        .collect::<Vec<_>>();
    eprintln!("{name} {cycles} {}", fields.join(","));
}

fn first_scan(program: &ia2_st::Program) {
    let mut vm = program.start().unwrap();
    let stop = AtomicBool::new(false);
    let outcome = run_scan(black_box(&mut vm), 1000, &stop).unwrap();
    assert_eq!(outcome, ScanOutcome::Completed);
    black_box(vm);
}

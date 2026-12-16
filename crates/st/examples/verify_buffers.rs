//! Compare the complete work area and two independently triggered captures
//! against plain Rust arrays. Real ST execution, simulated scan timestamps.
use ia2_st::compile;
use std::time::Instant;

const N: usize = 513;

fn main() {
    let scans = std::env::args()
        .nth(1)
        .map(|s| s.parse::<u64>().expect("scan count"))
        .unwrap_or(1_000_000);
    let mut seed = std::env::args()
        .nth(2)
        .map(|s| s.parse::<u64>().expect("seed"))
        .unwrap_or(125737);
    assert!(
        scans > 0 && std::env::args().len() <= 3,
        "usage: verify_buffers [scans>0] [seed]"
    );
    let original = seed;
    let program = compile(include_str!(
        "../../../examples/native_bulk/pous/capture.st"
    ))
    .unwrap();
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
        "position",
        "width",
        "request",
        "markFirst",
        "takeFirst",
        "takeSecond",
        "stampEnds",
    ]
    .map(slot);
    let buffers = ["work", "first", "second"].map(slot);
    let last_edit = slot("lastEdit");
    let mut echoed = 0i32;
    let mut work = [0i32; N];
    let mut first = work;
    let mut second = work;
    work[..2].copy_from_slice(&[17, 18]);
    first[..2].copy_from_slice(&[17, 18]);
    second[0] = 4;
    let start = Instant::now();
    for scan in 1..=scans {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let position = (seed >> 32) as usize % N;
        let width = [
            0, 1, 2, 3, 32, 39, 40, 41, 42, 43, 128, 255, 256, 257, 512, N,
        ][(seed >> 13) as usize & 15];
        let request = seed as i32;
        let mark = seed & 64 != 0;
        let capture = seed & 32 != 0;
        let slow = (seed >> 16) & 7 == 0;
        let stamp = seed & 128 != 0;
        let values = [
            position as u64,
            width as u64,
            request as u64,
            mark as u64,
            capture as u64,
            slow as u64,
            stamp as u64,
        ];
        for (slot, value) in inputs.into_iter().zip(values) {
            vm.write_variable_raw(slot, value).unwrap();
        }
        vm.run_round(scan * 1000).unwrap();
        if scan == 1 {
            first[position] = -99;
            work[(position + 1) % N] = 73;
        }
        if mark {
            first[position] = -99;
            echoed = -99;
        }
        for i in 0..width {
            echoed = request.wrapping_add(i as i32);
            work[(position + i) % N] = echoed;
        }
        if stamp {
            work[0] = request;
            work[N - 1] = request.wrapping_neg();
            first[N - 1] = -7;
        }
        assert_eq!(
            vm.read_variable_raw(last_edit).unwrap(),
            echoed as u64,
            "seed={original}, scan={scan}, last edit"
        );
        if capture {
            first = work;
        }
        if slow {
            second = work;
        }
        for (base, frame) in buffers.into_iter().zip([&work, &first, &second]) {
            // The opaque symbol is followed by the packed payload.
            for (i, &value) in frame.iter().enumerate() {
                let actual = vm.read_variable_raw(base + 1 + i as u16).unwrap();
                assert_eq!(
                    actual, value as u64,
                    "seed={original}, scan={scan}, block={base}, index={i}"
                );
            }
        }
    }
    println!(
        "ok scans={scans} words_per_scan={} seed={original} elapsed={:?}",
        3 * N,
        start.elapsed()
    );
}

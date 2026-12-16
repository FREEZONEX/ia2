//! One shared budget across calls. When a scan aborts, no part of that
//! scan may be published or checkpointed by the host.
use crate::{Trap, Vm};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Hard per-scan ceilings, independent of the five-overrun cadence watchdog.
/// A finite instruction budget also terminates a loop on hosts whose clock
/// resolution is coarse. Clock/Stop checks are amortized over 256 work units.
pub(crate) const MAX_SCAN_INSTRUCTIONS: u64 = 10_000_000;
pub(crate) const MAX_SCAN_TIME: Duration = Duration::from_secs(1);
/// Stop is a request for the next scan boundary: a healthy program finishes
/// the scan in flight, so its outputs and final RETAIN checkpoint stay
/// consistent. Only a scan still running this long after Stop was first
/// sampled is treated as hung and discarded.
pub(crate) const STOP_GRACE: Duration = Duration::from_millis(250);
const CHECK_INTERVAL: u64 = 256;

/// Which per-scan ceiling ended a scan, with its value, so the fault can say
/// what was exceeded instead of leaving the reader to look the number up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Budget {
    Instructions(u64),
    Time(Duration),
}

impl Budget {
    pub fn describe(self) -> String {
        match self {
            Budget::Instructions(n) => format!("instruction limit ({n} opcodes per scan)"),
            Budget::Time(d) if d >= Duration::from_millis(1) => {
                format!("time limit ({} ms per scan)", d.as_millis())
            }
            Budget::Time(d) => format!("time limit ({} us per scan)", d.as_micros()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanOutcome {
    /// The scan ran to its end; Stop, if pending, is handled at the boundary.
    Completed,
    /// Stop outlasted `STOP_GRACE` inside a scan: the VM state is partial.
    Stopped,
    BudgetExceeded(Budget),
}

pub(crate) struct ScanGuard<'a> {
    stop: &'a AtomicBool,
    deadline: Instant,
    time_limit: Duration,
    stop_seen: Option<Instant>,
    stop_grace: Duration,
    /// Opcodes executed before the current window began.
    instructions: u64,
    /// Opcodes the current window admits, and how many of them are left. The
    /// per-opcode work is one decrement; the clock, Stop and the instruction
    /// ceiling are looked at when a window runs out.
    window_len: u64,
    window_left: u64,
    limit: u64,
    outcome: ScanOutcome,
}

impl<'a> ScanGuard<'a> {
    fn new(stop: &'a AtomicBool, time_limit: Duration, stop_grace: Duration, limit: u64) -> Self {
        // Admit the first window at the same instant that starts the
        // deadline. A short scan needs two clock samples (entry and exit).
        let now = Instant::now();
        let stop_seen = stop.load(Ordering::Relaxed).then_some(now);
        let first = if time_limit.is_zero() || (stop_seen.is_some() && stop_grace.is_zero()) {
            0
        } else {
            CHECK_INTERVAL.min(limit)
        };
        Self {
            stop,
            deadline: now + time_limit,
            time_limit,
            stop_seen,
            stop_grace,
            instructions: 0,
            window_len: first,
            window_left: first,
            limit,
            outcome: ScanOutcome::Completed,
        }
    }

    fn check_clock_and_stop(&mut self) {
        if self.stop.load(Ordering::Relaxed) && self.stop_grace_expired() {
            self.outcome = ScanOutcome::Stopped;
        } else {
            self.check_deadline();
        }
    }

    fn stop_grace_expired(&mut self) -> bool {
        let seen = *self.stop_seen.get_or_insert_with(Instant::now);
        seen.elapsed() >= self.stop_grace
    }

    fn check_deadline(&mut self) {
        if self.outcome == ScanOutcome::Completed && Instant::now() >= self.deadline {
            self.outcome = ScanOutcome::BudgetExceeded(Budget::Time(self.time_limit));
        }
    }

    /// The window just ran out, i.e. every opcode it admitted has executed.
    /// Account for them, look at Stop, the clock and the instruction ceiling,
    /// and open the next window, or end the scan.
    #[inline(never)]
    fn checkpoint(&mut self) -> bool {
        self.instructions += self.window_len;
        self.check_clock_and_stop();
        if self.outcome == ScanOutcome::Completed && self.instructions >= self.limit {
            self.outcome = ScanOutcome::BudgetExceeded(Budget::Instructions(self.limit));
        }
        if self.outcome != ScanOutcome::Completed {
            return false;
        }
        // This call's opcode opens the next window: CHECK_INTERVAL opcodes,
        // fewer when the ceiling falls inside it, so the ceiling is exact.
        self.window_len = (self.limit - self.instructions).min(CHECK_INTERVAL);
        self.window_left = self.window_len - 1;
        true
    }
}

pub(crate) trait Meter {
    fn allow(&mut self) -> bool;

    /// Scalar text and aggregate transfers use the same work scale.
    /// The largest request is the sum of two 65,535-unit strings.
    fn allow_text(&mut self, units: usize) -> bool {
        debug_assert!(units <= 2 * u16::MAX as usize);
        self.allow_more(units.div_ceil(4) as u64)
    }

    // The first word was charged by the ordinary dispatch. Preserve
    // the scalar work limit when replacing a loop with a bulk move.
    fn allow_block(&mut self, words: u16) -> bool {
        self.allow_more(u64::from(words.saturating_sub(1)))
    }

    fn allow_more(&mut self, extra: u64) -> bool {
        (0..extra).all(|_| self.allow())
    }
}
impl Meter for ScanGuard<'_> {
    fn allow_more(&mut self, extra: u64) -> bool {
        if extra <= self.window_left {
            self.window_left -= extra;
            return true;
        }
        // Check the clock before a large operation and force the next dispatch
        // (or the caller on completion) to check the clock again.
        self.instructions += self.window_len - self.window_left;
        self.window_len = 0;
        self.window_left = 0;
        self.check_clock_and_stop();
        if self.outcome == ScanOutcome::Completed && extra > self.limit - self.instructions {
            self.outcome = ScanOutcome::BudgetExceeded(Budget::Instructions(self.limit));
        }
        if self.outcome != ScanOutcome::Completed {
            return false;
        }
        self.instructions += extra;
        true
    }

    #[inline]
    fn allow(&mut self) -> bool {
        if self.window_left > 0 {
            self.window_left -= 1;
            return true;
        }
        self.checkpoint()
    }
}

pub fn run_scan(vm: &mut Vm<'_>, uptime_us: u64, stop: &AtomicBool) -> Result<ScanOutcome, Trap> {
    let watchdog_us = vm.schedule().watchdog_us;
    let stop_grace = vm.schedule().stop_grace.min(STOP_GRACE);
    let time_limit = if watchdog_us == 0 {
        MAX_SCAN_TIME
    } else {
        Duration::from_micros(watchdog_us).min(MAX_SCAN_TIME)
    };
    let mut guard = ScanGuard::new(stop, time_limit, stop_grace, MAX_SCAN_INSTRUCTIONS);
    if vm
        .execute(uptime_us, &mut guard)
        .inspect_err(|&trap| vm.retire(trap))?
    {
        // Also cover a slow final opcode / a scan shorter than the sampling
        // interval. Only the clock: a completed scan is consistent, so a
        // pending Stop is honoured by the caller at this boundary instead of
        // discarding the scan (and with it the final RETAIN checkpoint).
        guard.check_deadline();
    }
    if guard.outcome != ScanOutcome::Completed {
        vm.retire(Trap::BudgetExceeded);
    }
    Ok(guard.outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compile;

    #[test]
    fn nested_infinite_loop_hits_the_shared_instruction_budget() {
        let c = compile(
            "FUNCTION spin : DINT VAR x : DINT; END_VAR
             WHILE TRUE DO x := x + 1; END_WHILE; spin := x; END_FUNCTION
             PROGRAM main VAR y : DINT; END_VAR y := spin(); END_PROGRAM",
        )
        .unwrap();
        let mut vm = c.start().unwrap();
        let stop = AtomicBool::new(false);
        let mut guard = ScanGuard::new(&stop, Duration::from_secs(5), Duration::ZERO, 1000);
        assert!(!vm.execute(0, &mut guard).unwrap());
        assert_eq!(
            guard.outcome,
            ScanOutcome::BudgetExceeded(Budget::Instructions(1000))
        );
        assert_eq!(guard.instructions, 1000);
        assert!(vm.call_depth() > 1, "interrupted inside the callee");
    }

    #[test]
    fn stop_is_observed_inside_an_in_flight_scan() {
        let stop = AtomicBool::new(false);
        let mut guard = ScanGuard::new(
            &stop,
            Duration::from_secs(5),
            Duration::ZERO,
            MAX_SCAN_INSTRUCTIONS,
        );
        assert!(guard.allow());
        stop.store(true, Ordering::Relaxed);
        for _ in 0..CHECK_INTERVAL {
            if !guard.allow() {
                assert_eq!(guard.outcome, ScanOutcome::Stopped);
                return;
            }
        }
        panic!("Stop must interrupt within 256 instructions");
    }

    #[test]
    fn expired_time_budget_stops_before_executing_an_instruction() {
        let stop = AtomicBool::new(false);
        let mut guard =
            ScanGuard::new(&stop, Duration::ZERO, Duration::ZERO, MAX_SCAN_INSTRUCTIONS);
        assert!(!guard.allow());
        assert_eq!(
            guard.outcome,
            ScanOutcome::BudgetExceeded(Budget::Time(Duration::ZERO))
        );
        assert_eq!(guard.instructions, 0);
    }

    #[test]
    fn stop_is_deferred_until_its_grace_has_elapsed() {
        let stop = AtomicBool::new(true);
        let grace = Duration::from_millis(40);
        let mut guard =
            ScanGuard::new(&stop, Duration::from_secs(30), grace, MAX_SCAN_INSTRUCTIONS);
        // The first sample sees Stop but a healthy scan still gets its grace.
        assert!(guard.allow());
        let seen = guard.stop_seen.expect("first sighting is recorded");
        let give_up = Instant::now() + Duration::from_secs(10);
        loop {
            if !guard.allow() {
                break;
            }
            assert!(Instant::now() < give_up, "Stop must end a hung scan");
        }
        assert_eq!(guard.outcome, ScanOutcome::Stopped);
        assert!(seen.elapsed() >= grace, "interrupted before the grace");
    }

    #[test]
    fn a_pending_stop_does_not_discard_a_scan_that_completes() {
        let c = compile("PROGRAM main VAR x : DINT; END_VAR x := x + 1; END_PROGRAM").unwrap();
        let mut vm = c.start().unwrap();
        let stop = AtomicBool::new(true);
        assert_eq!(
            run_scan(&mut vm, 0, &stop).unwrap(),
            ScanOutcome::Completed,
            "the caller honours Stop at the boundary; the finished scan is consistent"
        );
    }

    /// Counts opcodes and never pauses.
    struct CountOpcodes(u64);

    impl Meter for CountOpcodes {
        fn allow(&mut self) -> bool {
            self.0 += 1;
            true
        }
    }

    /// One scan of `source` under a guard with the given opcode ceiling and
    /// no time or Stop pressure: how the round ended, the guard's verdict,
    /// and how many opcodes it had counted.
    fn guarded_scan(source: &str, limit: u64) -> (bool, ScanOutcome, u64) {
        let c = compile(source).unwrap();
        let mut vm = c.start().unwrap();
        let stop = AtomicBool::new(false);
        let mut guard = ScanGuard::new(&stop, Duration::from_secs(30), Duration::ZERO, limit);
        let round = vm.execute(0, &mut guard).unwrap();
        (round, guard.outcome, guard.instructions)
    }

    const SPIN: &str =
        "PROGRAM main VAR x : DINT; END_VAR WHILE TRUE DO x := x + 1; END_WHILE; END_PROGRAM";

    #[test]
    fn the_instruction_ceiling_admits_exactly_that_many_opcodes() {
        let source = "PROGRAM main VAR i : DINT; a : DINT; END_VAR
                      FOR i := 1 TO 300 DO a := a + i; END_FOR; END_PROGRAM";
        let c = compile(source).unwrap();
        let mut vm = c.start().unwrap();
        let mut count = CountOpcodes(0);
        vm.execute(0, &mut count).unwrap();
        let total = count.0;
        assert!(
            total > 3 * CHECK_INTERVAL && !total.is_multiple_of(CHECK_INTERVAL),
            "the scan ({total} opcodes) must end strictly inside a window"
        );

        for limit in [total, total + 1, total + CHECK_INTERVAL] {
            let (round, outcome, _) = guarded_scan(source, limit);
            assert!(round, "limit {limit}");
            assert_eq!(outcome, ScanOutcome::Completed, "limit {limit}");
        }
        let (round, outcome, executed) = guarded_scan(source, total - 1);
        assert!(!round);
        assert_eq!(
            outcome,
            ScanOutcome::BudgetExceeded(Budget::Instructions(total - 1))
        );
        assert_eq!(
            executed,
            total - 1,
            "stopped before the opcode over the line"
        );
    }

    #[test]
    fn the_instruction_ceiling_is_exact_at_window_edges() {
        for limit in [0, 1, 2, 255, 256, 257, 511, 512, 513, 1000] {
            let (round, outcome, executed) = guarded_scan(SPIN, limit);
            assert!(!round, "limit {limit}");
            assert_eq!(
                outcome,
                ScanOutcome::BudgetExceeded(Budget::Instructions(limit)),
                "limit {limit}"
            );
            assert_eq!(executed, limit, "limit {limit}");
        }
    }

    #[test]
    fn a_budget_fault_names_the_ceiling_and_its_value() {
        assert_eq!(
            Budget::Instructions(MAX_SCAN_INSTRUCTIONS).describe(),
            "instruction limit (10000000 opcodes per scan)"
        );
        assert_eq!(
            Budget::Time(MAX_SCAN_TIME).describe(),
            "time limit (1000 ms per scan)"
        );
        // A short explicit container watchdog is what the reader must see.
        assert_eq!(
            Budget::Time(Duration::from_millis(20)).describe(),
            "time limit (20 ms per scan)"
        );
        assert_eq!(
            Budget::Time(Duration::from_micros(500)).describe(),
            "time limit (500 us per scan)"
        );
    }
}

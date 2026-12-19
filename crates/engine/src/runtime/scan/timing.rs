//! Deadline accounting for free-running tasks and synchronized I/O.
use super::*;

impl Scan<'_> {
    pub(super) fn synchronized_device(
        devices: &Devices,
        expected: Option<Duration>,
    ) -> Result<Option<usize>, String> {
        let mut clocks = devices
            .iter()
            .enumerate()
            .filter_map(|(i, d)| d.cycle_period().map(|period| (i, period)));
        match (clocks.next(), clocks.next(), expected) {
            (None, None, None) => Ok(None),
            (Some((index, actual)), None, Some(period)) if actual == period => Ok(Some(index)),
            _ => Err("configured scan clock unavailable; refusing timer fallback".into()),
        }
    }

    pub(super) fn configure_clock(
        task: &ScanTask<'_>,
        sync: bool,
    ) -> Result<Option<iocore::realtime::DeadlineTimer>, String> {
        let clock = task.scan_clock;
        // Only the matching clock can request round-robin scheduling.
        // Configure the dedicated scan thread before the first dispatch.
        let mut realtime_timer = false;
        if sync || clock.is_system() {
            let (key, source) = if sync {
                ("IA2_SCAN_SYNC_RT_PRIORITY", "synchronized")
            } else {
                ("IA2_SCAN_TIMER_RT_PRIORITY", "timer-driven")
            };
            let requested = iocore::realtime::configured_priority(key)
                .map_err(|e| format!("{source} PLC scheduling failed: {e}"))?;
            if let Some(priority) = requested {
                iocore::realtime::set_current_thread_round_robin(priority).map_err(|e| {
                    format!("{source} PLC scheduling failed: {key}={priority}: {e}")
                })?;
                tracing::info!(priority, source, "verified PLC scan thread SCHED_RR");
                if !sync {
                    task.state
                        .linux_rt_priority
                        .store(priority as u32, Ordering::Relaxed);
                    realtime_timer = true;
                }
            }
        }
        #[cfg(windows)]
        if clock.is_system() && !sync {
            use iocore::realtime::WINDOWS_SCAN_PRIORITY as KEY;
            let requested = std::env::var_os(KEY);
            match iocore::realtime::configure_scan_priority(requested.as_deref()) {
                Ok(Some(priority)) => task
                    .state
                    .windows_priority
                    .store(priority, Ordering::Relaxed),
                Ok(None) => {}
                Err(error) if requested.is_some() => return Err(format!("{KEY}: {error}")),
                Err(error) => {
                    tracing::warn!(%error, "could not verify Windows scan thread priority")
                }
            }
        }
        #[cfg(target_os = "macos")]
        if clock.is_system() && !sync {
            const KEY: &str = "IA2_MACOS_SCAN_BUDGET_US";
            const PRECEDENCE: &str = "IA2_MACOS_SCAN_PRECEDENCE";
            let requested = std::env::var_os(PRECEDENCE);
            if let Some(value) = std::env::var_os(KEY) {
                if requested.is_some() {
                    return Err(format!("set either {KEY} or {PRECEDENCE}, not both"));
                }
                let budget: u32 = value
                    .to_str()
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| format!("{KEY} must be a positive integer in microseconds"))?;
                let period = Duration::from_millis(u64::from(task.state.scan_period_ms));
                let (timer, wake) = iocore::realtime::DeadlineTimer::with_budget(period, budget)
                    .map_err(|e| format!("{KEY}: {e}"))?;
                task.state
                    .wake
                    .timer
                    .set(wake)
                    .map_err(|_| "scan timer already installed".to_owned())?;
                task.state.macos_budget_us.store(budget, Ordering::Relaxed);
                tracing::info!(budget_us = budget, ?period, "verified Mach scan policy");
                return Ok(Some(timer));
            }
            // Prefer this dedicated scan thread over competing build
            // workers. It remains subject to time sharing and task limits.
            let importance = match requested.as_ref() {
                None => 16,
                Some(raw) => raw
                    .to_str()
                    .and_then(|s| s.parse::<u32>().ok())
                    .filter(|&n| n <= 16)
                    .ok_or_else(|| format!("{PRECEDENCE} must be an integer from 0 to 16"))?,
            };
            if importance != 0 {
                match iocore::realtime::set_current_thread_precedence(importance as i32) {
                    Ok(()) => task
                        .state
                        .macos_precedence
                        .store(importance, Ordering::Relaxed),
                    Err(error) if requested.is_some() => {
                        return Err(format!("{PRECEDENCE}: {error}"))
                    }
                    Err(error) => tracing::warn!(%error, "could not verify scan thread precedence"),
                }
            }
        }
        let native = cfg!(target_os = "linux") && clock.is_system();
        if native {
            if let Err(error) = iocore::realtime::set_current_thread_min_timerslack() {
                tracing::warn!(%error,"failed to tighten scan timer slack; keeping kernel default");
            }
        }
        if !clock.is_system() || !cfg!(any(target_os = "linux", target_os = "macos", windows)) {
            return Ok(None);
        }
        match iocore::realtime::DeadlineTimer::open() {
            Ok((timer, wake)) => {
                task.state
                    .wake
                    .timer
                    .set(wake)
                    .map_err(|_| "scan timer already installed".to_owned())?;
                Ok(Some(timer))
            }
            Err(error) if realtime_timer => {
                Err(format!("SCHED_RR scan timer unavailable: {error}"))
            }
            Err(error) => {
                tracing::warn!(%error, "native scan timer unavailable, using fallback");
                Ok(None)
            }
        }
    }

    pub(super) fn advance(
        &mut self,
        call: Invocation,
        sync: bool,
        input_start: Instant,
        #[cfg(feature = "scan-trace")] points: [Option<Instant>; 4],
    ) {
        let i = call.unit;
        let clock = &mut self.clocks[call.task];
        let due = clock.next_due;
        let interval = clock.interval;
        let next = clock.deadline();
        let after = self.task.scan_clock.now();
        let missed = !sync && next <= after;
        if i == clock.last_unit {
            // Slide the whole task after a miss. Earlier programs must
            // never run their next scan before their peers catch up.
            clock.next_due = if missed { after + interval } else { next };
        }
        let c = &mut self.progress[i];
        c.deadline_misses += u64::from(missed);
        self.task.state.timing.record(
            i,
            c.scan_count,
            after.saturating_duration_since(input_start),
            (!sync).then(|| input_start.saturating_duration_since(due)),
            c.deadline_misses,
        );
        if !missed {
            c.consecutive_overruns = 0;
            return;
        }
        c.consecutive_overruns = c.consecutive_overruns.saturating_add(1);
        let _previous = self
            .task
            .state
            .scan_overruns
            .fetch_add(1, Ordering::Relaxed);
        #[cfg(feature = "scan-trace")]
        if let [Some(tick), Some(inputs_done), Some(logic), Some(logic_done)] = points {
            self.trace.miss(crate::scan_trace::Miss {
                unit: i,
                scan: c.scan_count,
                total: _previous.wrapping_add(1),
                interval,
                points: [
                    due,
                    tick,
                    input_start,
                    inputs_done,
                    logic,
                    logic_done,
                    after,
                ],
                sleep: self.sleep_points,
            });
        }
        let instance = &self.task.units[i].instance;
        if !c.warned_overrun {
            tracing::warn!(%instance,overrun_us=(after-next).as_micros() as u64,
                interval_us=interval.as_micros() as u64,"scan overrun; advancing deadline from task completion");
            c.warned_overrun = true;
        }
        let completed = c.scan_count;
        let streak = c.consecutive_overruns;
        if streak >= WATCHDOG_OVERRUN_THRESHOLD && !self.latched() {
            let state = self.task.state;
            let window = state.timing.watchdog_window(i, completed);
            let _ = state.watchdog_window.set(window);
            self.inhibit(format!(
                "scan watchdog: {streak} consecutive overruns on {instance}"
            ));
        }
    }

    pub(super) fn update_metrics(&self, tick: Instant) {
        let state = self.task.state;
        let longest = self
            .progress
            .iter()
            .map(|c| c.consecutive_overruns)
            .max()
            .unwrap_or_default();
        state
            .consecutive_scan_overruns
            .store(longest, Ordering::Relaxed);
        let elapsed = self.task.scan_clock.elapsed_since(tick).as_micros() as u64;
        state.max_scan_us.fetch_max(elapsed, Ordering::Relaxed);
        state.last_scan_us.store(elapsed, Ordering::Release);
    }

    /// The dedicated worker owns one timer for all interruptible scan waits.
    /// A paused VM still has deadlines for pulses and command admission.
    pub(super) async fn wait_until(&mut self, target: Instant) -> Result<(), String> {
        if let Some(timer) = &mut self.timer {
            let Err(error) = timer.wait(target) else {
                return Ok(());
            };
            if self.task.state.macos_budget_us.load(Ordering::Relaxed) != 0 {
                return Err(format!("configured Mach scan wait failed: {error}"));
            }
            if self.task.state.linux_rt_priority.load(Ordering::Relaxed) != 0 {
                return Err(format!("configured SCHED_RR scan wait failed: {error}"));
            }
            tracing::warn!(%error, "native scan timer failed, using fallback");
            self.timer = None;
        }
        tokio::select! {
            biased;
            _ = self.task.state.wake.fallback.notified() => {},
            _ = tokio::time::sleep_until(target.into()) => {},
        }
        Ok(())
    }

    pub(super) async fn sleep_until_next(&mut self) -> Result<(), String> {
        #[cfg(feature = "scan-trace")]
        {
            self.sleep_points = None;
        }
        let clock = self.task.scan_clock;
        let earliest = self
            .clocks
            .iter()
            .map(|c| c.next_due)
            .min()
            .expect("scheduled task");
        let now = clock.now();
        if earliest <= now || self.stop_requested() {
            return Ok(());
        }
        // Wakeups do not move task or sample deadlines. Short periods
        // piggyback samples on invocations to avoid an extra timer tick.
        let next = if earliest - now > Duration::from_millis(10) {
            earliest.min(self.last_sample.unwrap_or(now) + SNAPSHOT_PERIOD)
        } else {
            earliest
        };
        let target = self.service_before(next, false);
        if target <= now {
            return Ok(());
        }
        #[cfg(feature = "scan-trace")]
        let requested = self.trace.point();
        self.wait_until(target).await?;
        #[cfg(feature = "scan-trace")]
        {
            self.sleep_points = requested
                .zip(self.trace.point())
                .map(|(a, b)| [a, target, b]);
        }
        Ok(())
    }
}

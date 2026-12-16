//! Dispatch one program of a due task. Forces win over inputs. User logic still wins
//! over forces, and the latch always wins over normal output publication.
use super::*;

impl Scan<'_> {
    pub(super) async fn dispatch(
        &mut self,
        call: Invocation,
        mode: RuntimeMode,
        sync: bool,
        #[cfg(feature = "scan-trace")] tick: Option<Instant>,
    ) -> bool {
        let i = call.unit;
        let input_start = self.task.scan_clock.now();
        if !sync {
            let state = self.task.state;
            let clock = &self.clocks[call.task];
            let delay = input_start.saturating_duration_since(clock.next_due);
            let micros = delay.as_micros() as u64;
            if delay >= clock.interval {
                state.late_starts.fetch_add(1, Ordering::Relaxed);
            }
            state
                .max_start_delay_us
                .fetch_max(micros, Ordering::Relaxed);
            state.last_start_delay_us.store(micros, Ordering::Release);
        }
        if let Err(why) = self.io.read(i, &mut self.vms[i], self.devices, sync).await {
            self.cycle_fault(&why);
        }
        #[cfg(feature = "scan-trace")]
        let inputs_done = self.trace.point();

        let unit = &self.task.units[i];
        let vm = &mut self.vms[i];
        for (&slot, &write) in &self.forced[i] {
            if let Err(error) = vm.apply_write(write) {
                record_fault(
                    self.task.fault,
                    format!("force failed on {} slot {slot}: {error:?}", unit.instance),
                );
                return false;
            }
            // Registering a force while paused must not turn an earlier
            // pulse into a permanent write. Only application replaces it.
            if !self.pulses.is_empty() {
                self.pulses.clear((i, slot));
            }
        }

        #[cfg(feature = "scan-trace")]
        let logic = self.trace.point();
        // A late fifth invocation can still compute, but must not enqueue
        // another ordinary write. Only read the clock per channel when
        // this deadline can trip the watchdog. advance() records the
        // completed invocation and owns the latch and its timing window.
        let deadline = (!sync
            && self.progress[i].consecutive_overruns >= WATCHDOG_OVERRUN_THRESHOLD - 1)
            .then(|| self.clocks[call.task].deadline());
        let clock = self.task.scan_clock;
        let may_publish = || deadline.is_none_or(|end| clock.now() < end);
        let health = self.task.state.operations.as_ref().map(|operations| {
            let healthy = matches!(mode, RuntimeMode::Running)
                && !self.stop_requested()
                && !self.latched()
                && may_publish()
                && self.forced[i].is_empty()
                && self.io.quality[i].values().all(|q| !q.stale)
                && self.devices.iter().all(|device| device.is_healthy())
                && self.io.parked_outputs[i].is_empty();
            operations.before_scan(
                &mut self.vms[i],
                self.progress[i].scan_count + 1,
                healthy,
                |slot, value| {
                    let name = self.meta[i]
                        .var(slot)
                        .map_or("operation variable", |v| &v.name);
                    self.policy
                        .apply(name, (i, slot), value.into())?
                        .word()
                        .ok_or_else(|| {
                            RuntimeWriteError::Vm("unexpected operation encoding".into())
                        })
                },
            );
            (operations, healthy)
        });

        let now_us = self.task.scan_clock.elapsed_since(self.started).as_micros() as u64;
        match run_scan(&mut self.vms[i], now_us, self.task.stop) {
            Ok(ScanOutcome::Completed) => self.progress[i].scan_count += 1,
            Ok(ScanOutcome::Stopped) => return false,
            Ok(ScanOutcome::BudgetExceeded(budget)) => {
                return self.interrupt(i, VmFault::Budget(budget), now_us);
            }
            Err(trap) => return self.interrupt(i, VmFault::Trap(trap), now_us),
        }
        #[cfg(feature = "scan-trace")]
        let logic_done = self.trace.point();

        if !self.latched() {
            if let Err(why) = self
                .io
                .write(i, &self.vms[i], self.devices, sync, may_publish)
                .await
            {
                self.cycle_fault(&why);
            }
        }
        if let Some((operations, healthy)) = health {
            operations.after_scan(
                &self.vms[i],
                self.progress[i].scan_count,
                healthy
                    && !self.latched()
                    && may_publish()
                    && self.devices.iter().all(|device| device.is_healthy()),
            );
        }
        self.advance(
            call,
            sync,
            input_start,
            #[cfg(feature = "scan-trace")]
            [tick, inputs_done, logic, logic_done],
        );
        true
    }

    #[cold]
    fn interrupt(&self, i: usize, cause: VmFault, now_us: u64) -> bool {
        let state = self.task.state;
        let budget = matches!(cause, VmFault::Budget(_));
        let (reason, trace) = cause.describe(
            &self.task.units[i],
            &self.vms[i],
            self.task.origins,
            self.progress[i].scan_count + 1,
            now_us,
        );
        if budget {
            // Teardown owns the final adapter attempts on a terminal fault.
            state
                .failsafe_status
                .begin(self.devices.iter().map(|d| d.name()));
            note_latch_reason(&state.latch_reason, reason.clone());
            state.watchdog_tripped.store(true, Ordering::Release);
        }
        // Publish the immutable trace before waking either host.
        let _ = state.fault_trace.set(Arc::new(trace));
        record_fault(self.task.fault, reason);
        false
    }
}

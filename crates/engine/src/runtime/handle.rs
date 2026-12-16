//! Operations on a running program. All mutations target this run's
//! command channels or atomic mode. Observation never consumes a command.
use super::*;

impl ProgramHandle {
    pub fn axis_capture(&self, device: &str) -> Option<Arc<dyn iocore::axis_capture::AxisCapture>> {
        self.state
            .axis_capture
            .get()
            .filter(|(name, _)| name == device)
            .map(|(_, capture)| capture.clone())
    }

    /// A device has registered an observer. There may be no recording.
    pub fn has_axis_capture(&self) -> bool {
        self.state.axis_capture.get().is_some()
    }

    /// Call after shutdown, while this handle still owns the passive observer.
    pub fn freeze_axis_capture_for_shutdown(&self) -> Option<Arc<iocore::axis_capture::Capture>> {
        let (_, capture) = self.state.axis_capture.get()?;
        capture.freeze_for_shutdown()
    }

    pub fn retain(&self) -> Arc<retain::RetainControl> {
        self.state.retain.clone()
    }

    /// Stable across handle clones, distinct for every start (also for
    /// ephemeral runs). The RETAIN receipt carries this exact identifier.
    pub fn run_id(&self) -> &str {
        self.state.retain.run_id()
    }

    pub fn operations(&self) -> Option<Arc<Operations>> {
        self.state.operations.clone()
    }

    /// Identity of this run, not of a drive power cycle or a mechanical origin.
    pub fn observation_session(&self) -> &str {
        &self.state.observation_session
    }

    /// Cooperative stop. The scan loop checks the flag between rounds, so a
    /// healthy scan in flight finishes, publishes, and the final RETAIN
    /// checkpoint is written. A scan still running `STOP_GRACE` after the flag
    /// was first sampled (sampled every 256 VM opcodes) is treated as hung and
    /// discarded: nothing of it is published and the final RETAIN flush is
    /// skipped. Adapter calls still finish under their own timeout/teardown
    /// policies.
    ///
    /// Fire-and-forget: returns immediately, doesn't wait for the failsafe
    /// pass. Use `shutdown` to wait for the bounded failsafe/teardown
    /// attempts before proceeding (clean process exit).
    pub fn stop(&self) {
        self.control.stop.store(true, Ordering::Release);
        self.control.wake.notify();
    }

    /// Graceful, awaitable stop for a clean process exit. Requests stop,
    /// then JOINS the scan thread — which runs its always-on failsafe pass
    /// (request each adapter's configured safe values) and each device's
    /// `shutdown` before it returns. Safe-value results remain available in
    /// [`Self::failsafe_status`]; device failures are also logged. Completion
    /// does not establish transmission or physical output state.
    ///
    /// The scan thread waits at most `RECONNECT_JOIN_GRACE` for the background
    /// reconnect worker, so a device still mid-connect delays this by at most
    /// that long; the closing log line then says the worker's outcome is
    /// unconfirmed rather than "exited cleanly".
    /// Use [`Self::wait_for_teardown`] before starting a replacement run;
    /// a worker beyond this grace may still write its late failsafe.
    ///
    /// Unlike `stop`, this waits for completion, so the runtime can drive
    /// the plant safe before exiting rather than racing the service
    /// supervisor's kill timeout. Polling completion before joining keeps
    /// cancellation safe: a caller's timeout cannot leave a blocking join
    /// behind that wedges Tokio runtime destruction. Concurrent callers all
    /// wait for completion; one joins the finished thread.
    pub async fn shutdown(&self) {
        self.stop();
        // The sender lives in ExitGuard, including on panic. A fault value
        // can arrive before teardown, so wait for closure, not the value.
        let mut exit = self.fault_watch();
        while exit.changed().await.is_ok() {}
        loop {
            let finished = {
                let mut slot = self
                    .control
                    .thread
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                match slot.as_ref() {
                    None => return,
                    Some(thread) if thread.is_finished() => slot.take(),
                    Some(_) => None,
                }
            };
            if let Some(thread) = finished {
                if thread.join().is_err() {
                    tracing::error!(
                        "scan thread panicked during shutdown; inspect preceding failsafe errors"
                    );
                }
                return;
            }
            // The thread still runs any remaining destructors.
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }

    /// Stop and wait for both the scan thread and any late reconnect cleanup.
    /// Unlike `shutdown`, this has no reconnect grace limit. A caller may
    /// time out or cancel its wait, but must not start a replacement until a
    /// subsequent wait completes. Clones can wait independently. Completion
    /// means no further calls from this run, not confirmed physical safety.
    pub async fn wait_for_teardown(&self) {
        self.shutdown().await;
        // No values are sent, so closure is the only possible notification.
        let _ = self.control.reconnect_done.clone().changed().await;
    }

    /// An adapter or final RETAIN failure is separate from the reason
    /// a program stopped. Read after `wait_for_teardown`. No reported
    /// problem does not establish physical delivery.
    pub fn teardown_error(&self) -> Option<String> {
        self.state.shutdown_errors.message()
    }

    /// Frames skipped before broadcast because the publisher could not
    /// obtain a buffer or reserve the formatting worker.
    pub fn snapshot_dropped(&self) -> u64 {
        self.state.snapshot_dropped.load(Ordering::Relaxed)
    }

    /// Broadcast slots sized for this run's variable and text layout.
    pub fn snapshot_capacity(&self) -> usize {
        self.state.snapshot_capacity
    }

    /// Subscribe to the sampled VarSnapshot stream (up to 10 Hz).
    pub fn subscribe(&self) -> SnapshotReceiver {
        self.state.snapshot_tx.subscribe()
    }

    /// Resolve a variable against this run only. The scan still validates
    /// its access, final representation and governance when applying a write.
    pub fn variable_type(&self, name: &str) -> Result<Scalar, RuntimeWriteError> {
        let (unit, slot) = self
            .state
            .bindings
            .lookup(name)?
            .ok_or_else(|| RuntimeWriteError::UnknownVariable(name.into()))?;
        self.state.meta[unit]
            .var(slot)
            .and_then(|v| v.scalar)
            .ok_or_else(|| {
                RuntimeWriteError::InvalidTarget(format!("'{name}' has no scalar representation"))
            })
    }

    /// Poke a variable while the program is running. Used by debug agents
    /// to force a state (toggle a setpoint, simulate an event flag, etc.).
    ///
    /// The write is applied between scan rounds, so it's seen by the next
    /// cycle's logic. Returns the value that was written; an error if the
    /// name doesn't resolve to a known variable or the VM traps.
    ///
    /// Bare names must be unique. A case-insensitive `instance.variable`
    /// always selects a single instance.
    pub async fn write_variable(
        &self,
        name: &str,
        value: impl Into<DebugValue>,
    ) -> Result<WriteOutcome, RuntimeWriteError> {
        self.queue_write(name, value.into(), None)?.await
    }

    /// The scan owns both halves of the pulse as soon as it applies the write.
    pub(crate) async fn write_pulse(
        &self,
        name: &str,
        value: impl Into<DebugValue>,
        pulse_ms: u32,
    ) -> Result<WriteOutcome, RuntimeWriteError> {
        self.queue_write(name, value, Some(pulse_ms))?.await
    }

    /// Resolve on the scan thread, then await the mailbox OUTSIDE that thread.
    pub async fn sdo_upload(
        &self,
        device: &str,
        address: iocore::sdo::SdoAddress,
    ) -> Result<iocore::sdo::SdoValue, iocore::sdo::SdoError> {
        use iocore::sdo::SdoError;
        let (ack, rx) = tokio::sync::oneshot::channel();
        self.queue_command(RuntimeCommand::SdoHandle {
            name: device.into(),
            ack,
        })
        .map_err(|error| match error {
            RuntimeWriteError::Busy => SdoError::Busy,
            _ => SdoError::Unavailable("program stopped".into()),
        })?;
        let handle = tokio::time::timeout(Duration::from_secs(1), rx)
            .await
            .map_err(|_| SdoError::Timeout)?
            .map_err(|_| SdoError::Unavailable("program stopped".into()))??;
        handle.upload(address).await
    }

    fn queue_command(&self, command: RuntimeCommand) -> Result<(), RuntimeWriteError> {
        use tokio::sync::mpsc::error::TrySendError;
        self.control
            .cmd_tx
            .try_send(command)
            .map_err(|error| match error {
                TrySendError::Full(_) => RuntimeWriteError::Busy,
                TrySendError::Closed(_) => RuntimeWriteError::Disconnected,
            })?;
        self.control.wake.notify();
        Ok(())
    }

    /// Send the write command now; the returned future waits for its ack.
    pub(super) fn queue_write(
        &self,
        name: &str,
        value: impl Into<DebugValue>,
        pulse_ms: Option<u32>,
    ) -> Result<
        impl std::future::Future<Output = Result<WriteOutcome, RuntimeWriteError>> + Send + 'static,
        RuntimeWriteError,
    > {
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        self.queue_command(RuntimeCommand::WriteVariable {
            name: name.to_string(),
            value: value.into(),
            pulse_ms,
            ack: ack_tx,
        })?;
        Ok(async move { ack_rx.await.unwrap_or(Err(RuntimeWriteError::Disconnected)) })
    }

    /// Pin a variable to a fixed value. Until `unforce_variable` is
    /// called with the same name, the scan loop will write `value`
    /// after input sampling and before the program runs. ST assignments
    /// can still overwrite the forced value during each scan. Names resolve
    /// exactly as for a one-shot write.
    pub async fn force_variable(
        &self,
        name: &str,
        value: impl Into<DebugValue>,
    ) -> Result<DebugValue, RuntimeWriteError> {
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        self.queue_command(RuntimeCommand::ForceVariable {
            name: name.to_string(),
            value: value.into(),
            ack: ack_tx,
        })?;
        ack_rx.await.map_err(|_| RuntimeWriteError::Disconnected)?
    }

    /// Inject a measured delay per tick. All units due on that tick
    /// observe the same stall, regardless of how many were dispatched.
    /// For isolated validation only. A real watchdog trip inhibits output.
    pub async fn inject_scan_stall(
        &self,
        stall_ms: u64,
        scans: u32,
    ) -> Result<(), RuntimeWriteError> {
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        self.queue_command(RuntimeCommand::InjectScanStall {
            stall_ms,
            scans,
            ack: ack_tx,
        })?;
        ack_rx.await.map_err(|_| RuntimeWriteError::Disconnected)
    }

    /// Release a forced variable. The variable resumes program-driven
    /// behaviour next scan. No-op if the variable wasn't forced.
    pub async fn unforce_variable(&self, name: &str) -> Result<(), RuntimeWriteError> {
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        self.queue_command(RuntimeCommand::UnforceVariable {
            name: name.to_string(),
            ack: ack_tx,
        })?;
        ack_rx.await.map_err(|_| RuntimeWriteError::Disconnected)?
    }

    /// One immutable ordered view, captured without a scan round trip.
    pub fn force_snapshot(&self) -> ForceSnapshot {
        self.state.forces.read()
    }

    pub fn forces(&self) -> Vec<(String, DebugValue)> {
        self.force_snapshot()
            .iter()
            .map(|e| (e.name.clone(), e.value))
            .collect()
    }

    /// Read the current execution mode (Running / Paused / Step{N}).
    pub fn mode(&self) -> RuntimeMode {
        self.state.mode.load()
    }

    /// Halt the scan loop. The current round finishes first; subsequent
    /// rounds are skipped until `resume` or `step` is called. The program
    /// stops advancing and no new outputs are pushed, but adapters keep
    /// sending what they were last given — see [`RuntimeMode::Paused`]; this
    /// is a debug stop, not a way to de-energise.
    pub fn pause(&self) {
        self.state.mode.store(RuntimeMode::Paused);
        self.control.wake.notify();
    }

    /// Resume normal continuous scanning. No-op if already running.
    pub fn resume(&self) {
        self.state.mode.store(RuntimeMode::Running);
        self.control.wake.notify();
    }

    /// Run `cycles` scan rounds then auto-pause. Calling `step` while
    /// in Step mode resets the remaining count.
    pub fn step(&self, cycles: u32) {
        self.state.mode.store(if cycles == 0 {
            RuntimeMode::Paused
        } else {
            RuntimeMode::Step { remaining: cycles }
        });
        self.control.wake.notify();
    }

    /// Snapshot of per-device connect reports (connected/failed + EtherCAT
    /// topology). Empty until the initial connect pass completes.
    pub fn device_reports(&self) -> Vec<DeviceReport> {
        self.state
            .device_reports
            .lock()
            .map(|r| r.clone())
            .unwrap_or_default()
    }

    /// Live per-device transport health (see [`DeviceHealth`]). Empty until
    /// the initial connect pass completes. A device that failed to connect
    /// is unhealthy until a successful retry. A connected device reflects its
    /// adapter's [`IoDevice::is_healthy`] as of the last scan round.
    pub fn device_health(&self) -> Vec<DeviceHealth> {
        self.state
            .device_health
            .lock()
            .map(|h| h.clone())
            .unwrap_or_default()
            .as_ref()
            .clone()
    }

    /// The fastest task interval in ms — the cadence at which `scan_count`
    /// can advance. See the field docs for why a client needs it.
    pub fn scan_period_ms(&self) -> u32 {
        self.state.scan_period_ms
    }

    /// Scan deadlines missed since start, summed over units. Climbing between
    /// two reads means the runtime is missing them now.
    pub fn scan_overruns(&self) -> u64 {
        self.state.scan_overruns.load(Ordering::Relaxed)
    }

    /// Longest overrun streak any unit is currently on; 0 when every unit made
    /// its last deadline. Reaching [`WATCHDOG_OVERRUN_THRESHOLD`] trips.
    pub fn consecutive_scan_overruns(&self) -> u32 {
        self.state.consecutive_scan_overruns.load(Ordering::Relaxed)
    }

    pub fn timer_status(&self) -> Option<TimerStatus> {
        let last = self.state.last_start_delay_us.load(Ordering::Acquire);
        (last != u64::MAX).then(|| TimerStatus {
            watchdog: self.state.watchdog_window.get().cloned(),
            last_start_delay_us: last,
            max_start_delay_us: self.state.max_start_delay_us.load(Ordering::Relaxed),
            late_starts: self.state.late_starts.load(Ordering::Relaxed),
            linux_rt_priority: match self.state.linux_rt_priority.load(Ordering::Relaxed) {
                0 => None,
                priority => Some(priority),
            },
            macos_precedence: match self.state.macos_precedence.load(Ordering::Relaxed) {
                0 => None,
                importance => Some(importance),
            },
            macos_budget_us: match self.state.macos_budget_us.load(Ordering::Relaxed) {
                0 => None,
                budget => Some(budget),
            },
        })
    }

    /// Execution duration of the most recent completed scan tick, in µs.
    pub fn last_scan_us(&self) -> u64 {
        self.state.last_scan_us.load(Ordering::Acquire)
    }

    /// Peak observed scan tick duration since program start, in µs.
    pub fn max_scan_us(&self) -> u64 {
        self.state.max_scan_us.load(Ordering::Relaxed)
    }

    /// `true` once the outputs are latched off, whatever latched them: the
    /// scan watchdog, an execution-budget trap, or [`Self::latch_outputs_off`].
    /// [`Self::latch_reason`] says which.
    pub fn watchdog_tripped(&self) -> bool {
        self.state.watchdog_tripped.load(Ordering::Acquire)
    }

    /// Why the outputs are latched off; `None` while they are not. The first
    /// reason stands.
    pub fn latch_reason(&self) -> Option<String> {
        self.state.latch_reason.lock().ok().and_then(|r| r.clone())
    }

    /// Adapter safe-value results, or `None` before any attempt. Pending
    /// calls and failures are visible independently of the software inhibit.
    pub fn failsafe_status(&self) -> Option<FailsafeStatus> {
        self.state.failsafe_status.snapshot()
    }

    /// Inhibit ordinary output writes until a program restart, and request
    /// each adapter's configured safe values. Failures return an error while
    /// leaving the inhibit and first reason intact. Calling again explicitly
    /// retries only unconfirmed adapters. `Ok(true)` means newly inhibited;
    /// `Ok(false)` means already inhibited and all attempts acknowledged.
    /// Adapter acknowledgement does not prove wire or physical state.
    pub async fn latch_outputs_off(
        &self,
        reason: impl Into<String>,
    ) -> Result<bool, OutputLatchError> {
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        self.control
            .latch_tx
            .send(LatchRequest {
                reason: reason.into(),
                ack: ack_tx,
            })
            .await
            .map_err(|_| OutputLatchError::Disconnected)?;
        self.control.wake.notify();
        ack_rx.await.map_err(|_| OutputLatchError::Disconnected)?
    }

    /// Why the scan loop died, if it died: `Some(message)` after a VM trap,
    /// a VM that failed to start, a scan-thread panic, or any other end of
    /// the scan thread nobody requested; `None` while running or after a
    /// requested stop.
    /// Callers watching the snapshot stream use this at stream close to
    /// tell fault from stop.
    pub fn fault(&self) -> Option<String> {
        self.control.fault.borrow().clone()
    }

    /// Available with the fault notification, including a first-scan trap.
    pub fn fault_trace(&self) -> Option<Arc<FaultTrace>> {
        self.state.fault_trace.get().cloned()
    }

    /// Watch half of [`ProgramHandle::fault`], for callers that must be
    /// WOKEN on fault (the server's snapshot forwarder): `changed()`
    /// fires when the fault is written, and errors when the scan thread
    /// exits cleanly (sender dropped) — both are "stop watching" edges.
    pub fn fault_watch(&self) -> tokio::sync::watch::Receiver<Option<String>> {
        self.control.fault.clone()
    }

    /// True when `other` is a clone of this same spawned run — not merely a
    /// handle to an identically-shaped one. The server's stream forwarder
    /// uses this to release the program slot only if the slot still holds
    /// the run it was watching (a newer run may have replaced it).
    pub fn same_run(&self, other: &ProgramHandle) -> bool {
        Arc::ptr_eq(&self.control, &other.control)
    }
}

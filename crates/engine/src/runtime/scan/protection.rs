//! The scan is the only writer of the output latch. Adapter acknowledgements
//! are independent and may arrive on a later tick.
use super::*;

impl Scan<'_> {
    pub(super) fn latched(&self) -> bool {
        self.task.state.watchdog_tripped.load(Ordering::Relaxed)
    }

    pub(super) fn inhibit(&mut self, why: String) {
        if self.latched() {
            return;
        }
        let state = self.task.state;
        let status = &state.failsafe_status;
        status.begin(self.devices.iter().map(|dev| dev.name()));
        note_latch_reason(&state.latch_reason, why.clone());
        state.watchdog_tripped.store(true, Ordering::Release);
        self.jobs.start(self.devices, status, |_, _| true);
        tracing::error!(reason=%why, watchdog=?state.watchdog_window.get(), "ordinary outputs inhibited until restart");
    }

    pub(super) fn cycle_fault(&mut self, why: &str) {
        if !self.latched() {
            self.inhibit(format!("cycle handoff fault: {why}"));
        }
    }

    pub(super) async fn service_devices(&mut self) {
        let state = self.task.state;
        let status = &state.failsafe_status;
        if state.retain.must_inhibit() && !self.latched() {
            self.inhibit("RETAIN persistence loss budget exceeded".into());
        }
        self.jobs.collect_ready(self.devices, status).await;
        if self.latch_ack.is_some() && !status.pending() {
            if let Some((newly, ack)) = self.latch_ack.take() {
                status.acknowledge(ack, newly);
            }
        }

        let connected = self.devices.len();
        for device in self.task.reconnect.take_devices() {
            self.io.attach(device.as_ref(), self.devices.len());
            self.devices.push(device);
        }
        // Fence the whole group before dispatching any late attempts.
        if self.devices.len() > connected && self.latched() {
            self.jobs.start(self.devices, status, |i, _| i >= connected);
        }
        self.io.refresh(self.devices, state);

        if self.latch_ack.is_some() {
            return;
        }
        let Some(LatchRequest { reason, ack }) = receive_ready(&mut self.task.latch_rx) else {
            return;
        };
        let newly = !self.latched();
        if newly {
            self.inhibit(reason);
        } else {
            // Do not retry a peer whose first request is still in flight.
            let unconfirmed = status.retry_names();
            self.jobs
                .start(self.devices, status, |_, name| unconfirmed.contains(name));
        }
        if status.pending() {
            self.latch_ack = Some((newly, ack));
        } else {
            status.acknowledge(ack, newly);
        }
    }

    /// Cancel a wait in bounded slices. Returning false skips this tick.
    pub(super) async fn wait_cycle(&mut self, index: usize) -> bool {
        let budget = self
            .task
            .expected_cycle
            .unwrap_or_default()
            .saturating_mul(2)
            .max(Duration::from_millis(100));
        let deadline = Instant::now() + budget;
        let reason = loop {
            let slice = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(100));
            let result = tokio::time::timeout(slice, self.devices[index].begin_cycle()).await;
            if self.stop_requested() {
                return false;
            }
            match result {
                Ok(Ok(())) => return true,
                Ok(Err(error)) => break format!("cycle wait failed: {error}"),
                Err(_) if Instant::now() >= deadline => break "cycle clock wait timed out".into(),
                Err(_) => continue,
            }
        };
        self.cycle_fault(&reason);
        false
    }
}

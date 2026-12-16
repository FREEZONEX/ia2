// Each in-flight safe-value attempt owns its adapter. The scan keeps the
// slot and last cycle diagnostics, but cannot read or write that adapter
// until its owner returns it. Teardown joins the owners before reuse.

use super::{
    delivery::attempt_device_failsafe, isolate_device_call, ChannelValue, DeviceFailsafeError,
    IoDevice, SharedFailsafeStatus,
};
use iocore::{cycle::CycleStatus, IoError};
use std::time::Duration;
use tokio::{runtime::Handle, sync::oneshot, task::JoinHandle};

pub(super) struct FailsafeJobs {
    io: Handle,
    jobs: Vec<Owner>,
    active: Vec<bool>,
}

const FINAL_ATTEMPT: Duration = Duration::from_secs(3);
const CLOSE_WARNING: Duration = Duration::from_secs(3);

/// The adapter stays in one task until that task explicitly hands it back.
/// A shutdown deadline can end an unresponsive attempt. It must not drop
/// the adapter or skip its shutdown hook.
struct Owner {
    index: usize,
    cancel: oneshot::Sender<()>,
    task: JoinHandle<(Box<dyn IoDevice>, bool)>,
}

impl Owner {
    async fn collect(
        mut self,
        name: &str,
        status: &SharedFailsafeStatus,
    ) -> Option<(Box<dyn IoDevice>, bool)> {
        let outcome = if self.task.is_finished() {
            self.task.await
        } else {
            match tokio::time::timeout(FINAL_ATTEMPT, &mut self.task).await {
                Ok(result) => result,
                Err(_) => {
                    let _ = self.cancel.send(());
                    self.task.await
                }
            }
        };
        match outcome {
            Ok((device, finished)) => {
                if !finished {
                    unconfirmed(
                        status,
                        name,
                        "safe-value attempt timed out during shutdown".into(),
                    );
                }
                Some((device, finished))
            }
            Err(error) => {
                unconfirmed(status, name, format!("failsafe owner failed: {error}"));
                None
            }
        }
    }
}

fn unconfirmed(status: &SharedFailsafeStatus, name: &str, error: String) {
    tracing::error!(device = name, %error, "safe-value delivery unconfirmed");
    status.record(
        name,
        Some(DeviceFailsafeError {
            device: name.into(),
            error,
        }),
    );
}

impl FailsafeJobs {
    pub(super) fn new(io: Handle) -> Self {
        Self {
            io,
            jobs: Vec::new(),
            active: Vec::new(),
        }
    }

    pub(super) fn start(
        &mut self,
        devices: &mut [Box<dyn IoDevice>],
        status: &SharedFailsafeStatus,
        selected: impl Fn(usize, &str) -> bool,
    ) {
        self.active.resize(devices.len(), false);
        let targets: Vec<_> = devices
            .iter()
            .enumerate()
            .filter(|(index, dev)| !self.active[*index] && selected(*index, dev.name()))
            .map(|(index, _)| index)
            .collect();
        status.begin(targets.iter().map(|&index| devices[index].name()));
        // Fence every selected transport before dispatching waits.
        for &index in &targets {
            let dev = &mut devices[index];
            if let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                dev.inhibit_outputs();
            })) {
                let error = super::panic_message(panic.as_ref());
                tracing::error!(device = %dev.name(), %error, "adapter output inhibit panicked");
            }
        }
        for index in targets {
            let dev = &mut devices[index];
            let placeholder = Box::new(UnavailableDevice {
                name: dev.name().into(),
                cycle: std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    dev.cycle_status()
                }))
                .ok()
                .flatten(),
            });
            let mut device = std::mem::replace(dev, placeholder);
            let status = status.clone();
            // The adapter executor already exists before the first connect.
            // Watchdog service must never depend on admission of a new thread.
            let (cancel, withdrawn) = oneshot::channel();
            let task = self.io.spawn(async move {
                let finished = tokio::select! {
                    biased;
                    _ = attempt_device_failsafe(device.as_mut(), &status) => true,
                    _ = withdrawn => false,
                };
                (device, finished)
            });
            self.active[index] = true;
            self.jobs.push(Owner {
                index,
                cancel,
                task,
            });
        }
    }

    pub(super) async fn collect_ready(
        &mut self,
        devices: &mut [Box<dyn IoDevice>],
        status: &SharedFailsafeStatus,
    ) {
        let mut i = 0;
        while i < self.jobs.len() {
            if self.jobs[i].task.is_finished() {
                let job = self.jobs.swap_remove(i);
                let index = job.index;
                self.active[index] = false;
                if let Some((device, _)) = job.collect(devices[index].name(), status).await {
                    devices[index] = device;
                }
            } else {
                i += 1;
            }
        }
    }

    /// Each device reaches its final safe attempt and shutdown as soon as
    /// its own owner is available. A queued reconnect gets fenced and driven
    /// safe even when an unrelated adapter's previous attempt is still stuck.
    pub(super) async fn shutdown(
        &mut self,
        devices: &mut [Box<dyn IoDevice>],
        status: &SharedFailsafeStatus,
    ) -> Vec<String> {
        if devices.is_empty() {
            return Vec::new();
        }
        let previous_jobs = self.jobs.len();
        self.start(devices, status, |_, _| true);
        let closes = self.jobs.drain(..).enumerate().map(|(position, owner)| {
            let index = owner.index;
            let name = devices[index].name().to_owned();
            let status = status.clone();
            let task = self.io.spawn(async move {
                let Some((mut device, finished)) = owner.collect(&name, &status).await else {
                    return Err("owner unavailable".into());
                };
                // A watchdog operation already in flight on entry still owes
                // one final pass. Do not duplicate an interrupted transfer.
                if position < previous_jobs && finished {
                    status.begin([name.as_str()]);
                    let result = tokio::time::timeout(
                        FINAL_ATTEMPT,
                        attempt_device_failsafe(device.as_mut(), &status),
                    )
                    .await;
                    if result.is_err() {
                        unconfirmed(&status, &name, "final safe-value pass timed out".into());
                    }
                }
                // Allow the adapter a flush opportunity. This is not a
                // confirmation that anything reached a physical output.
                tokio::time::sleep(Duration::from_millis(50)).await;
                close_device(device.as_mut()).await
            });
            async move { (index, task.await) }
        });
        futures_util::future::join_all(closes)
            .await
            .into_iter()
            .filter_map(|(index, result)| {
                let error = match result {
                    Ok(Ok(())) => return None,
                    Ok(Err(error)) => error,
                    Err(error) => {
                        tracing::error!(%error, "device shutdown owner failed");
                        error.to_string()
                    }
                };
                Some(format!("{} ({error})", devices[index].name()))
            })
            .collect()
    }
}

/// A timeout can stop a process from waiting but cannot release a transport
/// to a replacement. Keep polling the original close through a late join.
pub(super) async fn close_device(device: &mut dyn IoDevice) -> Result<(), String> {
    let name = device.name().to_owned();
    let close = isolate_device_call(device.shutdown());
    tokio::pin!(close);
    let result = match tokio::time::timeout(CLOSE_WARNING, &mut close).await {
        Ok(result) => result,
        Err(_) => {
            tracing::warn!(device = %name, "adapter still closing, waiting for ownership release");
            close.await
        }
    };
    match result {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => {
            tracing::warn!(device = %name, %error, "device shutdown failed");
            Err(error.to_string())
        }
        Err(panic) => {
            tracing::error!(device = %name, %panic, "device shutdown panicked");
            Err(format!("adapter panicked: {panic}"))
        }
    }
}

struct UnavailableDevice {
    name: String,
    cycle: Option<CycleStatus>,
}

#[async_trait::async_trait]
impl IoDevice for UnavailableDevice {
    fn name(&self) -> &str {
        &self.name
    }

    fn cycle_status(&self) -> Option<CycleStatus> {
        self.cycle.clone()
    }

    fn is_healthy(&self) -> bool {
        false
    }

    async fn read_channel(&mut self, _: &str) -> Result<ChannelValue, IoError> {
        Err(IoError::Transport(
            "adapter unavailable during failsafe".into(),
        ))
    }

    async fn write_channel(&mut self, _: &str, _: ChannelValue) -> Result<(), IoError> {
        Err(IoError::Transport(
            "adapter unavailable during failsafe".into(),
        ))
    }

    async fn enter_failsafe(&mut self) -> Result<(), IoError> {
        Err(IoError::Transport(
            "failsafe adapter owner unavailable".into(),
        ))
    }

    async fn shutdown(&mut self) -> Result<(), IoError> {
        Err(IoError::Transport(
            "failsafe adapter owner unavailable".into(),
        ))
    }
}

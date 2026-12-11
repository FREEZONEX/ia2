// Each in-flight safe-value attempt owns its adapter. The scan keeps the
// slot and last cycle diagnostics, but cannot read or write that adapter
// until its owner returns it. Teardown joins the owners before reuse.

use super::{
    attempt_device_failsafe, begin_failsafe_attempts, isolate_device_call, record_failsafe_result,
    ChannelValue, DeviceFailsafeError, IoDevice, SharedFailsafeStatus,
};
use iocore::{cycle::CycleStatus, IoError};
use std::time::Duration;
use tokio::{runtime::Handle, task::JoinHandle};

pub(super) struct FailsafeJobs {
    io: Handle,
    jobs: Vec<(usize, JoinHandle<Box<dyn IoDevice>>)>,
}

/// Hard cap per adapter for failsafe completion during final runtime shutdown.
/// Fits comfortably inside `BRIDGE_DRAIN_TIMEOUT` (7 s) together with bounded
/// teardown so a wedged driver can never hang process exit past `TimeoutStopSec`.
const SHUTDOWN_FAILSAFE_TIMEOUT: Duration = Duration::from_secs(3);
const SHUTDOWN_CLOSE_TIMEOUT: Duration = Duration::from_secs(3);

impl FailsafeJobs {
    pub(super) fn new(io: Handle) -> Self {
        Self {
            io,
            jobs: Vec::new(),
        }
    }

    pub(super) fn start(
        &mut self,
        devices: &mut [Box<dyn IoDevice>],
        status: &SharedFailsafeStatus,
        selected: impl Fn(usize, &str) -> bool,
    ) {
        let targets: Vec<_> = devices
            .iter()
            .enumerate()
            .filter(|(index, dev)| {
                selected(*index, dev.name()) && !self.jobs.iter().any(|(active, _)| active == index)
            })
            .map(|(index, _)| index)
            .collect();
        begin_failsafe_attempts(status, targets.iter().map(|&index| devices[index].name()));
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
            let runtime = self.io.clone();
            // Poll independent adapters on separate blocking workers.
            // Even a synchronous driver section cannot park another
            // adapter's attempt or the scan's observation path.
            let job = spawn_blocking_on_io(&self.io, move || {
                runtime
                    .block_on(attempt_device_failsafe(device.as_mut(), &status))
                    .ok();
                device
            });
            self.jobs.push((index, job));
        }
    }

    pub(super) async fn collect_ready(
        &mut self,
        devices: &mut [Box<dyn IoDevice>],
        status: &SharedFailsafeStatus,
    ) {
        let mut i = 0;
        while i < self.jobs.len() {
            if self.jobs[i].1.is_finished() {
                let (index, job) = self.jobs.swap_remove(i);
                if let Some(device) = join_owner(job, devices[index].name(), status).await {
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
    ) -> usize {
        let previous_jobs = self.jobs.len();
        self.start(devices, status, |_, _| true);
        let jobs = std::mem::take(&mut self.jobs);
        let io = &self.io;
        let closes = jobs
            .into_iter()
            .enumerate()
            .map(|(position, (index, job))| {
                let name = devices[index].name().to_owned();
                async move {
                    let Some(mut device) = (match tokio::time::timeout(
                        SHUTDOWN_FAILSAFE_TIMEOUT,
                        join_owner(job, &name, status),
                    )
                    .await
                    {
                        Ok(dev) => dev,
                        Err(_) => {
                            record_failsafe_result(
                                status,
                                &name,
                                Some(DeviceFailsafeError {
                                    device: name.clone(),
                                    error: format!(
                                        "safe-value attempt timed out after {}s during shutdown",
                                        SHUTDOWN_FAILSAFE_TIMEOUT.as_secs()
                                    ),
                                }),
                            );
                            tracing::error!(
                                device = %name,
                                timeout_s = SHUTDOWN_FAILSAFE_TIMEOUT.as_secs(),
                                "failsafe owner timed out during shutdown"
                            );
                            None
                        }
                    }) else {
                        return true;
                    };
                    let runtime = io.clone();
                    let status_for_worker = status.clone();
                    let extra_budget = if position < previous_jobs {
                        SHUTDOWN_FAILSAFE_TIMEOUT
                    } else {
                        Duration::ZERO
                    };
                    let outer_budget =
                        extra_budget + SHUTDOWN_CLOSE_TIMEOUT + Duration::from_millis(500);
                    let worker = spawn_blocking_on_io(io, move || {
                        runtime.block_on(async move {
                            // start appended a final pass for every ready slot.
                            // A previous owner still owes that pass after returning.
                            if position < previous_jobs {
                                begin_failsafe_attempts(&status_for_worker, [device.name()]);
                                if tokio::time::timeout(
                                    SHUTDOWN_FAILSAFE_TIMEOUT,
                                    attempt_device_failsafe(device.as_mut(), &status_for_worker),
                                )
                                .await
                                .is_err()
                                {
                                    let dev_name = device.name().to_owned();
                                    record_failsafe_result(
                                        &status_for_worker,
                                        &dev_name,
                                        Some(DeviceFailsafeError {
                                            device: dev_name.clone(),
                                            error: format!(
                                                "final safe-value pass timed out after {}s",
                                                SHUTDOWN_FAILSAFE_TIMEOUT.as_secs()
                                            ),
                                        }),
                                    );
                                    tracing::error!(
                                        device = %dev_name,
                                        "final safe-value pass timed out during shutdown"
                                    );
                                }
                            }
                            // Give the adapter worker a flush opportunity. This
                            // delay does not establish transmission or safety.
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            // Bound adapter teardown so a wedged driver cannot
                            // hang process exit past the service drain deadline.
                            match tokio::time::timeout(
                                SHUTDOWN_CLOSE_TIMEOUT,
                                isolate_device_call(device.shutdown()),
                            )
                            .await
                            {
                                Ok(res) => res,
                                Err(_) => Ok(Err(IoError::Transport(format!(
                                    "device shutdown timed out after {}s",
                                    SHUTDOWN_CLOSE_TIMEOUT.as_secs()
                                )))),
                            }
                        })
                    });
                    match tokio::time::timeout(outer_budget, worker).await {
                        Ok(Ok(Ok(Ok(())))) => false,
                        Ok(Ok(Ok(Err(error)))) => {
                            tracing::warn!(device = %name, %error, "device shutdown failed");
                            true
                        }
                        Ok(Ok(Err(panic))) => {
                            tracing::error!(device = %name, %panic, "device shutdown panicked");
                            true
                        }
                        Ok(Err(error)) => {
                            tracing::error!(device = %name, %error, "device shutdown owner failed");
                            true
                        }
                        Err(_) => {
                            tracing::error!(
                                device = %name,
                                timeout_s = outer_budget.as_secs(),
                                "device shutdown blocking worker timed out"
                            );
                            true
                        }
                    }
                }
            });
        futures_util::future::join_all(closes)
            .await
            .into_iter()
            .filter(|failed| *failed)
            .count()
    }
}

fn spawn_blocking_on_io<T: Send + 'static>(
    io: &Handle,
    operation: impl FnOnce() -> T + Send + 'static,
) -> JoinHandle<T> {
    // Tokio may create a native thread at spawn_blocking's call site. Dispatch
    // from the ordinary I/O worker so it cannot inherit the scan's SCHED_RR.
    io.spawn(async move {
        tokio::task::spawn_blocking(operation)
            .await
            .expect("I/O blocking worker failed")
    })
}

async fn join_owner(
    job: JoinHandle<Box<dyn IoDevice>>,
    name: &str,
    status: &SharedFailsafeStatus,
) -> Option<Box<dyn IoDevice>> {
    match job.await {
        Ok(device) => Some(device),
        Err(error) => {
            record_failsafe_result(
                status,
                name,
                Some(DeviceFailsafeError {
                    device: name.into(),
                    error: format!("failsafe owner failed: {error}"),
                }),
            );
            tracing::error!(device = %name, %error, "failsafe owner failed");
            None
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

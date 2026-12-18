//! Runtime drivers owned by a single scan session.
use super::{acquire_devices, Acquisition, DeviceSource, FailsafeJobs, ScanClock, ScanWake};
use std::{sync::atomic::AtomicBool, time::Duration};
use tokio::{
    runtime::{Builder, Handle, Runtime},
    sync::oneshot,
};

// Both executors exist before we own a device. Only projects with
// adapters need a separate I/O worker. Checkpoints have their own
// bounded worker and never share an executor with adapter cleanup.
pub(super) struct Runtimes {
    scan: Option<Runtime>,
    io: Option<DeviceWorker>,
}

impl Runtimes {
    pub(super) fn new(source: &DeviceSource, _clock: ScanClock) -> Result<Self, String> {
        let mut builder = Builder::new_current_thread();
        #[cfg(test)]
        builder.start_paused(!_clock.is_system());
        let has_devices = !matches!(source, DeviceSource::Specs(specs) if specs.is_empty());
        if has_devices {
            builder.enable_io();
        }
        let scan = builder
            .enable_time()
            .build()
            .map_err(|e| format!("failed to create scan runtime: {e}"))?;
        let io = has_devices
            .then(|| DeviceWorker::start(source))
            .transpose()?;
        Ok(Self {
            scan: Some(scan),
            io,
        })
    }

    pub(super) fn scan(&self) -> &Runtime {
        self.scan.as_ref().expect("scan runtime exists until drop")
    }

    pub(super) fn acquire(
        &self,
        source: DeviceSource,
        stop: &AtomicBool,
        wake: &ScanWake,
    ) -> (Acquisition, FailsafeJobs) {
        let Some(worker) = &self.io else {
            // The only source admitted without a worker is an empty manifest.
            return (
                Acquisition::default(),
                FailsafeJobs::new(self.scan().handle().clone()),
            );
        };
        // Handle::block_on polls the connect future here. The worker's
        // Runtime::block_on drives the I/O, timers and spawned pollers
        // throughout acquisition, scanning and the last device close.
        let field = worker.handle.block_on(acquire_devices(source, stop, wake));
        (field, FailsafeJobs::new(worker.handle.clone()))
    }
}

impl Drop for Runtimes {
    fn drop(&mut self) {
        if let Some(scan) = self.scan.take() {
            scan.shutdown_timeout(Duration::from_millis(200));
        }
    }
}

// Initial adapters and adapters acquired during background recovery
// can have different driver threads. Configure only the owners of Modbus links.
#[cfg(windows)]
pub(super) fn has_modbus(specs: &[super::DeviceSpec]) -> bool {
    specs
        .iter()
        .any(|d| matches!(d.config, project::ProtocolConfig::Modbus(_)))
}

#[cfg(windows)]
pub(super) fn configure_io_thread() {
    match iocore::realtime::configure_modbus_priority() {
        Ok(Some(priority)) => {
            tracing::info!(priority, "verified Windows device I/O thread priority")
        }
        Ok(None) => {}
        Err(error) => tracing::warn!(%error, "could not verify Windows device I/O thread priority"),
    }
}

/// Admit the OS thread explicitly. A multi-thread Tokio runtime launches
/// its first worker through the blocking pool, which can panic if the OS
/// refuses that thread. A failed admission must never open a device.
struct DeviceWorker {
    handle: Handle,
    keep_alive: Option<oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl DeviceWorker {
    fn start(_source: &DeviceSource) -> Result<Self, String> {
        #[cfg(windows)]
        let modbus = matches!(_source, DeviceSource::Specs(specs) if has_modbus(specs));
        let runtime = Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("cannot create device I/O runtime: {e}"))?;
        let handle = runtime.handle().clone();
        let (sender, done) = oneshot::channel();
        let thread = std::thread::Builder::new()
            .name("ia2-io".into())
            .spawn(move || {
                #[cfg(windows)]
                if modbus {
                    configure_io_thread();
                }
                let _ = runtime.block_on(done);
                runtime.shutdown_timeout(Duration::from_millis(200));
            })
            .map_err(|e| format!("cannot start device I/O thread: {e}"))?;
        Ok(Self {
            handle,
            keep_alive: Some(sender),
            thread: Some(thread),
        })
    }
}

impl Drop for DeviceWorker {
    fn drop(&mut self) {
        self.keep_alive.take();
        if let Some(thread) = self.thread.take() {
            if thread.join().is_err() {
                tracing::error!("device I/O executor panicked");
            }
        }
    }
}

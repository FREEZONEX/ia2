//! In-memory EtherCAT. A synchronized bus produces whole frames, a
//! free-running gear bus ticks ideal followers, and plain PDO echo
//! needs no background worker. All use the same channel model.

mod model;

use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use iocore::axis_capture::{AxisCapture, SlaveIdentity};
use iocore::{ChannelValue, IoDevice, IoError};
use parking_lot::Mutex;
use project::EthercatConfig;

use self::model::{Image, Model};
use crate::axis_capture::{Recorder, Reply};
use crate::cycle::{Gate, Ticket};
use crate::SlaveDiscovery;

pub struct SimEthercat {
    name: String,
    model: Arc<Mutex<Model>>,
    discovered: Vec<SlaveDiscovery>,
    capture: Option<Arc<Recorder>>,
    cycle: Option<Arc<Gate<Image>>>,
    staged: Option<(Ticket, Image)>,
    worker: Option<Worker>,
    closed: bool,
}

/// Closing the only sender interrupts even a multi-minute cycle wait.
/// Keep the handle until join, including if shutdown is cancelled.
struct Worker {
    stop: Option<Stop>,
    handle: JoinHandle<()>,
}

#[cfg(not(windows))]
type Stop = mpsc::Sender<()>;

#[cfg(windows)]
struct Stop(mpsc::Sender<()>, iocore::realtime::TimerWake);

#[cfg(windows)]
impl Drop for Stop {
    fn drop(&mut self) {
        // Publish before waking so a receiver cannot miss the stop
        // between leaving the timer wait and checking its channel.
        let _ = self.0.send(());
        let _ = self.1.wake();
    }
}

struct CycleWait {
    stop: mpsc::Receiver<()>,
    #[cfg(windows)]
    timer: iocore::realtime::DeadlineTimer,
}

impl CycleWait {
    fn stopping(&mut self, deadline: Instant) -> bool {
        // Windows recv_timeout alone can stretch a 2 ms gear cycle to a
        // whole system tick. Share the interruptible scan timer instead.
        #[cfg(windows)]
        if let Err(error) = self.timer.wait(deadline) {
            tracing::error!(%error, "simulated EtherCAT cycle timer failed");
            return true;
        }
        !matches!(
            self.stop
                .recv_timeout(deadline.saturating_duration_since(Instant::now())),
            Err(mpsc::RecvTimeoutError::Timeout)
        )
    }
}

impl Worker {
    fn start(
        name: &'static str,
        run: impl FnOnce(CycleWait) + Send + 'static,
    ) -> Result<Self, IoError> {
        let (stop, receiver) = mpsc::channel();
        #[cfg(windows)]
        let (timer, wake) = iocore::realtime::DeadlineTimer::open()
            .map_err(|e| IoError::Connect(format!("cannot time {name}: {e}")))?;
        #[cfg(windows)]
        let stop = Stop(stop, wake);
        let wait = CycleWait {
            stop: receiver,
            #[cfg(windows)]
            timer,
        };
        let handle = thread::Builder::new()
            .name(name.into())
            .spawn(move || run(wait))
            .map_err(|e| IoError::Connect(format!("cannot start {name}: {e}")))?;
        Ok(Self {
            stop: Some(stop),
            handle,
        })
    }
}

/// A scan blocked in begin() must also wake if the clock unwinds.
struct Clock(Arc<Gate<Image>>);

impl Drop for Clock {
    fn drop(&mut self) {
        self.0.trip("sim clock stopped");
    }
}

impl SimEthercat {
    pub async fn connect(name: String, config: &EthercatConfig) -> Result<Self, IoError> {
        #[cfg(not(unix))]
        if !crate::is_sim_nic(&config.nic) {
            return Err(IoError::Connect(
                "physical EtherCAT is unavailable on this platform; use a Linux runtime for a real bus"
                    .into(),
            ));
        }
        crate::cycle::validate(config)?;
        let (model, discovered) = Model::load(&name, config)?;
        let gears = model.has_followers();
        let model = Arc::new(Mutex::new(model));
        let capture = Recorder::new(&name, config, true);
        let period = Duration::from_micros(u64::from(config.cycle_us.max(100)));
        let cycle = config.scan_sync.then(|| Arc::new(Gate::new(period)));
        // Validation makes scan_sync and in-cycle gear mutually exclusive.
        let worker = if let Some(clock) = &cycle {
            Some(start_clock(
                clock.clone(),
                model.clone(),
                capture.clone(),
                &discovered,
            )?)
        } else if gears {
            let model = model.clone();
            Some(Worker::start("ec-sim-gear", move |mut wait| loop {
                model.lock().tick();
                if wait.stopping(Instant::now() + period) {
                    break;
                }
            })?)
        } else {
            None
        };
        tracing::info!(
            name = %name,
            slaves = config.slaves.len(),
            channels = config.channels.len(),
            gear_axes = config.gear.len(),
            "ethercat device ready (sim mode)"
        );
        Ok(Self {
            name,
            model,
            discovered,
            capture,
            cycle,
            staged: None,
            worker,
            closed: false,
        })
    }

    pub fn discovered(&self) -> Vec<SlaveDiscovery> {
        self.discovered.clone()
    }

    fn available(&self) -> bool {
        !self.closed && self.worker.as_ref().is_none_or(|w| !w.handle.is_finished())
    }

    fn check_worker(&self) -> Result<(), IoError> {
        if !self.available() {
            Err(IoError::Transport(
                "simulated EtherCAT worker closed".into(),
            ))
        } else {
            Ok(())
        }
    }
}

fn start_clock(
    clock: Arc<Gate<Image>>,
    model: Arc<Mutex<Model>>,
    capture: Option<Arc<Recorder>>,
    discovered: &[SlaveDiscovery],
) -> Result<Worker, IoError> {
    let slaves = capture.as_ref().map(|_| {
        discovered
            .iter()
            .map(|sd| SlaveIdentity {
                index: sd.index,
                name: sd.name.clone(),
                vendor_id: sd.vendor_id,
                product_id: sd.product_id,
                revision: None,
                serial: None,
                input_bytes: sd.input_bytes,
                output_bytes: sd.output_bytes,
            })
            .collect::<Vec<_>>()
    });
    Worker::start("ec-sim-cycle", move |mut wait| {
        let clock = Clock(clock);
        let clock = &clock.0;
        let session = capture.as_ref().and_then(|capture| {
            let slaves = slaves?;
            let wkc = slaves
                .iter()
                .map(|sd| usize::from(sd.input_bytes > 0) + 2 * usize::from(sd.output_bytes > 0))
                .sum::<usize>();
            capture.open_session(u16::try_from(wkc).ok()?, slaves)
        });
        let cycle_ns = clock.period.as_nanos() as u64;
        let mut sequence = 0;
        loop {
            let now = Instant::now();
            let selected_ticket = clock.consume(|image| model.lock().apply(image));
            let deadline = now + clock.period;
            let image = model.lock().snapshot();
            sequence += 1;
            if let Some((session, attempt)) = session
                .as_ref()
                .and_then(|s| s.begin(sequence, now).map(|attempt| (s, attempt)))
            {
                let tx = Instant::now();
                let (command, feedback) = {
                    let model = model.lock();
                    attempt
                        .sim_pdo(|name| model.read(name, Some(&image)).ok())
                        .unzip()
                };
                let reply = Reply::Received {
                    dc_ns: sequence * cycle_ns,
                    wkc: session.expected_wkc(),
                    all_op: true,
                    feedback,
                };
                session.finish(attempt, tx, Instant::now(), selected_ticket, command, reply);
            }
            clock.publish(image, deadline);
            if wait.stopping(deadline) {
                break;
            }
        }
    })
}

#[async_trait]
impl IoDevice for SimEthercat {
    async fn shutdown(&mut self) -> Result<(), IoError> {
        self.enter_failsafe().await?;
        self.closed = true;
        if let Some(worker) = &mut self.worker {
            worker.stop.take();
            while !worker.handle.is_finished() {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        }
        if let Some(worker) = self.worker.take() {
            worker
                .handle
                .join()
                .map_err(|_| IoError::Transport("simulated EtherCAT worker panicked".into()))?;
        }
        Ok(())
    }
    fn is_healthy(&self) -> bool {
        self.available() && !self.cycle.as_ref().is_some_and(|c| c.is_faulted())
    }
    fn axis_capture_handle(&self) -> Option<Arc<dyn AxisCapture>> {
        self.capture
            .clone()
            .map(|handle| handle as Arc<dyn AxisCapture>)
    }
    fn cycle_period(&self) -> Option<std::time::Duration> {
        self.cycle.as_ref().map(|c| c.period)
    }
    fn cycle_status(&self) -> Option<iocore::cycle::CycleStatus> {
        self.cycle.as_ref().and_then(|c| c.try_status())
    }
    async fn begin_cycle(&mut self) -> Result<(), IoError> {
        if let Some(cycle) = &self.cycle {
            self.staged = Some(cycle.begin().await?);
        }
        Ok(())
    }
    async fn finish_cycle(&mut self) -> Result<(), IoError> {
        if let Some(cycle) = &self.cycle {
            let (ticket, image) = self
                .staged
                .take()
                .ok_or_else(|| IoError::Protocol("no cycle in progress".into()))?;
            cycle.commit(ticket, image)?;
            // Reads outside a scan must report the consumed image.
        }
        Ok(())
    }
    fn name(&self) -> &str {
        &self.name
    }

    async fn read_channel(&mut self, channel: &str) -> Result<ChannelValue, IoError> {
        // Explicit shutdown leaves an inhibited image for readback. A
        // lost clock on a running device must still fail the read.
        if !self.closed {
            self.check_worker()?;
        }
        self.model
            .lock()
            .read(channel, self.staged.as_ref().map(|(_, image)| image))
    }

    async fn write_channel(&mut self, channel: &str, value: ChannelValue) -> Result<(), IoError> {
        self.check_worker()?;
        let staged = if self.cycle.is_some() {
            Some(
                &mut self
                    .staged
                    .as_mut()
                    .ok_or_else(|| {
                        IoError::Protocol("scan_sync outputs require an active cycle".into())
                    })?
                    .1,
            )
        } else {
            None
        };
        self.model.lock().write(channel, value, staged)
    }

    fn inhibit_outputs(&mut self) {
        if let Some(cycle) = &self.cycle {
            if !cycle.is_faulted() {
                cycle.trip("failsafe requested; restart required");
            }
        }
        self.staged = None;
        self.model.lock().inhibit();
    }

    async fn enter_failsafe(&mut self) -> Result<(), IoError> {
        self.inhibit_outputs();
        tracing::info!(device = %self.name, "ethercat (sim) failsafe applied");
        Ok(())
    }
}

impl Drop for SimEthercat {
    fn drop(&mut self) {
        if let Some(clock) = &self.cycle {
            clock.trip("sim device dropped");
        }
        // Dropping the sender wakes the worker even without shutdown.
    }
}

/// An owned model for a logical-clock run. No adapter, task, clock or
/// thread can be acquired through this type. Inputs start at zero.
pub struct VirtualEthercat(Model);

impl VirtualEthercat {
    pub fn new(name: &str, config: &EthercatConfig) -> Result<Self, IoError> {
        if config.nic != crate::SIM_NIC || config.scan_sync {
            return Err(IoError::Connect(format!(
                "virtual EtherCAT '{name}' requires explicit nic = \"_sim\" and scan_sync = false"
            )));
        }
        validate_virtual(config)?;
        Model::load(name, config).map(|(model, _)| Self(model))
    }
    pub fn tick(&mut self) {
        self.0.tick();
    }
    pub fn read(&self, name: &str) -> Result<ChannelValue, IoError> {
        self.0.read(name, None)
    }
    pub fn write(&mut self, name: &str, value: ChannelValue) -> Result<(), IoError> {
        self.0.write(name, value, None)
    }
}

fn validate_virtual(config: &EthercatConfig) -> Result<(), IoError> {
    crate::validate::validate_channel_shapes(&config.channels).map_err(IoError::Connect)?;
    if !config.gear.is_empty() && config.cycle_us < 100 {
        return Err(IoError::Connect(
            "virtual gear requires cycle_us >= 100".into(),
        ));
    }
    Ok(())
}

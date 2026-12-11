//! Real `ethercrab::MainDevice` driver. Selected when `EthercatConfig.nic`
//! is anything other than `"_sim"`.
//!
//! Architecture:
//!
//! - `connect` spawns a **dedicated OS thread** that owns ethercrab. We
//!   need our own thread because ethercrab's `tx_rx_task` is built on
//!   `async-io`, not tokio, and conflicting reactors in the same thread
//!   would deadlock. The thread runs `smol::block_on`, which drives
//!   `async-io` natively.
//!
//! - The thread:
//!   1. `Box::leak`s a `PduStorage` (gives `&'static`; required by
//!      `try_split`). One leaked storage per `connect` — fine, devices
//!      don't churn at runtime.
//!   2. Builds the `MainDevice`, spawns `tx_rx_task`, walks the bus with
//!      `init_single_group`, transitions to OP. The Linux synchronized
//!      worker drives its pump locally; other paths use the smol executor.
//!   3. Reports back through a `tokio::sync::oneshot` so the connect()
//!      future awaits an "actually live" signal (or an init error).
//!   4. Enters the cyclic loop, exiting when the shutdown flag flips,
//!      then cancels and drains the socket task before reporting stopped.
//!
//! - **PDI mirror** (`Arc<Mutex<PdiMirror>>`): the cyclic task is the
//!   sole owner of the `SubDeviceGroup`. Reader/writer paths
//!   (`read_channel` / `write_channel`) never touch ethercrab — they
//!   only lock the mirror briefly. Each cycle:
//!     - Pre-cycle: copy `mirror.outputs[slave_index]` → group's per-slave
//!       output PDI bytes.
//!     - `group.tx_rx(...).await` — actual fieldbus exchange.
//!     - Post-cycle: copy group's per-slave input PDI bytes →
//!       `mirror.inputs[slave_index]`.
//!
//!   The result: the program's scan loop sees consistent inputs and the
//!   bus sees consistent outputs each round, without ethercrab ever
//!   being touched from a tokio task.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::sync::{mpsc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ethercrab::std::ethercat_now;
use ethercrab::subdevice_group::{CycleInfo, DcConfiguration, Op};
use ethercrab::{
    DcSync, MainDevice, MainDeviceConfig, PduStorage, RegisterAddress, SubDeviceGroup,
    SubDeviceState, Timeouts,
};
use iocore::axis_capture::{AxisCapture, EndReason, SlaveIdentity};
use iocore::{ChannelValue, HealthTracker, HealthTransition, IoDevice, IoError};
use project::{
    EthercatChannel, EthercatConfig, EthercatDcSync, EthercatPdoDirection, EthercatSlave,
};

use crate::axis_capture::{Recorder, Reply};
use crate::bits;
use crate::cycle::MAX_SYNC_PDI_BYTES;
use crate::validate;
use crate::SlaveDiscovery;

/// Consecutive cyclic `tx_rx` failures before the device is flagged
/// unhealthy (one ERROR log per outage, not one per cycle — at a 1 ms
/// cycle that distinction matters).
const UNHEALTHY_AFTER_TX_ERRORS: u32 = 10;
const SHUTDOWN_SAFE_OP_BUDGET: Duration = Duration::from_millis(250);

// Storage sizing — picked to comfortably cover a typical edge configuration
// (an EK1100-class coupler + EL modules). Sized for plant-scale buses,
// not just demo benches: a 1000-point project (AI230/AO54/DI480/DO270)
// needs ~660 B of PDI and tens of modular subdevices, so 128 subdevices
// / 4096 B PDI leaves comfortable headroom. The cost is static memory
// only (PduStorage is Box::leaked per connect): 64 frames x ~1100 B is
// about 70 KB — irrelevant on an edge box — and one 4 KiB PDI cycle
// splits across ~4 PDUs per direction, which 64 in-flight frames cover
// several times over. MAX_SUBDEVICES must be a power of 2 > 1;
// MAX_PDU_DATA at ~1100 tracks the Ethernet frame limit.
const MAX_SUBDEVICES: usize = 128;
const MAX_LRW_DATA: usize = 1100;
const MAX_PDU_DATA: usize = PduStorage::element_size(MAX_LRW_DATA);
const MAX_FRAMES: usize = 64;
const PDI_LEN: usize = 4096;

type Storage = PduStorage<MAX_FRAMES, MAX_PDU_DATA>;

// These three macros share the per-cycle / discovery logic between the DC
// (`Sync0`) and free-run (`Off`) paths in `smol_main`. They're macros, not
// generic fns, to sidestep the `SubDeviceGroup` typestate generics (HasDc
// vs NoDc are distinct types) without duplicating ~40 lines twice.

/// Walk the OP group, size the PDI mirror, log + return the discovered
/// SubDevices.
macro_rules! capture_discovery {
    ($group:expr, $maindevice:expr, $pdi:expr, $latch:expr) => {{
        let mut discovered: Vec<SlaveDiscovery> = Vec::new();
        {
            let mut mirror = lock_pdi_for_cycle(&$pdi, &$latch);
            // Insert-only maps would keep stale keys across a re-walk of
            // a shrunken bus, silently serving frozen inputs for vanished
            // positions. Clear + re-insert under the one lock: a vanished
            // slave now degrades to an explicit per-access Transport
            // error instead. (First walk: clearing empty maps is a no-op.)
            mirror.inputs.clear();
            mirror.outputs.clear();
            for (offset_idx, sd) in $group.iter(&$maindevice).enumerate() {
                let io = sd.io_raw();
                let in_len = io.inputs().len();
                let out_len = io.outputs().len();
                let idx = offset_idx as u16;
                mirror.inputs.insert(idx, vec![0u8; in_len]);
                mirror.outputs.insert(idx, vec![0u8; out_len]);
                discovered.push(SlaveDiscovery {
                    index: idx,
                    name: sd.name().to_string(),
                    input_bytes: in_len as u16,
                    output_bytes: out_len as u16,
                    vendor_id: sd.identity().vendor_id,
                    product_id: sd.identity().product_id,
                });
            }
        }
        for sd in &discovered {
            tracing::info!(
                slave = sd.index,
                sd_name = %sd.name,
                vendor = format!("{:#010x}", sd.vendor_id),
                product = format!("{:#010x}", sd.product_id),
                in_bytes = sd.input_bytes,
                out_bytes = sd.output_bytes,
                "discovered subdevice"
            );
        }
        discovered
    }};
}

/// Pre-cycle: copy our owned output bytes onto the bus surface.
macro_rules! copy_outputs_to_bus {
    ($group:expr, $maindevice:expr, $pdi:expr, $latch:expr) => {{
        let mirror = lock_pdi_for_cycle(&$pdi, &$latch);
        for (offset_idx, sd) in $group.iter(&$maindevice).enumerate() {
            let idx = offset_idx as u16;
            if let Some(src) = mirror.outputs.get(&idx) {
                let mut out = sd.outputs_raw_mut();
                let n = out.len().min(src.len());
                out[..n].copy_from_slice(&src[..n]);
            }
        }
    }};
}

macro_rules! zero_bus_outputs {
    ($group:expr, $maindevice:expr) => {{
        for sd in $group.iter(&$maindevice) {
            sd.outputs_raw_mut().fill(0);
        }
    }};
}

/// Both cyclic modes record the actual final exchange, independently of
/// joining the worker/socket. Re-walk/backoff exits never call this macro
/// and therefore retain the initial unconfirmed result.
macro_rules! final_zero_exchange {
    ($group:expr, $maindevice:expr, $pdi:expr, $latch:expr, $inhibited:expr, $outcome:expr, $dc:expr, $exchange:expr) => {{
        if !$inhibited.load(Ordering::Acquire) {
            copy_outputs_to_bus!($group, $maindevice, $pdi, $latch);
        }
        if $inhibited.compare_exchange(false, false, Ordering::Acquire, Ordering::Acquire).is_err() {
            zero_bus_outputs!($group, $maindevice);
        }
        let layout: Vec<(usize, usize)> = $group
            .iter(&$maindevice)
            .map(|sd| {
                let inputs = sd.inputs_raw().len();
                let outputs = sd.outputs_raw_mut().len();
                (inputs, outputs)
            })
            .collect();
        let outputs_zero = $group
            .iter(&$maindevice)
            .all(|sd| sd.outputs_raw_mut().iter().all(|byte| *byte == 0));
        let expected_wkc = final_exchange_wkc(&layout, $dc);
        let result = match $exchange.await {
            Ok(response) => check_final_exchange(
                outputs_zero,
                expected_wkc,
                layout.len(),
                response.working_counter,
                &response.subdevice_states,
            ),
            Err(error) => Err(format!("final zero-output exchange failed: {error}")),
        };
        let confirmed = result.is_ok();
        match &result {
            Ok(()) => tracing::info!(expected_wkc, "ethercat final zero-output exchange acknowledged"),
            Err(error) => tracing::warn!(%error, "ethercat final zero-output delivery unconfirmed"),
        }
        *$outcome.lock().unwrap_or_else(PoisonError::into_inner) =
            result.map_err(|error| format!("zero-output delivery unconfirmed: {error}"));
        confirmed
    }};
}

/// Keep the state request, confirmation and zero PDO exchanges under one deadline.
async fn hold_zero_until_safe_op<F>(
    mut next_cycle: Instant,
    mut exchange: impl FnMut(Instant) -> F,
    confirm: impl Future<Output = Result<(), String>>,
    budget: Duration,
) -> Result<(), String>
where
    F: Future<Output = Result<Instant, String>>,
{
    let cyclic = async {
        loop {
            smol::Timer::at(next_cycle).await;
            next_cycle = exchange(Instant::now()).await?;
        }
    };
    let deadline = async {
        smol::Timer::after(budget).await;
        Err("timed out waiting for SAFE-OP".into())
    };
    smol::future::or(deadline, smol::future::or(cyclic, confirm)).await
}

async fn confirm_shutdown_safe_op<DC>(
    group: &SubDeviceGroup<MAX_SUBDEVICES, PDI_LEN, ethercrab::DefaultLock, Op, DC>,
    maindevice: &MainDevice<'_>,
) -> Result<(), String> {
    let safe_op = u16::from(u8::from(SubDeviceState::SafeOp));
    for slave in group.iter(maindevice) {
        // Leave the AL error-acknowledge bit clear.
        slave
            .register_write(RegisterAddress::AlControl, safe_op)
            .await
            .map_err(|error| {
                format!(
                    "station {:#06x} SAFE-OP request: {error}",
                    slave.configured_address()
                )
            })?;
    }

    loop {
        let mut all_safe_op = true;
        for slave in group.iter(maindevice) {
            let status: u16 = slave
                .register_read(RegisterAddress::AlStatus)
                .await
                .map_err(|error| {
                    format!(
                        "station {:#06x} AL status: {error}",
                        slave.configured_address()
                    )
                })?;
            if status & 0x10 != 0 {
                return Err(format!(
                    "station {:#06x} reported AL error ({status:#06x})",
                    slave.configured_address()
                ));
            }
            all_safe_op &= status & 0x0f == safe_op;
        }
        if all_safe_op {
            return Ok(());
        }
        smol::Timer::after(Duration::from_millis(2)).await;
    }
}

fn record_shutdown_safe_op(outcome: &Mutex<Result<(), String>>, result: Result<(), String>) {
    match result {
        Ok(()) => tracing::info!("ethercat SAFE-OP confirmed before stopping PDOs"),
        Err(error) => {
            tracing::warn!(%error, "ethercat SAFE-OP transition unconfirmed; releasing transport");
            *outcome.lock().unwrap_or_else(PoisonError::into_inner) = Err(format!(
                "zero-output delivery confirmed; SAFE-OP transition unconfirmed: {error}"
            ));
        }
    }
}

macro_rules! finish_cyclic_stop {
    ($group:expr, $maindevice:expr, $pdi:expr, $latch:expr, $inhibited:expr, $outcome:expr, $dc:expr, $exchange:expr, $delay:expr) => {{
        let exchange = $exchange;
        let delay = $delay;
        let mut next_cycle = Instant::now();
        if final_zero_exchange!(
            $group,
            $maindevice,
            $pdi,
            $latch,
            $inhibited,
            $outcome,
            $dc,
            async {
                let sent_at = Instant::now();
                exchange().await.inspect(|reply| {
                    next_cycle = sent_at + delay(&reply.extra);
                })
            }
        ) {
            let result = hold_zero_until_safe_op(
                next_cycle,
                |sent_at| async move {
                    exchange()
                        .await
                        .map(|reply| sent_at + delay(&reply.extra))
                        .map_err(|error| {
                            format!("zero PDO exchange during SAFE-OP transition: {error}")
                        })
                },
                confirm_shutdown_safe_op(&$group, &$maindevice),
                SHUTDOWN_SAFE_OP_BUDGET,
            )
            .await;
            record_shutdown_safe_op(&$outcome, result);
        }
    }};
}

/// EtherCrab 0.7 lays out all input segments followed by all output
/// segments and splits LRW data at the storage payload limit (1100 bytes).
/// The first DC frame reserves a 20-byte FRMW. A slave contributes one
/// read and/or two write counts to each LRW overlapping its segment.
/// Include boundary-crossing segments; 3 * slave_count is insufficient
/// for input-only/output-only devices and multi-frame PDI.
fn final_exchange_wkc(layout: &[(usize, usize)], dc: bool) -> u16 {
    let mut segments = Vec::new();
    let mut end = 0;
    for direction in [0, 1] {
        for &(inputs, outputs) in layout {
            let len = if direction == 0 { inputs } else { outputs };
            if len > 0 {
                segments.push((end..end + len, if direction == 0 { 1 } else { 2 }));
                end += len;
            }
        }
    }
    let mut start = 0;
    let mut wkc = 0;
    while start < end {
        let capacity = MAX_LRW_DATA - if start == 0 && dc { 20 } else { 0 };
        let chunk_end = (start + capacity).min(end);
        for (range, count) in &segments {
            if range.start < chunk_end && start < range.end {
                wkc += count;
            }
        }
        start = chunk_end;
    }
    wkc
}

fn check_final_exchange(
    outputs_zero: bool,
    expected_wkc: u16,
    expected_subdevices: usize,
    working_counter: u16,
    states: &[ethercrab::SubDeviceState],
) -> Result<(), String> {
    if !outputs_zero {
        return Err("final output image was not entirely zero".into());
    }
    if expected_subdevices == 0
        || states.len() != expected_subdevices
        || states
            .iter()
            .any(|state| *state != ethercrab::SubDeviceState::Op)
    {
        return Err(format!(
            "final exchange did not confirm all {expected_subdevices} subdevices in OP: {states:?}"
        ));
    }
    if working_counter != expected_wkc {
        return Err(format!(
            "final exchange working counter: expected {expected_wkc}, received {working_counter}"
        ));
    }
    Ok(())
}

/// In-cycle gear tick: for every configured gear axis, read the follower's
/// statusword + actual (and the master axis's actual) from the *input*
/// surface of the previous exchange, run the engine, and overwrite the
/// follower's target_position bytes on the *output* surface. Runs after
/// `copy_outputs_to_bus!` so the engine — not the PLC mirror — owns those
/// bytes on the wire.
macro_rules! gear_tick {
    ($group:expr, $maindevice:expr, $engines:expr, $bus_ok:expr, $latch:expr) => {{
        // A poisoned PDI mirror latched safe state this cycle or an earlier
        // one: keep every engine disengaged EVERY tick, not just on the
        // transition, so a stale engage request that lands afterwards
        // cannot restart the follower's target. (A tick whose previous
        // exchange failed returns early and republishes the old `engaged`
        // feedback; the target is held and the controlword is zero either way.)
        if $latch.load(Ordering::Relaxed) {
            for eng in $engines.iter() {
                eng.disengage();
            }
        }
        for eng in $engines.iter_mut() {
            let mut master_actual: Option<i32> = None;
            if let crate::gear::MasterSrc::Axis {
                slave_index,
                offset,
            } = eng.master
            {
                for (i, sd) in $group.iter(&$maindevice).enumerate() {
                    if i as u16 == slave_index {
                        master_actual = crate::gear::read_i32(&sd.inputs_raw()[..], offset);
                        break;
                    }
                }
            }
            for (i, sd) in $group.iter(&$maindevice).enumerate() {
                if i as u16 == eng.follower_index {
                    let (sw, actual) = {
                        let inp = sd.inputs_raw();
                        (
                            crate::gear::read_u16(&inp[..], eng.status_off).unwrap_or(0),
                            crate::gear::read_i32(&inp[..], eng.actual_off).unwrap_or(0),
                        )
                    };
                    let target = eng.tick(sw, actual, master_actual, $bus_ok);
                    let mut out = sd.outputs_raw_mut();
                    crate::gear::write_i32(&mut out[..], eng.target_off, target);
                    break;
                }
            }
        }
    }};
}

/// Final admission point for a timer-driven cyclic image. A fence that
/// arrives during PDI copy or gear work discards the prepared image. The
/// worker remains the sole owner of the exchange, including in-flight frames.
macro_rules! prepare_timer_outputs {
    ($group:expr, $maindevice:expr, $pdi:expr, $latch:expr, $engines:expr, $bus_ok:expr, $inhibited:expr) => {{
        if !$inhibited.load(Ordering::Acquire) {
            copy_outputs_to_bus!($group, $maindevice, $pdi, $latch);
            gear_tick!($group, $maindevice, $engines, $bus_ok, $latch);
        }
        if $inhibited
            .compare_exchange(false, false, Ordering::Acquire, Ordering::Acquire)
            .is_err()
        {
            for engine in $engines.iter_mut() {
                engine.inhibit_outputs();
            }
            zero_bus_outputs!($group, $maindevice);
        }
    }};
}

/// Post-cycle: snapshot inputs back into our mirror.
macro_rules! copy_inputs_from_bus {
    ($group:expr, $maindevice:expr, $pdi:expr, $latch:expr, $changes:expr) => {{
        let mut mirror = lock_pdi_for_cycle(&$pdi, &$latch);
        let mut changed = false;
        for (offset_idx, sd) in $group.iter(&$maindevice).enumerate() {
            let idx = offset_idx as u16;
            let inputs = sd.inputs_raw();
            if let Some(dst) = mirror.inputs.get_mut(&idx) {
                let n = inputs.len().min(dst.len());
                if dst[..n] != inputs[..n] {
                    changed = true;
                }
                dst[..n].copy_from_slice(&inputs[..n]);
            }
        }
        if changed {
            $changes.fetch_add(1, Ordering::Relaxed);
        }
    }};
}

/// Per-slave byte mirrors of the PDI. Indexed by `EthercatSlave.index`
/// (which matches the auto-incremented bus position ethercrab assigns).
///
/// Inputs are written by the cyclic task post-tx_rx; reads from
/// `read_channel` extract bits out of these buffers.
///
/// Outputs are written by `write_channel`; the cyclic task copies them
/// onto the bus pre-tx_rx. Reads of RxPDO channels echo back from this
/// same buffer (matches sim mode and is useful for "did my write take?"
/// debugging in the UI).
#[derive(Clone, Default, Debug)]
struct PdiMirror {
    inputs: HashMap<u16, Vec<u8>>,
    outputs: HashMap<u16, Vec<u8>>,
}

/// Lock the PDI mirror, riding through poison. Only the failsafe path and
/// `lock_pdi_for_cycle` call this: both must keep working exactly when
/// something else has panicked. A failsafe that `expect`s on a poisoned lock
/// panics outside the bridge's `catch_unwind` and costs every later device
/// its own failsafe.
///
/// This hands back the mirror AS IT WAS LEFT — possibly half-written by the
/// panicking writer — so a caller that is about to TRANSMIT must not use it
/// as is: the cyclic worker goes through `lock_pdi_for_cycle`, which zeroes
/// the outputs first. (The mirror is plain byte buffers whose sizes no
/// panicking writer changes, so reading or overwriting it is memory-safe; it
/// is only the VALUES that cannot be trusted.) The scan-thread accessors
/// (`read_channel`/`write_channel`) keep failing fast.
fn lock_pdi(pdi: &Mutex<PdiMirror>) -> MutexGuard<'_, PdiMirror> {
    pdi.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Lock the PDI mirror for one cyclic-worker step, and make a poisoned mirror
/// SAFE rather than merely survivable.
///
/// Riding through poison alone (`lock_pdi`) left the worker preparing the
/// half-written, non-zero output image for transmission every cycle — and the
/// gear engines, whose engage requests are still standing, advancing their
/// targets over it — for as long as the bridge took to reach this device's
/// `enter_failsafe` (it fails devices one after another, awaiting each). So
/// the first time the worker sees poison it latches `latch` (logging once),
/// and from then on, on every lock: all outputs are forced to zero BEFORE the
/// caller copies them anywhere, and `gear_tick!` keeps the engines
/// disengaged. That is the same state `enter_failsafe` produces, reached
/// without waiting for it. The latch is never cleared: a poisoned mirror
/// means the scan thread died mid-write, and leaving that state takes a
/// restart.
fn lock_pdi_for_cycle<'a>(
    pdi: &'a Mutex<PdiMirror>,
    latch: &AtomicBool,
) -> MutexGuard<'a, PdiMirror> {
    let mut mirror = lock_pdi(pdi);
    if pdi.is_poisoned() && !latch.swap(true, Ordering::Relaxed) {
        tracing::error!(
            "ethercat PDI mirror is poisoned (a thread panicked while writing it): \
             latching SAFE state — outputs are forced to zero every cycle and the gear \
             engines are disengaged until the runtime is restarted"
        );
    }
    if latch.load(Ordering::Relaxed) {
        for buf in mirror.outputs.values_mut() {
            buf.fill(0);
        }
    }
    mirror
}

/// Report a slow worker without releasing transport ownership. The edge
/// process sets its own overall drain deadline before exiting.
const WORKER_JOIN_WARN_AFTER: Duration = Duration::from_secs(2);

// EtherCrab's group walk constructs large fixed-capacity values. Leave
// room for those temporaries and the pinned master future on this worker.
const LINUX_SYNC_WORKER_STACK_BYTES: usize = 8 * 1024 * 1024;

/// Consecutive healthy DC slots with zero outputs before handing the
/// synchronized bus clock to the PLC.
const DC_STARTUP_SLOTS: u8 = 4;

#[derive(Default)]
struct DcStartup {
    last_slot: Option<u64>,
    consecutive: u8,
}

impl DcStartup {
    fn observe(&mut self, slot: u64, healthy: bool) -> bool {
        if !healthy {
            *self = Self::default();
            return false;
        }
        self.consecutive = if self.last_slot.and_then(|prev| prev.checked_add(1)) == Some(slot) {
            self.consecutive.saturating_add(1)
        } else {
            1
        };
        self.last_slot = Some(slot);
        self.consecutive >= DC_STARTUP_SLOTS
    }
}

/// Retained across startup and EVERY steady exchange. A host-only ticket
/// deadline cannot detect a DC slot skip shorter than one host period.
struct DcContinuity {
    deadline: Instant,
    last_slot: u64,
    last_dc_ns: u64,
    send_before: Instant,
}

impl DcContinuity {
    fn new(deadline: Instant, sampled_from: Instant, dc_ns: u64, period: Duration) -> Self {
        let period_ns = period.as_nanos() as u64;
        Self {
            deadline,
            last_slot: dc_ns / period_ns,
            last_dc_ns: dc_ns,
            // The next frame belongs in slot N+1, before slot N+2. The
            // host sample precedes the reference-clock read on the wire,
            // so this is a conservative estimate, not physical send proof.
            send_before: sampled_from + Duration::from_nanos(2 * period_ns - dc_ns % period_ns),
        }
    }

    fn check(&self, clock: &crate::cycle::Gate<impl Clone>, cycle_start: Instant, dc_ns: u64) {
        if clock.is_faulted() {
            return;
        }
        let slot = dc_ns / clock.period.as_nanos() as u64;
        let reason = if dc_ns == 0 {
            Some("invalid zero DC time")
        } else if dc_ns < self.last_dc_ns {
            Some("DC time moved backwards")
        } else if slot == self.last_slot {
            Some("duplicate DC slot")
        } else if self.last_slot.checked_add(1) != Some(slot) {
            Some("skipped DC slot")
        } else if cycle_start >= self.deadline + clock.period {
            Some("missed DC host deadline")
        } else {
            None
        };
        if let Some(reason) = reason {
            let detail = format!(
                "{reason}: previous_dc_ns={}, dc_ns={dc_ns}; restart required",
                self.last_dc_ns
            );
            clock.trip(&detail);
            tracing::error!(
                previous_dc_ns = self.last_dc_ns,
                dc_ns,
                previous_slot = self.last_slot,
                slot,
                sequence = clock.status().issued,
                host_lateness_us = cycle_start
                    .saturating_duration_since(self.deadline)
                    .as_micros() as u64,
                reason,
                "EtherCAT DC continuity fault"
            );
        }
    }
}

/// Production hook used for startup handoff AND all subsequent successful
/// synchronized exchanges. Healthy traffic never clears a previous latch.
fn observe_dc_exchange<T: Clone>(
    clock: &crate::cycle::Gate<T>,
    handoff: &mut Option<DcContinuity>,
    cycle_start: Instant,
    dc_ns: u64,
    next_deadline: Instant,
) {
    if let Some(previous) = handoff.as_ref() {
        previous.check(clock, cycle_start, dc_ns);
    }
    if !clock.is_faulted() {
        *handoff = Some(DcContinuity::new(
            next_deadline,
            cycle_start,
            dc_ns,
            clock.period,
        ));
    }
}

pub struct RealEthercat {
    capture: Option<Arc<Recorder>>,
    cycle: Option<Arc<crate::cycle::Gate<PdiMirror>>>,
    staged: Option<(crate::cycle::Ticket, PdiMirror)>,
    sdo: Arc<crate::sdo::Client>,
    name: String,
    channels: HashMap<String, EthercatChannel>,
    /// Slow-plane routing for in-cycle gear parameter channels; consulted
    /// by read/write_channel before the PDI channel lookup.
    gear_routing: crate::gear::GearRouting,
    pdi: Arc<Mutex<PdiMirror>>,
    outputs_inhibited: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
    /// Flipped by the worker (via a drop guard) on every `smol_main`
    /// exit path, so device health reflects a worker that can no longer exchange.
    stopped: Arc<AtomicBool>,
    /// Mirrored from the cyclic worker's `HealthTracker`: `false` after
    /// `UNHEALTHY_AFTER_TX_ERRORS` consecutive `tx_rx` failures, `true`
    /// again on the first successful exchange.
    healthy: Arc<AtomicBool>,
    reinitializing: Arc<AtomicBool>,
    /// Worker-owned protocol confirmation. Joining proves resource closure;
    /// success here requires both zero PDO delivery in OP and SAFE-OP confirmation.
    shutdown_confirmation: Arc<Mutex<Result<(), String>>>,
    /// Subdevices found during the bus walk at connect (for `/discover`).
    discovered: Vec<SlaveDiscovery>,
    // The cyclic worker. Joined by `shutdown` on a clean stop (so the
    // shutdown confirmation can be collected); on `Drop` it's only
    // signalled, not joined — drop can run mid-teardown and must not block.
    _thread: Option<thread::JoinHandle<()>>,
}

/// The `Arc` handles `connect` shares with the cyclic worker thread,
/// bundled so `smol_main` keeps a readable signature.
struct WorkerShared {
    capture: Option<Arc<Recorder>>,
    cycle: Option<Arc<crate::cycle::Gate<PdiMirror>>>,
    rt_priority: Option<i32>,
    sdo_rx: smol::channel::Receiver<crate::sdo::Request>,
    verify_init_sdo: bool,
    pdi: Arc<Mutex<PdiMirror>>,
    outputs_inhibited: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
    healthy: Arc<AtomicBool>,
    shutdown_confirmation: Arc<Mutex<Result<(), String>>>,
    /// Latched `true` by the worker the first time it meets a poisoned PDI
    /// mirror: from then on every cycle forces the outputs to zero and keeps
    /// the gear engines disengaged (see `lock_pdi_for_cycle`). Never cleared —
    /// a poisoned mirror needs a restart, not an automatic recovery.
    pdi_poisoned: Arc<AtomicBool>,
    /// RTSO-HOLD-0731 instrumentation: bumped once per cyclic loop
    /// iteration (Ok or Err). A parked or dead worker stops advancing
    /// this; the watchdog thread turns that into a journal line.
    cycles: Arc<AtomicU64>,
    /// Bumped whenever a post-cycle input snapshot differed from the
    /// mirror's previous contents — "the bus is delivering genuinely
    /// fresh bytes", as opposed to byte-identical echoes.
    input_changes: Arc<AtomicU64>,
    /// TRUE while the worker is re-walking the bus to OP after a
    /// demotion (RTSO-HOLD-0731 fix). The cycle watchdog reports a
    /// paused counter as "re-walking", not as a stall.
    reinitializing: Arc<AtomicBool>,
    /// Count of recovery attempts since connect, including attempts
    /// deferred by the read-only census (0 = never demoted).
    reinits: Arc<AtomicU64>,
    /// In-cycle gear engines (one per configured [[gear]] axis), owned by
    /// the cyclic worker and ticked between the mirror copy and tx_rx.
    engines: Vec<crate::gear::GearEngine>,
}

/// Whether the bus-side init succeeded. Sent back over the oneshot.
#[derive(Debug)]
enum InitResult {
    Ok { discovered: Vec<SlaveDiscovery> },
    Err(String),
}

impl RealEthercat {
    pub async fn connect(name: String, config: &EthercatConfig) -> Result<Self, IoError> {
        crate::cycle::validate(config)?;
        let cycle = config.scan_sync.then(|| {
            Arc::new(crate::cycle::Gate::new(Duration::from_micros(u64::from(
                config.cycle_us,
            ))))
        });
        let rt_priority = if cycle.is_some() {
            crate::cycle_timer::configured_rt_priority().map_err(|error| {
                IoError::Connect(format!("EtherCAT DC worker priority: {error}"))
            })?
        } else {
            None
        };
        // ESI-modular real-bus cyclic bring-up (master-programmed
        // SyncManager/FMMU + logical-RW exchange, bypassing the auto
        // PDO-assignment path) is validated against the physical coupler
        // before it ships — we don't run un-hardware-verified EtherCAT
        // cyclic I/O on a live control bus. The ESI parse/assembly and the
        // offline channel authoring (`cs device esi-assemble`) work today;
        // author + verify the program in sim (`nic: "_sim"`) meanwhile.
        if matches!(config.bringup, project::EthercatBringup::EsiModular { .. }) {
            return Err(IoError::Connect(
                "ESI-modular real-bus bring-up is not yet wired (issue #11): assemble channels \
                 with `cs device esi-assemble` and validate the program in sim (nic \"_sim\") — \
                 the real-bus SM/FMMU/LRW path lands after per-coupler hardware validation"
                    .into(),
            ));
        }

        // Validate channel references up front (unique names + known slave
        // indices), same shape as sim.
        validate::validate_channel_refs(&config.channels, &config.slaves)
            .map_err(IoError::Connect)?;
        // Rebuilt for the gear checks below: declared slave indices and the
        // set of PDO channel names gear params must not shadow.
        let known_slaves: std::collections::HashSet<u16> =
            config.slaves.iter().map(|s| s.index).collect();
        let pdo_names: std::collections::HashSet<&str> =
            config.channels.iter().map(|c| c.name.as_str()).collect();

        // Shape problems (zero-length / misaligned entries) are knowable
        // before touching the bus — reject them before spawning anything.
        validate::validate_channel_shapes(&config.channels).map_err(IoError::Connect)?;
        validate::validate_init_sdo(&config.slaves).map_err(IoError::Connect)?;

        // Gear axes: channel names must be unique (across gears and within
        // each gear) and must not shadow PDO channels — the routing check in
        // read/write_channel runs first and would silently eat a collision.
        crate::gear::validate_channels(&config.gear, &pdo_names).map_err(IoError::Connect)?;
        // Every referenced slave must exist in the declared topology.
        for g in &config.gear {
            if !known_slaves.is_empty() && !known_slaves.contains(&g.slave_index) {
                return Err(IoError::Connect(format!(
                    "gear follower references unknown slave_index={}",
                    g.slave_index
                )));
            }
            if let project::GearMaster::Axis { slave_index, .. } = g.master {
                if !known_slaves.is_empty() && !known_slaves.contains(&slave_index) {
                    return Err(IoError::Connect(format!(
                        "gear master references unknown slave_index={slave_index}"
                    )));
                }
            }
        }
        let (engines, gear_routing) = crate::gear::build(&config.gear);

        let channels: HashMap<String, EthercatChannel> = config
            .channels
            .iter()
            .map(|c| (c.name.clone(), c.clone()))
            .collect();
        let pdi = Arc::new(Mutex::new(PdiMirror::default()));
        let outputs_inhibited = Arc::new(AtomicBool::new(false));
        let shutdown = Arc::new(AtomicBool::new(false));
        let stopped = Arc::new(AtomicBool::new(false));
        let healthy = Arc::new(AtomicBool::new(true));
        let shutdown_confirmation = Arc::new(Mutex::new(Err(
            "zero-output delivery unconfirmed: no final zero-output exchange was completed".into(),
        )));
        let pdi_poisoned = Arc::new(AtomicBool::new(false));
        let cycles = Arc::new(AtomicU64::new(0));
        let input_changes = Arc::new(AtomicU64::new(0));
        let reinitializing = Arc::new(AtomicBool::new(false));
        let reinits = Arc::new(AtomicU64::new(0));
        let (sdo, sdo_rx) = crate::sdo::channel(
            healthy.clone(),
            shutdown.clone(),
            reinitializing.clone(),
            reinits.clone(),
        );
        let verify_init_sdo = match std::env::var("IA2_EC_INIT_SDO_VERIFY_ONLY").as_deref() {
            Ok("1") => true,
            Err(std::env::VarError::NotPresent) | Ok("0") => false,
            _ => {
                return Err(IoError::Connect(
                    "IA2_EC_INIT_SDO_VERIFY_ONLY must be 0 or 1".into(),
                ))
            }
        };
        let (init_tx, init_rx) = mpsc::sync_channel::<InitResult>(1);

        let nic = config.nic.clone();
        let cycle_us = config.cycle_us.max(100); // hard floor: don't melt the CPU
        let dc_sync = config.dc_sync;
        let dc_static_sync_iterations = config.dc_static_sync_iterations;
        let slaves = config.slaves.clone();
        let capture = Recorder::new(&name, config, false);
        let shared = WorkerShared {
            capture: capture.clone(),
            cycle: cycle.clone(),
            rt_priority,
            sdo_rx,
            verify_init_sdo,
            pdi: pdi.clone(),
            outputs_inhibited: outputs_inhibited.clone(),
            shutdown: shutdown.clone(),
            stopped: stopped.clone(),
            healthy: healthy.clone(),
            shutdown_confirmation: shutdown_confirmation.clone(),
            pdi_poisoned,
            cycles: cycles.clone(),
            input_changes: input_changes.clone(),
            reinitializing: reinitializing.clone(),
            reinits: reinits.clone(),
            engines,
        };
        let thread_name = format!("ec-{name}");

        let mut builder = thread::Builder::new().name(thread_name);
        if cfg!(target_os = "linux") && config.scan_sync {
            builder = builder.stack_size(LINUX_SYNC_WORKER_STACK_BYTES);
        }
        let thread = builder
            .spawn(move || {
                smol_main(
                    &nic,
                    cycle_us,
                    dc_sync,
                    dc_static_sync_iterations,
                    &slaves,
                    shared,
                    init_tx,
                )
            })
            .map_err(|e| IoError::Connect(format!("spawn ethercat thread: {e}")))?;
        // Own the thread before awaiting the handshake. Dropping an abandoned
        // connect requests a stop, just as dropping a connected adapter does.
        let mut device = Self {
            capture,
            cycle,
            staged: None,
            sdo,
            name,
            channels,
            gear_routing,
            pdi,
            outputs_inhibited,
            shutdown,
            stopped,
            healthy,
            reinitializing,
            shutdown_confirmation,
            discovered: Vec::new(),
            _thread: Some(thread),
        };

        // Wait for the worker to report success or failure. The init walk
        // is bounded (timeouts inside ethercrab); a generous wait here is
        // OK because connect() runs at startup, not in the hot path.
        let init = tokio::task::spawn_blocking(move || {
            init_rx
                .recv_timeout(Duration::from_secs(15))
                .map_err(|e| format!("init handshake timed out: {e}"))
        })
        .await
        .map_err(|e| IoError::Connect(format!("init join: {e}")))
        .and_then(|result| result.map_err(IoError::Connect));

        match init {
            Ok(InitResult::Ok { discovered }) => {
                // The bus is walked and the cyclic worker is live — now
                // hold the discovered topology against the configuration.
                // Identity first (wrong/missing module), then PDI ranges
                // (channel windows that the real PDI cannot serve), then the
                // gear axes' target/actual/status offsets. Fail the connect
                // with everything found at once, instead of letting each
                // problem surface later as per-cycle Transport errors or,
                // worse, bits driven on the wrong module.
                let mut problems: Vec<String> = Vec::new();
                if let Err(m) = validate::validate_identities(&config.slaves, &discovered) {
                    problems.push(m);
                }
                if let Err(m) = validate::validate_pdi_ranges(&config.channels, &discovered) {
                    problems.push(m);
                }
                problems.extend(validate::validate_gear_offsets(&config.gear, &discovered));
                if !problems.is_empty() {
                    let _ =
                        tokio::time::timeout(Duration::from_secs(3), device.stop_worker()).await;
                    return Err(IoError::Connect(format!(
                        "ethercat bus validation failed: {}",
                        problems.join("; ")
                    )));
                }

                tracing::info!(
                    name = %device.name,
                    nic = %config.nic,
                    cycle_us,
                    discovered = discovered.len(),
                    "ethercat device live"
                );
                spawn_cycle_watchdog(
                    device.name.clone(),
                    cycles,
                    input_changes,
                    device.stopped.clone(),
                    device.healthy.clone(),
                    device.shutdown.clone(),
                    device.reinitializing.clone(),
                    reinits,
                );
                device.discovered = discovered;
                Ok(device)
            }
            Ok(InitResult::Err(error)) => {
                let _ = tokio::time::timeout(Duration::from_secs(3), device.stop_worker()).await;
                Err(IoError::Connect(format!("ethercat init: {error}")))
            }
            Err(error) => {
                let _ = tokio::time::timeout(Duration::from_secs(3), device.stop_worker()).await;
                Err(error)
            }
        }
    }

    /// Retain the handle across a slow drain or cancelled shutdown wait.
    async fn stop_worker(&mut self) -> bool {
        self.inhibit_outputs();
        self.shutdown.store(true, Ordering::Relaxed);
        let warning_at = tokio::time::Instant::now() + WORKER_JOIN_WARN_AFTER;
        let mut warned = false;
        while self
            ._thread
            .as_ref()
            .is_some_and(|worker| !worker.is_finished())
        {
            if !warned && tokio::time::Instant::now() >= warning_at {
                tracing::warn!(
                    device = %self.name,
                    elapsed_s = WORKER_JOIN_WARN_AFTER.as_secs(),
                    "ethercat cyclic worker still owns its resources; waiting before replacement"
                );
                warned = true;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        match self._thread.take() {
            Some(worker) => worker.join().is_ok(),
            None => self.stopped.load(Ordering::Relaxed),
        }
    }

    /// Subdevices found during the bus walk at connect.
    pub fn discovered(&self) -> Vec<SlaveDiscovery> {
        self.discovered.clone()
    }
}

impl Drop for RealEthercat {
    fn drop(&mut self) {
        self.outputs_inhibited.store(true, Ordering::Release);
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(clock) = &self.cycle {
            if !clock.is_faulted() {
                clock.trip("ethercat device dropped");
            }
        }
        // Don't join here — drop can run mid-teardown and must never block
        // the runtime. The worker exits on the next cycle tick. A clean
        // stop goes through `shutdown()` instead, which DOES join (after
        // failsafe) and reports whether the worker's final zero-output
        // exchange was acknowledged; a join alone does not say so.
    }
}

#[async_trait]
impl IoDevice for RealEthercat {
    fn axis_capture_handle(&self) -> Option<Arc<dyn AxisCapture>> {
        self.capture
            .clone()
            .map(|handle| handle as Arc<dyn AxisCapture>)
    }

    fn sdo_upload_handle(&self) -> Option<Arc<dyn iocore::sdo::SdoUpload>> {
        Some(self.sdo.clone())
    }
    fn cycle_period(&self) -> Option<Duration> {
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
        }
        Ok(())
    }
    fn name(&self) -> &str {
        &self.name
    }

    /// `false` once the cyclic worker has seen `UNHEALTHY_AFTER_TX_ERRORS`
    /// consecutive `tx_rx` failures (cable pulled, slave dropped off,
    /// watchdog tripped); `true` again after the first good exchange.
    /// While unhealthy the PDI mirror serves last-known inputs.
    fn is_healthy(&self) -> bool {
        // RTSO-HOLD-0731: a dead worker (DoneGuard flips `stopped` on every
        // exit path, panic included) used to freeze `healthy` at its last
        // value forever — only `record_failure` could clear it, and a dead
        // thread never calls it. Reported observable only; nothing gates
        // control flow on this.
        self.healthy.load(Ordering::Relaxed)
            && !self.stopped.load(Ordering::Relaxed)
            && !self.cycle.as_ref().is_some_and(|c| c.is_faulted())
            // A poisoned mirror means the scan thread died mid-write; the
            // worker is holding the outputs at zero (`lock_pdi_for_cycle`),
            // so the device is not under control of the program.
            && !self.pdi.is_poisoned()
    }

    async fn read_channel(&mut self, channel: &str) -> Result<ChannelValue, IoError> {
        // Gear parameter / feedback channels live in the lock-free shared
        // params, not the PDI.
        if let Some(v) = self.gear_routing.read(channel) {
            return Ok(v);
        }
        let meta = self
            .channels
            .get(channel)
            .ok_or_else(|| IoError::UnknownChannel(channel.into()))?
            .clone();
        // When scan_sync holds a staged snapshot, read straight from it without
        // acquiring the shared PDI mutex (avoids blocking the RT cyclic worker).
        let read_from = |pdi: &PdiMirror| -> Result<ChannelValue, IoError> {
            let map = match meta.direction {
                EthercatPdoDirection::TxPdo => &pdi.inputs,
                EthercatPdoDirection::RxPdo => &pdi.outputs,
            };
            let buffer = map.get(&meta.slave_index).ok_or_else(|| {
                IoError::Transport(format!(
                    "slave_index={} not present in discovered bus",
                    meta.slave_index
                ))
            })?;
            bits::read_value(
                buffer,
                meta.pdi_byte_offset as usize,
                meta.pdi_bit_offset,
                meta.bit_length,
                meta.data_type,
            )
        };
        if let Some((_, image)) = &self.staged {
            return read_from(image);
        }
        let pdi = self.pdi.lock().expect("pdi mirror poisoned");
        read_from(&pdi)
    }

    async fn write_channel(&mut self, channel: &str, value: ChannelValue) -> Result<(), IoError> {
        if self.outputs_inhibited.load(Ordering::Acquire) {
            return Err(IoError::Transport(
                "ethercat ordinary outputs are inhibited".into(),
            ));
        }
        // Gear parameter channels route into the lock-free shared params
        // the cyclic loop reads each tick — never into PDI bytes.
        if let Some(res) = self.gear_routing.write(channel, &value) {
            return res;
        }
        let meta = self
            .channels
            .get(channel)
            .ok_or_else(|| IoError::UnknownChannel(channel.into()))?
            .clone();
        if meta.direction == EthercatPdoDirection::TxPdo {
            return Err(IoError::TypeMismatch {
                channel: channel.into(),
                value,
            });
        }
        let write_into = |image: &mut PdiMirror| -> Result<(), IoError> {
            let buffer = image.outputs.get_mut(&meta.slave_index).ok_or_else(|| {
                IoError::Transport(format!(
                    "slave_index={} not present in discovered bus",
                    meta.slave_index
                ))
            })?;
            bits::write_value(
                buffer,
                meta.pdi_byte_offset as usize,
                meta.pdi_bit_offset,
                meta.bit_length,
                meta.data_type,
                value,
            )
        };
        // In scan_sync mode, write only to the private staged image and never
        // contend on the RT cyclic worker's `self.pdi` mutex.
        if self.cycle.is_some() {
            let (_, image) = self.staged.as_mut().ok_or_else(|| {
                IoError::Protocol("scan_sync outputs require an active cycle".into())
            })?;
            return write_into(image);
        }
        let mut pdi = self.pdi.lock().expect("pdi mirror poisoned");
        write_into(&mut pdi)
    }

    fn inhibit_outputs(&mut self) {
        self.outputs_inhibited.store(true, Ordering::Release);
        if let Some(cycle) = &self.cycle {
            if !cycle.is_faulted() {
                cycle.trip("failsafe requested; restart required");
            }
        }
    }

    /// Zero the entire output PDI mirror for every discovered slave.
    /// The next cyclic tick on the worker thread copies these zeros
    /// onto the bus surface and `tx_rx`'s them out — at default cycle
    /// times that's a millisecond or two. Acceptance here does not confirm
    /// delivery; shutdown collects the worker's final exchange result.
    ///
    /// Returns `Err` when the worker has stopped or cyclic delivery is
    /// unavailable during an unhealthy bus/re-walk. The mirror is still
    /// zeroed even when transmission cannot be confirmed.
    async fn enter_failsafe(&mut self) -> Result<(), IoError> {
        self.inhibit_outputs();
        self.staged = None;
        // Gear axes first: drop every engage request so the engines fall
        // back to shadow/hold instead of re-driving targets over the
        // zeroed mirror below.
        self.gear_routing.disengage_all();
        {
            if self.pdi.is_poisoned() {
                tracing::error!(
                    device = %self.name,
                    "ethercat PDI mirror was poisoned by an earlier panic; \
                     zeroing the outputs through it anyway"
                );
            }
            let mut pdi = lock_pdi(&self.pdi);
            for buf in pdi.outputs.values_mut() {
                buf.fill(0);
            }
        }
        // Zeroing the mirror is not the failsafe — the worker's next tick
        // putting it on the wire is. A dead worker (DoneGuard flips
        // `stopped` on every exit path, panic included) means no tick will
        // ever come, so reporting Ok here would tell the caller the outputs
        // were commanded safe when nothing was sent. The SubDevices do still
        // de-energize, via their own SyncManager watchdogs once the master
        // stops transmitting — a different mechanism, on a different
        // timescale, and the operator should be told which one they got.
        // Every other adapter already reports a failsafe it could not
        // deliver; this one always said Ok.
        if self.stopped.load(Ordering::Relaxed) {
            tracing::error!(
                device = %self.name,
                "ethercat failsafe: output PDI zeroed but the cyclic worker is not running"
            );
            return Err(IoError::Transport(format!(
                "ethercat '{}': output PDI zeroed, but the cyclic worker has stopped, so no \
                 frame will carry it — the SubDevices de-energize via their own SyncManager \
                 watchdogs instead",
                self.name
            )));
        }
        if self.reinitializing.load(Ordering::Relaxed) || !self.healthy.load(Ordering::Relaxed) {
            return Err(IoError::Transport(format!(
                "ethercat '{}': output PDI zeroed, but cyclic delivery is unavailable during \
                 an unhealthy bus or re-walk/backoff; zero-output delivery unconfirmed",
                self.name
            )));
        }
        tracing::info!(device = %self.name, "ethercat output PDI zeroed for failsafe; delivery pending cyclic exchange");
        Ok(())
    }

    /// Graceful teardown: signal the cyclic worker to stop and JOIN it.
    /// After `enter_failsafe` clears the output mirror, the worker attempts
    /// one last OP exchange if it still owns a cyclic group, then maintains
    /// zero PDOs until it confirms SAFE-OP or the transition budget expires.
    /// Joining confirms resource closure independently of those receipts.
    /// Keep the thread handle through a slow drain. The edge process
    /// bounds its overall shutdown separately; the IDE may not start a
    /// replacement while this worker can still use the socket.
    async fn shutdown(&mut self) -> Result<(), IoError> {
        if self.stop_worker().await {
            tracing::info!(device = %self.name, "ethercat cyclic worker joined; socket resources drained");
        } else {
            tracing::warn!(device = %self.name, "ethercat cyclic worker did not join successfully");
            return Err(IoError::Transport(format!(
                "ethercat '{}': worker join failed; resource closure and zero-output delivery unconfirmed",
                self.name
            )));
        }
        self.shutdown_confirmation.lock().unwrap_or_else(PoisonError::into_inner).clone().map_err(|error| {
            IoError::Transport(format!(
                "ethercat '{}': worker joined and socket drained, but shutdown unconfirmed: {error}",
                self.name
            ))
        })
    }
}

/// RTSO-HOLD-0731 instrumentation: one step of the cycle-watchdog latch.
/// Pure so the stall/recover edge logic is unit-testable. Returns the new
/// `stalled` state and whether an edge (Some(true)=stalled, Some(false)=
/// recovered) should be logged this step.
fn watchdog_step(last: u64, now: u64, was_stalled: bool) -> (bool, Option<bool>) {
    if now == last && !was_stalled {
        (true, Some(true))
    } else if now != last && was_stalled {
        (false, Some(false))
    } else {
        (was_stalled, None)
    }
}

/// RTSO-HOLD-0731 instrumentation: an independent std-thread watchdog over
/// the cyclic worker's cycle counter. Deliberately uses only
/// `thread::sleep` and relaxed atomics — it must stay alive through the
/// exact failure modes it instruments (async-io reactor stall, smol
/// executor wedge, poisoned PDI mutex), so it never locks anything and
/// never touches the async runtime. At a 2 ms cycle, 1 s of zero advance
/// is 500 missed cycles — unambiguous. The 60 s heartbeat writes a
/// bus-side timeline into the journal (the 1 Hz historian only sees the
/// VM side).
#[allow(clippy::too_many_arguments)]
fn spawn_cycle_watchdog(
    name: String,
    cycles: Arc<AtomicU64>,
    input_changes: Arc<AtomicU64>,
    stopped: Arc<AtomicBool>,
    healthy: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
    reinitializing: Arc<AtomicBool>,
    reinits: Arc<AtomicU64>,
) {
    let _ = thread::Builder::new()
        .name(format!("ecwd-{name}"))
        .spawn(move || {
            let mut last = cycles.load(Ordering::Relaxed);
            let mut stalled = false;
            let mut beat: u64 = 0;
            while !shutdown.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_secs(1));
                let now = cycles.load(Ordering::Relaxed);
                let (next, edge) = watchdog_step(last, now, stalled);
                stalled = next;
                match edge {
                    // A paused counter during a bus re-walk is the fix at
                    // work, not a stall — report it as such (INFO).
                    Some(true) if reinitializing.load(Ordering::Relaxed) => tracing::warn!(
                        device = %name,
                        cycles = now,
                        reinits = reinits.load(Ordering::Relaxed),
                        "ethercat cyclic exchange paused: bus re-walk in progress"
                    ),
                    Some(true) => tracing::error!(
                        device = %name,
                        cycles = now,
                        worker_stopped = stopped.load(Ordering::Relaxed),
                        healthy = healthy.load(Ordering::Relaxed),
                        input_changes = input_changes.load(Ordering::Relaxed),
                        "ethercat cyclic worker made ZERO cycles in 1s \
                         (worker_stopped=true => thread dead; false => parked \
                         in reactor/timer — capture a stack before restarting)"
                    ),
                    Some(false) => tracing::info!(
                        device = %name,
                        cycles = now,
                        "ethercat cyclic worker advancing again"
                    ),
                    None => {}
                }
                beat += 1;
                if beat.is_multiple_of(60) {
                    tracing::info!(
                        device = %name,
                        cycles = now,
                        input_changes = input_changes.load(Ordering::Relaxed),
                        healthy = healthy.load(Ordering::Relaxed),
                        reinits = reinits.load(Ordering::Relaxed),
                        "ethercat cyclic heartbeat"
                    );
                }
                last = now;
            }
        });
}

/// Own the socket task for exactly one transport generation. Cancellation
/// must finish before the cyclic worker reports stopped: otherwise its raw
/// socket can consume the next Run's frames using the previous PDU storage.
struct SocketPump {
    task: Option<smol::Task<()>>,
    closing: Arc<AtomicBool>,
    dead: Arc<AtomicBool>,
    local_executor: Option<Arc<smol::Executor<'static>>>,
}

impl SocketPump {
    #[cfg(test)]
    fn spawn<F, E>(future: F) -> Self
    where
        F: std::future::Future<Output = Result<(), E>> + Send + 'static,
        E: std::fmt::Debug + Send + 'static,
    {
        Self::spawn_on(future, None)
    }

    fn spawn_on<F, E>(future: F, local_executor: Option<Arc<smol::Executor<'static>>>) -> Self
    where
        F: std::future::Future<Output = Result<(), E>> + Send + 'static,
        E: std::fmt::Debug + Send + 'static,
    {
        let closing = Arc::new(AtomicBool::new(false));
        let dead = Arc::new(AtomicBool::new(false));
        struct PumpGuard {
            closing: Arc<AtomicBool>,
            dead: Arc<AtomicBool>,
        }
        impl Drop for PumpGuard {
            fn drop(&mut self) {
                if !self.closing.load(Ordering::Relaxed) {
                    self.dead.store(true, Ordering::Relaxed);
                    tracing::error!(
                        "ethercat tx_rx socket pump EXITED (return or panic) — \
                         the supervise loop will rebuild the transport"
                    );
                }
            }
        }
        let guard = PumpGuard {
            closing: closing.clone(),
            dead: dead.clone(),
        };
        let run = async move {
            let _guard = guard;
            if let Err(e) = future.await {
                tracing::error!(?e, "ethercat tx_rx task exited");
            }
        };
        let task = match &local_executor {
            Some(executor) => executor.spawn(run),
            None => smol::spawn(run),
        };
        Self {
            task: Some(task),
            closing,
            dead,
            local_executor,
        }
    }

    fn is_dead(&self) -> bool {
        self.dead.load(Ordering::Relaxed)
    }

    async fn stop(&mut self) {
        use smol::future::FutureExt;
        self.closing.store(true, Ordering::Relaxed);
        if let Some(task) = self.task.take() {
            // cancel().await also drops the socket future before returning.
            // A previously panicked pump must not unwind the worker again,
            // especially while its owner is already unwinding.
            if std::panic::AssertUnwindSafe(task.cancel())
                .catch_unwind()
                .await
                .is_err()
            {
                tracing::error!("ethercat tx_rx socket pump panic collected during teardown");
            }
            tracing::info!("ethercat tx_rx socket pump stopped; socket released");
        }
    }
}

impl Drop for SocketPump {
    fn drop(&mut self) {
        // Init errors and unwinding also need the socket ownership barrier.
        // A local task's cancellation must also be polled on this worker,
        // including when its master future returns early or unwinds.
        if let Some(executor) = self.local_executor.clone() {
            smol::block_on(executor.run(self.stop()));
        } else {
            smol::block_on(self.stop());
        }
    }
}

/// Build a freshly leaked PduStorage, MainDevice and owned TX/RX pump.
/// A dead pump needs fresh storage because PduStorage can only be split once.
fn pdi_layout_mismatch(baseline: &[SlaveDiscovery], rewalked: &[SlaveDiscovery]) -> Option<String> {
    if baseline.len() != rewalked.len() {
        return Some(format!(
            "re-walked bus has {} subdevices, baseline had {}",
            rewalked.len(),
            baseline.len()
        ));
    }
    for (b, r) in baseline.iter().zip(rewalked.iter()) {
        if b.input_bytes != r.input_bytes || b.output_bytes != r.output_bytes {
            return Some(format!(
                "slave {} PDI layout changed across re-walk: found in={}B out={}B, baseline in={}B out={}B",
                r.index, r.input_bytes, r.output_bytes, b.input_bytes, b.output_bytes
            ));
        }
    }
    None
}

fn build_transport(
    nic: &str,
    dc_static_sync_iterations: u32,
    local_executor: Option<Arc<smol::Executor<'static>>>,
) -> Result<(Arc<MainDevice<'static>>, SocketPump), String> {
    let storage_ptr: *mut Storage = Box::into_raw(Box::new(Storage::new()));
    // SAFETY: `storage_ptr` stays leaked for `'static` on the Ok path; on any
    // Err path below, every value borrowing from `storage` (`tx`, `rx`,
    // `pdu_loop`, `maindevice`) is explicitly dropped before reclaiming the Box.
    let storage: &'static Storage = unsafe { &*storage_ptr };
    let (tx, rx, pdu_loop) = match storage.try_split() {
        Ok(parts) => parts,
        Err(_) => {
            // SAFETY: `try_split` failed, so no live references escape.
            unsafe { drop(Box::from_raw(storage_ptr)) };
            return Err("PduStorage split failed on a freshly leaked storage".to_string());
        }
    };
    let maindevice = Arc::new(MainDevice::new(
        pdu_loop,
        Timeouts {
            wait_loop_delay: Duration::from_millis(2),
            mailbox_response: Duration::from_millis(1000),
            ..Default::default()
        },
        MainDeviceConfig {
            dc_static_sync_iterations,
            ..MainDeviceConfig::default()
        },
    ));
    let tx_rx = match ethercrab::std::tx_rx_task(nic, tx, rx) {
        Ok(task) => task,
        Err(e) => {
            drop(maindevice);
            // SAFETY: `tx`, `rx` were consumed/dropped by `tx_rx_task`, and
            // `maindevice` (holding `pdu_loop`) was dropped above.
            unsafe { drop(Box::from_raw(storage_ptr)) };
            return Err(format!(
                "tx_rx_task on {nic}: {e} (need CAP_NET_RAW + real NIC)"
            ));
        }
    };
    let pump = SocketPump::spawn_on(async move { tx_rx.await.map(|_| ()) }, local_executor);
    Ok((maindevice, pump))
}

/// RTSO-HOLD-0731 fix: backoff before the Nth consecutive failed bus
/// re-walk. Attempt 0 (the walk right after a demotion) is immediate —
/// the common case is a bus that is back and just needs the ESM walk.
fn reinit_backoff(attempt: u64) -> Duration {
    match attempt {
        0 => Duration::ZERO,
        1 => Duration::from_secs(1),
        2 => Duration::from_secs(2),
        3 => Duration::from_secs(4),
        _ => Duration::from_secs(5),
    }
}

/// A partial bus cannot pass the topology check after a full re-walk.
/// Probe it with the same read-only BRD(Type) census EtherCrab uses at
/// init, before resetting/configuring any surviving slaves. This avoids
/// repeated expensive failed walks while part of the bus is powered off.
/// A matching count is only permission to try the full walk; its identity
/// and OP checks remain mandatory. It does not establish bus health.
async fn probe_rewalk_topology(
    maindevice: &MainDevice<'_>,
    expected_subdevices: usize,
) -> Result<(), String> {
    let started = Instant::now();
    let result = ethercrab::Command::brd(ethercrab::RegisterAddress::Type.into())
        .with_wkc(expected_subdevices as u16)
        .receive::<u8>(maindevice)
        .await
        .map(|_| ())
        .map_err(|e| format!("re-walk census (expected {expected_subdevices} subdevices): {e:?}"));
    tracing::debug!(
        expected_subdevices,
        elapsed_us = started.elapsed().as_micros() as u64,
        complete = result.is_ok(),
        "ethercat re-walk census"
    );
    result
}

/// RTSO-HOLD-0731 fix: shared failure handling for every step of the bus
/// walk. First-init failures abort connect exactly as before (caller must
/// `return`); re-walk failures log and retry (caller must `continue`).
/// Returns TRUE when the caller should abort.
fn walk_fail(
    first_init: bool,
    init_tx: &mpsc::SyncSender<InitResult>,
    attempt: &mut u64,
    msg: String,
) -> bool {
    if first_init {
        let _ = init_tx.send(InitResult::Err(msg));
        return true;
    }
    *attempt += 1;
    tracing::warn!(
        attempt = *attempt,
        error = %msg,
        "ethercat bus re-walk step failed; backing off before retry"
    );
    false
}

/// Health bookkeeping for one failed cyclic exchange. Exactly one ERROR
/// per outage (when the threshold is crossed); WARN before that, DEBUG
/// for the repeats while already unhealthy (a dead bus at a 1 ms cycle
/// would otherwise log a thousand lines a second).
fn note_txrx_failure<E: std::fmt::Debug>(health: &mut HealthTracker, error: &E) {
    match health.record_failure() {
        HealthTransition::BecameUnhealthy => {
            tracing::error!(
                ?error,
                consecutive_failures = health.consecutive_failures(),
                "ethercat unhealthy: cyclic tx_rx failing; inputs frozen at last-known values"
            );
        }
        _ if health.is_healthy() => tracing::warn!(?error, "ethercat tx_rx failed"),
        _ => tracing::debug!(?error, "ethercat tx_rx still failing"),
    }
}

/// RTSO-HOLD-0731 instrumentation: edge-triggered AL-state/WKC logging.
/// The per-cycle `TxRxResponse` already carries every subdevice's AL state
/// and the group working counter; steady state was silently discarding
/// them. Logs one INFO baseline, then one ERROR per change (including the
/// recovery back). Flap suppressor: first 10 edges verbatim, then every
/// 1000th, with the running edge count so nothing is lost statistically.
/// Returns true when this call logged an edge (callers may fetch AL codes).
fn note_bus_shape(
    prev: &mut Option<(Vec<ethercrab::SubDeviceState>, u16)>,
    edges: &mut u64,
    states: &[ethercrab::SubDeviceState],
    wkc: u16,
) -> bool {
    match prev {
        None => {
            tracing::info!(
                ?states,
                wkc,
                "ethercat bus shape baseline (per-slave AL state + WKC)"
            );
            *prev = Some((states.to_vec(), wkc));
            false
        }
        Some((ps, pw)) if ps.as_slice() != states || *pw != wkc => {
            *edges += 1;
            let log_it = *edges <= 10 || edges.is_multiple_of(1000);
            if log_it {
                tracing::error!(
                    prev_states = ?ps,
                    new_states = ?states,
                    prev_wkc = *pw,
                    new_wkc = wkc,
                    edge = *edges,
                    "ethercat bus shape CHANGED mid-run (AL demotion/promotion or WKC step)"
                );
            }
            *prev = Some((states.to_vec(), wkc));
            log_it
        }
        _ => false,
    }
}

/// The entire ethercrab session lives inside this function — bus walk,
/// state-machine transition to OP, and the cyclic exchange loop. Runs on
/// its own thread under `smol::block_on` to drive `async-io`.
#[allow(clippy::too_many_arguments)]
fn smol_main(
    nic: &str,
    cycle_us: u32,
    dc_sync: EthercatDcSync,
    dc_static_sync_iterations: u32,
    slaves: &[EthercatSlave],
    shared: WorkerShared,
    init_tx: mpsc::SyncSender<InitResult>,
) {
    let WorkerShared {
        capture,
        cycle,
        rt_priority,
        sdo_rx,
        verify_init_sdo,
        pdi,
        outputs_inhibited,
        shutdown,
        stopped,
        healthy,
        shutdown_confirmation,
        pdi_poisoned,
        cycles,
        input_changes,
        reinitializing,
        reinits,
        mut engines,
    } = shared;
    // Flip `stopped` AND trip any `scan_sync` cycle gate on EVERY exit path
    // (init failure, panic unwind, or normal loop end) so `begin_cycle().await`
    // can never deadlock waiting on a dead worker.
    struct DoneGuard {
        stopped: Arc<AtomicBool>,
        cycle: Option<Arc<crate::cycle::Gate<PdiMirror>>>,
    }
    impl Drop for DoneGuard {
        fn drop(&mut self) {
            self.stopped.store(true, Ordering::Release);
            if let Some(clock) = &self.cycle {
                if !clock.is_faulted() {
                    clock.trip("ethercat cyclic worker stopped");
                }
            }
        }
    }
    let executor = Arc::new(smol::Executor::new());
    let run_local = cfg!(target_os = "linux") && cycle.is_some();
    let local_pump = run_local.then(|| executor.clone());
    let _done = DoneGuard {
        stopped: stopped.clone(),
        cycle: cycle.clone(),
    };

    let nic_owned = nic.to_string();
    let master = std::pin::pin!(async move {
        // Own and drain each pump before replacing its transport or reporting
        // the worker stopped. Synchronized pumps run on this worker's executor.
        let (mut maindevice, mut pump) =
            match build_transport(&nic_owned, dc_static_sync_iterations, local_pump.clone()) {
                Ok(m) => m,
                Err(msg) => {
                    let _ = init_tx.send(InitResult::Err(msg));
                    return;
                }
            };
        // Socket registration has initialized the shared reactor and its
        // helper thread. Only this worker receives the opt-in scheduling
        // policy, including during the startup exchanges.
        let mut timer = match crate::cycle_timer::CycleTimer::new(cycle.is_some(), rt_priority) {
            Ok(timer) => timer,
            Err(error) => {
                let _ = init_tx.send(InitResult::Err(format!(
                    "configure EtherCAT cycle timer: {error}"
                )));
                return;
            }
        };

        // ===== RTSO-HOLD-0731 fix: supervised re-walk loop =====
        // Everything from bus enumeration through the cyclic exchange sits
        // inside this loop. The first iteration keeps the original connect
        // semantics (InitResult handshake, abort on failure). When the
        // cyclic loop detects any subdevice out of OP it breaks back here
        // and the whole walk re-runs — bus enumeration, init SDO writes
        // (0x6060 = 8 and any PDO remap, which a power-cycled slave has
        // lost), PDO dump, DC config, OP transition — exactly what a
        // process restart used to be needed for. ethercrab's init calls
        // reset_subdevices(), which forces every slave to INIT first, so
        // a SAFE-OP+ERROR latch is cleared by the walk itself.
        let mut first_init = true;
        let mut reinit_attempt: u64 = 0;
        // Set after the first successful walk; re-walks must match the exact
        // discovered topology (count, vendor/product identity, AND PDI byte
        // extents), catching both wildcard configs (`vendor_id == 0`) and
        // swapped/reconfigured slaves.
        let mut baseline_discovered: Option<Vec<SlaveDiscovery>> = None;
        let mut health = HealthTracker::with_flag(UNHEALTHY_AFTER_TX_ERRORS, healthy.clone());
        'supervise: loop {
            if shutdown.load(Ordering::Relaxed) {
                break;
            }
            if !first_init {
                reinitializing.store(true, Ordering::Relaxed);
                reinits.fetch_add(1, Ordering::Relaxed);
                let delay = reinit_backoff(reinit_attempt);
                if !delay.is_zero() {
                    tracing::info!(
                        attempt = reinit_attempt,
                        delay_ms = delay.as_millis() as u64,
                        "ethercat re-walk backoff"
                    );
                    let mut waited = Duration::ZERO;
                    while waited < delay {
                        if shutdown.load(Ordering::Relaxed) {
                            break 'supervise;
                        }
                        smol::Timer::after(Duration::from_millis(100)).await;
                        waited += Duration::from_millis(100);
                    }
                }
            }

            if pump.is_dead() {
                tracing::error!(
                    "rebuilding ethercat transport after pump death \
                     (fresh PduStorage + MainDevice + pump)"
                );
                pump.stop().await;
                match build_transport(&nic_owned, dc_static_sync_iterations, local_pump.clone()) {
                    Ok((m, replacement)) => {
                        maindevice = m;
                        pump = replacement;
                    }
                    Err(msg) => {
                        if walk_fail(first_init, &init_tx, &mut reinit_attempt, msg) {
                            return;
                        }
                        continue 'supervise;
                    }
                }
            }

            // Read-only census first: do not reset surviving slaves when
            // the known topology is absent. Backoff/shutdown handling is
            // identical to a failed walk, and health stays unhealthy.
            if let Some(baseline) = &baseline_discovered {
                if let Err(msg) = probe_rewalk_topology(&maindevice, baseline.len()).await {
                    walk_fail(false, &init_tx, &mut reinit_attempt, msg);
                    continue 'supervise;
                }
                tracing::info!("ethercat complete topology observed; starting full re-walk");
            }

            // Walk the bus and assign each SubDevice an auto-increment address.
            let mut group = match maindevice
                .init_single_group::<MAX_SUBDEVICES, PDI_LEN>(ethercat_now)
                .await
            {
                Ok(g) => g,
                Err(e) => {
                    if walk_fail(
                        first_init,
                        &init_tx,
                        &mut reinit_attempt,
                        format!("init_single_group: {e:?}"),
                    ) {
                        return;
                    }
                    continue 'supervise;
                }
            };

            // Early bus census: log every SubDevice's identity *now*, in PRE-OP,
            // before any init_sdo / PDO / OP step that a non-matching device can
            // abort (e.g. a coupler with no 0x6060, or one that rejects the CoE
            // 0x1600 PDO-assign). This makes `cs get edges/<n>/scan` work as a pure
            // discovery probe against unknown hardware: you always see what's on
            // the wire, even when the configured device can't reach OP.
            for (pos, sd) in group.iter(&maindevice).enumerate() {
                let id = sd.identity();
                tracing::info!(
                    slave = pos,
                    sd_name = %sd.name(),
                    vendor = format!("{:#010x}", id.vendor_id),
                    product = format!("{:#010x}", id.product_id),
                    revision = format!("{:#010x}", id.revision),
                    serial = format!("{:#010x}", id.serial),
                    "bus census (PRE-OP)"
                );
            }

            // RTSO-HOLD-0731 fix: a re-walk must never accept a bus that
            // does not match the one connect() validated. ethercrab's
            // init returns Ok on an EMPTY bus (BRD WKC 0), and re-walk
            // iterations bypass connect-time validation entirely —
            // without this guard a vanished or swapped bus would
            // "succeed" straight back into the silent-lie failure mode
            // this loop exists to kill. A changed bus keeps retrying
            // until the expected composition returns (or the process is
            // restarted against a new config).
            let found_subdevices = group.iter(&maindevice).count();
            if let Some(baseline) = &baseline_discovered {
                if found_subdevices != baseline.len() {
                    if walk_fail(
                        first_init,
                        &init_tx,
                        &mut reinit_attempt,
                        format!(
                            "re-walked bus has {found_subdevices} subdevices, expected {}",
                            baseline.len()
                        ),
                    ) {
                        return;
                    }
                    continue 'supervise;
                }
                let mut identity_mismatch: Option<String> = None;
                for (pos, sd) in group.iter(&maindevice).enumerate() {
                    let id = sd.identity();
                    let expected = &baseline[pos];
                    if id.vendor_id != expected.vendor_id || id.product_id != expected.product_id {
                        identity_mismatch = Some(format!(
                            "slave {pos} identity changed across re-walk: \
                             found {:#010x}/{:#010x}, baseline {:#010x}/{:#010x}",
                            id.vendor_id, id.product_id, expected.vendor_id, expected.product_id
                        ));
                        break;
                    }
                    if let Some(cfg) = slaves.iter().find(|s| s.index == pos as u16) {
                        let vendor_bad = cfg.vendor_id != 0 && id.vendor_id != cfg.vendor_id;
                        let product_bad = cfg.product_id != 0 && id.product_id != cfg.product_id;
                        if vendor_bad || product_bad {
                            identity_mismatch = Some(format!(
                                "slave {pos} identity mismatch across re-walk: \
                                 found {:#010x}/{:#010x}, configured {:#010x}/{:#010x}",
                                id.vendor_id, id.product_id, cfg.vendor_id, cfg.product_id
                            ));
                            break;
                        }
                    }
                }
                if let Some(msg) = identity_mismatch {
                    if walk_fail(first_init, &init_tx, &mut reinit_attempt, msg) {
                        return;
                    }
                    continue 'supervise;
                }
            }

            // Per-SubDevice startup SDO writes (PRE-OP, mailboxes are up).
            // Runs before the PDO-mapping dump below so the logged layout
            // reflects any remapping done here. A failed write aborts init:
            // these are things like 0x6060 = 8 (CSP) — silently running a
            // drive in the wrong mode is worse than not starting.
            for (pos, sd) in group.iter(&maindevice).enumerate() {
                if shutdown.load(Ordering::Relaxed) {
                    break 'supervise;
                }
                let Some(cfg) = slaves.iter().find(|s| s.index == pos as u16) else {
                    continue;
                };
                if verify_init_sdo {
                    for cmd in crate::sdo::final_assignments(&cfg.init_sdo) {
                        if shutdown.load(Ordering::Relaxed) {
                            break 'supervise;
                        }
                        let result = sd
                            .sdo_read::<crate::sdo::Scalar>(cmd.index, cmd.sub_index)
                            .await;
                        match result {
                            Ok(raw) if crate::sdo::matches_init(&raw, cmd) => tracing::info!(
                                slave = pos,
                                index = cmd.index,
                                subindex = cmd.sub_index,
                                "init sdo verified; no download"
                            ),
                            result => {
                                let detail = match result {
                                    Ok(raw) => format!(
                                        "got {:?}, expected {} ({} bits)",
                                        raw.0, cmd.value, cmd.bits
                                    ),
                                    Err(e) => format!("{e:?}"),
                                };
                                if walk_fail(first_init, &init_tx, &mut reinit_attempt, format!("init SDO verification failed on slave {pos} {:#06x}:{}: {detail}", cmd.index, cmd.sub_index)) { return; }
                                continue 'supervise;
                            }
                        }
                    }
                    continue;
                }
                for cmd in &cfg.init_sdo {
                    if shutdown.load(Ordering::Relaxed) {
                        break 'supervise;
                    }
                    let res = match cmd.bits {
                        8 => {
                            sd.sdo_write(cmd.index, cmd.sub_index, cmd.value as u8)
                                .await
                        }
                        16 => {
                            sd.sdo_write(cmd.index, cmd.sub_index, cmd.value as u16)
                                .await
                        }
                        // validate_init_sdo limited bits to {8, 16, 32}.
                        _ => {
                            sd.sdo_write(cmd.index, cmd.sub_index, cmd.value as u32)
                                .await
                        }
                    };
                    match res {
                        Ok(()) => tracing::info!(
                            slave = pos,
                            obj = format!("{:#06x}:{:02x}", cmd.index, cmd.sub_index),
                            value = cmd.value,
                            bits = cmd.bits,
                            "init sdo write"
                        ),
                        Err(e) => {
                            if walk_fail(
                            first_init,
                            &init_tx,
                            &mut reinit_attempt,
                            format!(
                                "init sdo write {:#06x}:{:02x} = {} ({} bits) on slave {pos}: {e:?}",
                                cmd.index, cmd.sub_index, cmd.value, cmd.bits
                            ),
                        ) {
                            return;
                        }
                            continue 'supervise;
                        }
                    }
                }
            }

            // One-time: read + log the CoE PDO mapping (0x1C12 RxPDO-assign /
            // 0x1C13 TxPDO-assign -> 0x16xx / 0x1Axx entries). Surfaces the exact
            // byte offset of controlword / target_velocity / statusword / etc. in
            // the logs, so iomap channels are configured off the real layout
            // rather than guessed. Reads happen in PRE-OP where CoE is available.
            for sd in group.iter(&maindevice) {
                if shutdown.load(Ordering::Relaxed) {
                    break 'supervise;
                }
                for (assign, dir) in [(0x1C12u16, "out/rxpdo"), (0x1C13u16, "in/txpdo")] {
                    let count: u8 = sd.sdo_read(assign, 0u8).await.unwrap_or(0);
                    let mut bit_off: u32 = 0;
                    for i in 1..=count {
                        let pdo: u16 = match sd.sdo_read(assign, i).await {
                            Ok(v) => v,
                            Err(_) => continue,
                        };
                        let entries: u8 = sd.sdo_read(pdo, 0u8).await.unwrap_or(0);
                        for j in 1..=entries {
                            let entry: u32 = match sd.sdo_read(pdo, j).await {
                                Ok(v) => v,
                                Err(_) => continue,
                            };
                            let obj = (entry >> 16) as u16;
                            let sub = ((entry >> 8) & 0xff) as u8;
                            let bits = (entry & 0xff) as u8;
                            tracing::info!(
                                dir,
                                pdo = format!("{pdo:#06x}"),
                                obj = format!("{obj:#06x}:{sub:02x}"),
                                bits,
                                byte = bit_off / 8,
                                "pdo entry"
                            );
                            bit_off += bits as u32;
                        }
                    }
                }
            }

            let sync0 = Duration::from_micros(cycle_us as u64);

            // Effective DC mode per SubDevice: per-slave override if listed in
            // the config, else the device-level default. The bus takes the DC
            // path when any SubDevice ends up Sync0 — SubDevices left Off
            // aren't flagged, and ethercrab's configure_dc_sync skips unflagged
            // ones, so plain IO couplers free-run inside a DC bus.
            let effective_dc = |pos: u16| {
                slaves
                    .iter()
                    .find(|s| s.index == pos)
                    .and_then(|s| s.dc_sync)
                    .unwrap_or(dc_sync)
            };
            let subdevice_count = group.iter(&maindevice).count() as u16;
            let bus_dc = if (0..subdevice_count).any(|p| effective_dc(p) == EthercatDcSync::Sync0) {
                EthercatDcSync::Sync0
            } else {
                EthercatDcSync::Off
            };

            if cycle.is_some() && bus_dc != EthercatDcSync::Sync0 {
                if let Some(clock) = &cycle {
                    clock.trip("scan_sync has no effective SYNC0 slave");
                }
                walk_fail(
                    first_init,
                    &init_tx,
                    &mut reinit_attempt,
                    "scan_sync has no effective SYNC0 slave".into(),
                );
                return;
            }

            match bus_dc {
                EthercatDcSync::Sync0 => {
                    // Servo drives (e.g. Inovance SV660N) need DC SYNC0 to
                    // reach OP. Flag SYNC0 on the SubDevices that want it,
                    // configure the group DC, then *request* OP and cycle
                    // tx_rx_dc until all OP — a blocking into_op() doesn't pump
                    // PDI, so the drive's SyncManager watchdog would trip
                    // during SAFE-OP -> OP.
                    for (pos, mut subdevice) in group.iter_mut(&maindevice).enumerate() {
                        if effective_dc(pos as u16) == EthercatDcSync::Sync0 {
                            subdevice.set_dc_sync(DcSync::Sync0);
                        }
                    }
                    let group = match group.into_pre_op_pdi(&maindevice).await {
                        Ok(g) => g,
                        Err(e) => {
                            if walk_fail(
                                first_init,
                                &init_tx,
                                &mut reinit_attempt,
                                format!("into_pre_op_pdi (PRE-OP+PDI): {e:?}"),
                            ) {
                                return;
                            }
                            continue 'supervise;
                        }
                    };
                    let group = match group
                        .configure_dc_sync(
                            &maindevice,
                            DcConfiguration {
                                // Start SYNC0 100ms out; period = the cycle; send
                                // data half-way through the cycle.
                                start_delay: Duration::from_millis(100),
                                sync0_period: sync0,
                                sync0_shift: sync0 / 2,
                            },
                        )
                        .await
                    {
                        Ok(g) => g,
                        Err(e) => {
                            if walk_fail(
                                first_init,
                                &init_tx,
                                &mut reinit_attempt,
                                format!("configure_dc_sync: {e:?}"),
                            ) {
                                return;
                            }
                            continue 'supervise;
                        }
                    };
                    let group = match group.request_into_op(&maindevice).await {
                        Ok(g) => g,
                        Err(e) => {
                            if walk_fail(
                                first_init,
                                &init_tx,
                                &mut reinit_attempt,
                                format!("request_into_op (-> request OP): {e:?}"),
                            ) {
                                return;
                            }
                            continue 'supervise;
                        }
                    };

                    // Capture discovery before confirming OP so the topology is
                    // visible even if OP never settles.
                    let discovered = capture_discovery!(group, maindevice, pdi, pdi_poisoned);
                    if let Some(baseline) = &baseline_discovered {
                        if let Some(mismatch) = pdi_layout_mismatch(baseline, &discovered) {
                            if walk_fail(first_init, &init_tx, &mut reinit_attempt, mismatch) {
                                return;
                            }
                            continue 'supervise;
                        }
                    }
                    let layout: Vec<(usize, usize)> = discovered
                        .iter()
                        .map(|d| (usize::from(d.input_bytes), usize::from(d.output_bytes)))
                        .collect();
                    let expected_wkc = final_exchange_wkc(&layout, true);
                    let pdi_bytes: usize = discovered
                        .iter()
                        .map(|d| usize::from(d.input_bytes) + usize::from(d.output_bytes))
                        .sum();
                    if cycle.is_some() && pdi_bytes > MAX_SYNC_PDI_BYTES {
                        walk_fail(
                            first_init,
                            &init_tx,
                            &mut reinit_attempt,
                            "scan_sync currently requires total PDI <= 1024 bytes".into(),
                        );
                        return;
                    }

                    // Pump zero outputs until OP. In synchronized mode,
                    // follow the DC phase during startup and preserve the
                    // next deadline across the transition to the scan loop.
                    let mut dc_continuity = None;
                    {
                        let deadline = std::time::Instant::now() + Duration::from_secs(10);
                        let mut reached_op = false;
                        let mut startup = DcStartup::default();
                        while !shutdown.load(Ordering::Relaxed)
                            && std::time::Instant::now() < deadline
                        {
                            let sent_at = Instant::now();
                            let next = match group.tx_rx_dc(&maindevice).await {
                                Ok(resp) => {
                                    if cycle.is_some() {
                                        let slot =
                                            resp.extra.dc_system_time / sync0.as_nanos() as u64;
                                        let next = sent_at + resp.extra.next_cycle_wait;
                                        let healthy = resp.all_op()
                                            && resp.working_counter == expected_wkc
                                            && Instant::now() < next;
                                        if startup.observe(slot, healthy) {
                                            reached_op = true;
                                            dc_continuity = Some(DcContinuity::new(
                                                next,
                                                sent_at,
                                                resp.extra.dc_system_time,
                                                sync0,
                                            ));
                                            break;
                                        }
                                        next
                                    } else if resp.all_op() {
                                        reached_op = true;
                                        break;
                                    } else {
                                        Instant::now() + sync0
                                    }
                                }
                                Err(e) => {
                                    startup = DcStartup::default();
                                    tracing::warn!(?e, "tx_rx_dc while waiting for OP");
                                    Instant::now() + sync0
                                }
                            };
                            if let Err(error) = timer.wait(next).await {
                                let message = format!("EtherCAT startup timer: {error}");
                                if let Some(clock) = &cycle {
                                    clock.trip(&message);
                                }
                                let _ =
                                    walk_fail(first_init, &init_tx, &mut reinit_attempt, message);
                                return;
                            }
                        }
                        if !reached_op {
                            if walk_fail(
                                first_init,
                                &init_tx,
                                &mut reinit_attempt,
                                "SubDevices did not establish OP/DC readiness within 10s".into(),
                            ) {
                                return;
                            }
                            continue 'supervise;
                        }
                        tracing::info!(
                            consecutive_dc_slots = startup.consecutive,
                            "all subdevices reached OP (dc=sync0)"
                        );
                    }

                    tracing::info!(
                        native_clock = timer.uses_native_clock(),
                        local_pump = local_pump.is_some(),
                        ?rt_priority,
                        "EtherCAT DC cycle timer"
                    );
                    if first_init {
                        baseline_discovered = Some(discovered.clone());
                        if init_tx.send(InitResult::Ok { discovered }).is_err() {
                            break 'supervise;
                        }
                        first_init = false;
                    } else {
                        tracing::info!(
                            attempt = reinit_attempt,
                            reinits = reinits.load(Ordering::Relaxed),
                            "ethercat bus re-walked to OP; cyclic exchange resuming"
                        );
                    }
                    reinit_attempt = 0;
                    reinitializing.store(false, Ordering::Relaxed);

                    let capture_session = capture.as_ref().and_then(|capture| {
                        let slaves = group
                            .iter(&maindevice)
                            .enumerate()
                            .map(|(index, sd)| {
                                let id = sd.identity();
                                let io = sd.io_raw();
                                SlaveIdentity {
                                    index: index as u16,
                                    name: sd.name().to_owned(),
                                    vendor_id: id.vendor_id,
                                    product_id: id.product_id,
                                    revision: Some(id.revision),
                                    serial: Some(id.serial),
                                    input_bytes: io.inputs().len() as u16,
                                    output_bytes: io.outputs().len() as u16,
                                }
                            })
                            .collect();
                        capture.open_session(expected_wkc, slaves)
                    });

                    // DC cyclic loop: tx_rx_dc keeps the reference clock synced
                    // and its CycleInfo tells us when to send the next frame
                    // (stays aligned to SYNC0). The health tracker is hoisted
                    // above the supervise loop (with_flag resets the shared
                    // flag to healthy, which must not happen mid-re-walk).
                    let mut demoted = false;
                    // Tracks whether the *previous* exchange succeeded — the gear
                    // engines read inputs captured by that exchange, so on a
                    // failed cycle they freeze (no master advance / target held)
                    // and the bus recovers without a one-cycle catch-up step.
                    let mut bus_ok = true;
                    let mut prev_shape: Option<(Vec<ethercrab::SubDeviceState>, u16)> = None;
                    let mut shape_edges: u64 = 0;
                    let mut previous_wait: Option<(Instant, Instant, Instant)> = None;
                    crate::sdo::run(&sdo_rx, &reinits, async {
                    if let Some(handoff) = &dc_continuity {
                        if let Err(error) = timer.wait(handoff.deadline).await {
                            if let Some(clock) = &cycle {
                                clock.trip("EtherCAT monotonic wait failed; restart required");
                            }
                            tracing::error!(%error, "EtherCAT cycle timer failed");
                            smol::Timer::at(handoff.deadline).await;
                        }
                    }
                    while !shutdown.load(Ordering::Relaxed) {
                        let sequence = cycles.fetch_add(1, Ordering::Relaxed) + 1;
                        let cycle_start = std::time::Instant::now();
                        let selection = if let Some(clock) = &cycle {
                            clock.consume_before(dc_continuity.as_ref().map(|d| d.send_before), |image| {
                                {
                                    let mut mirror = lock_pdi_for_cycle(&pdi, &pdi_poisoned);
                                    if let Some(image) = image { mirror.outputs.clone_from(&image.outputs); }
                                    else { for bytes in mirror.outputs.values_mut() { bytes.fill(0); } }
                                }
                                copy_outputs_to_bus!(group, maindevice, pdi, pdi_poisoned);
                            })
                        } else {
                            prepare_timer_outputs!(group, maindevice, pdi, pdi_poisoned,
                                engines, bus_ok, outputs_inhibited);
                            crate::cycle::OutputSelection::default()
                        };
                        let attempt = capture_session.as_ref().and_then(|session| {
                            let attempt = session.begin(sequence, cycle_start)?;
                            let command = group.subdevice(&maindevice, attempt.slave()).ok()
                                .and_then(|sd| attempt.command(sd.io_raw().outputs()));
                            Some((session, attempt, command))
                        });
                        let exchange_start = Instant::now();
                        let response = group.tx_rx_dc(&maindevice).await;
                        let exchange_end = Instant::now();
                        if let Some(miss) = selection.miss {
                            tracing::error!(
                                sequence = miss.sequence,
                                send_window_excess_us = miss.checked_at.saturating_duration_since(miss.send_before).as_micros() as u64,
                                selection_delay_us = miss.checked_at.saturating_duration_since(cycle_start).as_micros() as u64,
                                wake_lateness_us = dc_continuity.as_ref().map(|d| cycle_start.saturating_duration_since(d.deadline).as_micros() as u64),
                                timer_entry_margin_us = previous_wait.map(|(deadline, entered, _)| deadline.saturating_duration_since(entered).as_micros() as u64),
                                timer_entry_late_us = previous_wait.map(|(deadline, entered, _)| entered.saturating_duration_since(deadline).as_micros() as u64),
                                previous_dc_ns = dc_continuity.as_ref().map(|d| d.last_dc_ns),
                                "EtherCAT DC send window expired; zero outputs selected"
                            );
                        }
                        if let Some((session, attempt, command)) = attempt {
                            let reply = match &response {
                                Ok(resp) => {
                                    let all_op = resp.all_op();
                                    // EtherCrab's receive buffer can still contain prior
                                    // bytes if the LRW wasn't fully acknowledged.
                                    let feedback = if all_op && resp.working_counter == expected_wkc {
                                        group.subdevice(&maindevice, attempt.slave()).ok()
                                            .and_then(|sd| attempt.feedback(sd.io_raw().inputs()))
                                    } else {
                                        None
                                    };
                                    Reply::Received {
                                        dc_ns: resp.extra.dc_system_time,
                                        wkc: resp.working_counter,
                                        all_op,
                                        feedback,
                                    }
                                }
                                Err(ethercrab::error::Error::Timeout(_)) => Reply::Timeout,
                                Err(_) => Reply::Failed,
                            };
                            session.finish(attempt, exchange_start, exchange_end, selection.ticket, command, reply);
                        }
                        if let Some((deadline, wait_start, previous_exchange_end)) = previous_wait {
                            let late = cycle_start.saturating_duration_since(deadline);
                            if late >= sync0 {
                                tracing::error!(
                                    late_us = late.as_micros() as u64,
                                    timer_entry_margin_us = deadline.saturating_duration_since(wait_start).as_micros() as u64,
                                    timer_entry_late_us = wait_start.saturating_duration_since(deadline).as_micros() as u64,
                                    previous_rx_to_timer_us = wait_start.duration_since(previous_exchange_end).as_micros() as u64,
                                    pre_exchange_us = exchange_start.duration_since(cycle_start).as_micros() as u64,
                                    exchange_us = exchange_end.duration_since(exchange_start).as_micros() as u64,
                                    native_clock = timer.uses_native_clock(),
                                    "EtherCAT bus cycle resumed after a missed deadline"
                                );
                            }
                        }
                        let next_wait = match response {
                            Ok(resp) => {
                                if let Some(clock) = &cycle {
                                    observe_dc_exchange(clock, &mut dc_continuity, cycle_start,
                                        resp.extra.dc_system_time, cycle_start + resp.extra.next_cycle_wait);
                                    if resp.working_counter != expected_wkc || !resp.all_op() {
                                        clock.trip("unexpected WKC or bus left OP; restart required");
                                    }
                                    if clock.is_faulted() {
                                        for bytes in lock_pdi_for_cycle(&pdi, &pdi_poisoned).outputs.values_mut() { bytes.fill(0); }
                                    }
                                }
                                let edge = note_bus_shape(
                                    &mut prev_shape,
                                    &mut shape_edges,
                                    &resp.subdevice_states,
                                    resp.working_counter,
                                );
                                if edge {
                                    // Why did it demote? Fetch the AL status code
                                    // for every non-OP subdevice. Edge cycles only
                                    // (1-2 extra PDUs, can push this one cycle past
                                    // its 2 ms slot — accepted: the edge IS the
                                    // diagnostic moment).
                                    for (i, st) in resp.subdevice_states.iter().enumerate() {
                                        if *st != ethercrab::SubDeviceState::Op {
                                            let sd = group.subdevice(&maindevice, i);
                                            match sd {
                                                Ok(sd) => match sd.status().await {
                                                    Ok((state, code)) => tracing::error!(
                                                        slave = i,
                                                        ?state,
                                                        ?code,
                                                        "AL status code for demoted subdevice"
                                                    ),
                                                    // A demoted slave with its AL error
                                                    // flag set surfaces the code through
                                                    // state()'s Err path (ethercrab wraps
                                                    // it in Error::SubDevice) — that IS
                                                    // the answer, not a read failure.
                                                    // Seen live 2026-08-27: SafeOp slaves
                                                    // reported SyncManagerWatchdog /
                                                    // SynchronizationError this way.
                                                    Err(ethercrab::error::Error::SubDevice(
                                                        code,
                                                    )) => {
                                                        tracing::error!(
                                                        slave = i,
                                                        ?code,
                                                        "AL status code for demoted subdevice (AL error flag set)"
                                                    )
                                                    }
                                                    Err(e) => tracing::warn!(
                                                        slave = i,
                                                        ?e,
                                                        "AL status code read failed"
                                                    ),
                                                },
                                                Err(e) => tracing::warn!(
                                                    slave = i,
                                                    ?e,
                                                    "subdevice ref for AL code failed"
                                                ),
                                            }
                                        }
                                    }
                                }
                                let wkc_ok = resp.working_counter == expected_wkc;
                                if wkc_ok {
                                    // Capture inputs only when every expected LRW
                                    // participant acknowledged the exchange.
                                    copy_inputs_from_bus!(
                                        group,
                                        maindevice,
                                        pdi,
                                        pdi_poisoned,
                                        input_changes
                                    );
                                }
                                if resp
                                    .subdevice_states
                                    .iter()
                                    .any(|s| *s != ethercrab::SubDeviceState::Op)
                                {
                                    // The RTSO-HOLD-0731 mechanism: exchange
                                    // still succeeds but the slave no longer
                                    // applies outputs. Leave the cyclic loop
                                    // and re-walk instead of exchanging with
                                    // a bus that silently ignores us.
                                    if let Some(clock) = &cycle { clock.trip("bus left OP; restart required"); }
                                    healthy.store(false, Ordering::Relaxed);
                                    demoted = true;
                                    break;
                                }
                                if !wkc_ok {
                                    note_txrx_failure(
                                        &mut health,
                                        &format!(
                                            "working counter {} != expected {}",
                                            resp.working_counter, expected_wkc
                                        ),
                                    );
                                    bus_ok = false;
                                } else {
                                    if health.record_success() == HealthTransition::Recovered {
                                        tracing::info!(
                                            "ethercat recovered; cyclic exchange running again"
                                        );
                                    }
                                    bus_ok = true;
                                }
                                if let Some(clock) = &cycle {
                                    let image = lock_pdi_for_cycle(&pdi, &pdi_poisoned).clone();
                                    if pdi_poisoned.load(Ordering::Relaxed) {
                                        clock.trip("PDI mirror poisoned; restart required");
                                    }
                                    let deadline = cycle_start + resp.extra.next_cycle_wait;
                                    clock.publish(image, deadline);
                                    let publish_time = Instant::now();
                                    if publish_time >= deadline {
                                        tracing::error!(
                                            exchange_us = exchange_end.duration_since(exchange_start).as_micros() as u64,
                                            pre_exchange_us = exchange_start.duration_since(cycle_start).as_micros() as u64,
                                            rx_to_publish_us = publish_time.duration_since(exchange_end).as_micros() as u64,
                                            budget_us = resp.extra.next_cycle_wait.as_micros() as u64,
                                            "EtherCAT exchange exhausted the next ticket deadline"
                                        );
                                    }
                                }
                                resp.extra.next_cycle_wait
                            }
                            Err(e) => {
                                if let Some(clock) = &cycle {
                                    clock.trip("bus exchange failed; restart required");
                                    for bytes in lock_pdi_for_cycle(&pdi, &pdi_poisoned).outputs.values_mut() { bytes.fill(0); }
                                }
                                note_txrx_failure(&mut health, &e);
                                if pump.is_dead() {
                                    // A dead pump cannot recover by retrying
                                    // tx_rx — leave for a transport rebuild.
                                    healthy.store(false, Ordering::Relaxed);
                                    demoted = true;
                                    break;
                                }
                                bus_ok = false;
                                sync0
                            }
                        };
                        let deadline = cycle_start + next_wait;
                        previous_wait = cycle.as_ref().map(|_| (deadline, Instant::now(), exchange_end));
                        if let Err(error) = timer.wait(deadline).await {
                            if let Some(clock) = &cycle {
                                clock.trip("EtherCAT monotonic wait failed; restart required");
                            }
                            tracing::error!(%error, "EtherCAT cycle timer failed");
                            smol::Timer::at(deadline).await;
                        }
                    }
                    }, |address| crate::sdo::read(group.subdevice(&maindevice, usize::from(address.slave)), address)).await;
                    if let Some(session) = &capture_session {
                        session.close(if demoted && !shutdown.load(Ordering::Relaxed) {
                            EndReason::BusSessionEnded
                        } else {
                            EndReason::WorkerStopped
                        });
                    }
                    if demoted && !shutdown.load(Ordering::Relaxed) {
                        tracing::error!(
                            "subdevice(s) out of OP mid-run — re-walking the bus \
                         (previously this wedged until a process restart)"
                        );
                    } else {
                        finish_cyclic_stop!(
                            group,
                            maindevice,
                            pdi,
                            pdi_poisoned,
                            outputs_inhibited,
                            shutdown_confirmation,
                            true,
                            || group.tx_rx_dc(&maindevice),
                            |timing: &CycleInfo| timing.next_cycle_wait
                        );
                        tracing::info!("ethercat cyclic loop exiting (shutdown signalled)");
                    }
                }

                EthercatDcSync::Off => {
                    // Free-run (no DC): a blocking into_op works for IO couplers
                    // / SubDevices that don't need (or can't do) DC. Then a
                    // fixed-interval tx_rx loop.
                    let group = match group.into_op(&maindevice).await {
                        Ok(g) => g,
                        Err(e) => {
                            if walk_fail(
                                first_init,
                                &init_tx,
                                &mut reinit_attempt,
                                format!("into_op (PRE-OP -> OP): {e:?}"),
                            ) {
                                return;
                            }
                            continue 'supervise;
                        }
                    };

                    let discovered = capture_discovery!(group, maindevice, pdi, pdi_poisoned);
                    if let Some(baseline) = &baseline_discovered {
                        if let Some(mismatch) = pdi_layout_mismatch(baseline, &discovered) {
                            if walk_fail(first_init, &init_tx, &mut reinit_attempt, mismatch) {
                                return;
                            }
                            continue 'supervise;
                        }
                    }
                    let layout: Vec<(usize, usize)> = discovered
                        .iter()
                        .map(|d| (usize::from(d.input_bytes), usize::from(d.output_bytes)))
                        .collect();
                    let expected_wkc = final_exchange_wkc(&layout, false);
                    if first_init {
                        baseline_discovered = Some(discovered.clone());
                        if init_tx.send(InitResult::Ok { discovered }).is_err() {
                            break 'supervise;
                        }
                        first_init = false;
                    } else {
                        tracing::info!(
                            attempt = reinit_attempt,
                            reinits = reinits.load(Ordering::Relaxed),
                            "ethercat bus re-walked to OP; cyclic exchange resuming"
                        );
                    }
                    reinit_attempt = 0;
                    reinitializing.store(false, Ordering::Relaxed);

                    let mut tick = smol::Timer::interval(sync0);
                    use smol::stream::StreamExt;
                    // Health tracker hoisted above the supervise loop.
                    let mut demoted = false;
                    let mut bus_ok = true;
                    let mut prev_shape: Option<(Vec<ethercrab::SubDeviceState>, u16)> = None;
                    let mut shape_edges: u64 = 0;
                    crate::sdo::run(
                        &sdo_rx,
                        &reinits,
                        async {
                            while !shutdown.load(Ordering::Relaxed) {
                                cycles.fetch_add(1, Ordering::Relaxed);
                                prepare_timer_outputs!(
                                    group,
                                    maindevice,
                                    pdi,
                                    pdi_poisoned,
                                    engines,
                                    bus_ok,
                                    outputs_inhibited
                                );
                                match group.tx_rx(&maindevice).await {
                                    Ok(resp) => {
                                        note_bus_shape(
                                            &mut prev_shape,
                                            &mut shape_edges,
                                            &resp.subdevice_states,
                                            resp.working_counter,
                                        );
                                        let wkc_ok = resp.working_counter == expected_wkc;
                                        if wkc_ok {
                                            copy_inputs_from_bus!(
                                                group,
                                                maindevice,
                                                pdi,
                                                pdi_poisoned,
                                                input_changes
                                            );
                                        }
                                        if resp
                                            .subdevice_states
                                            .iter()
                                            .any(|s| *s != ethercrab::SubDeviceState::Op)
                                        {
                                            healthy.store(false, Ordering::Relaxed);
                                            demoted = true;
                                        } else if !wkc_ok {
                                            note_txrx_failure(
                                                &mut health,
                                                &format!(
                                                    "working counter {} != expected {}",
                                                    resp.working_counter, expected_wkc
                                                ),
                                            );
                                            bus_ok = false;
                                        } else {
                                            if health.record_success()
                                                == HealthTransition::Recovered
                                            {
                                                tracing::info!(
                                                    "ethercat recovered; cyclic exchange running again"
                                                );
                                            }
                                            bus_ok = true;
                                        }
                                    }
                                    Err(e) => {
                                        note_txrx_failure(&mut health, &e);
                                        if pump.is_dead() {
                                            healthy.store(false, Ordering::Relaxed);
                                            demoted = true;
                                        }
                                        bus_ok = false;
                                    }
                                }
                                if demoted {
                                    break;
                                }
                                tick.next().await;
                            }
                        },
                        |address| {
                            crate::sdo::read(
                                group.subdevice(&maindevice, usize::from(address.slave)),
                                address,
                            )
                        },
                    )
                    .await;
                    if demoted && !shutdown.load(Ordering::Relaxed) {
                        tracing::error!(
                            "subdevice(s) out of OP mid-run — re-walking the bus \
                         (previously this wedged until a process restart)"
                        );
                    } else {
                        finish_cyclic_stop!(
                            group,
                            maindevice,
                            pdi,
                            pdi_poisoned,
                            outputs_inhibited,
                            shutdown_confirmation,
                            false,
                            || group.tx_rx(&maindevice),
                            |_: &()| sync0
                        );
                        tracing::info!("ethercat cyclic loop exiting (shutdown signalled)");
                    }
                }
            }
        }
        // Keep the pump alive through the final exchange and SAFE-OP attempt.
        // Complete its cancellation before the worker's stopped flag is set.
        pump.stop().await;
    });
    if run_local {
        smol::block_on(executor.run(master));
    } else {
        smol::block_on(master);
    }
}

#[cfg(test)]
#[path = "dc_pipeline_tests.rs"]
mod dc_pipeline_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_needs_four_consecutive_healthy_dc_slots() {
        let mut ready = DcStartup::default();
        for (slot, healthy) in [
            (10, true),
            (11, true),
            (11, true),
            (12, true),
            (13, false),
            (14, true),
            (16, true),
            (17, true),
            (18, true),
        ] {
            assert!(!ready.observe(slot, healthy));
        }
        assert!(ready.observe(19, true));
    }

    #[test]
    fn startup_handoff_latches_gaps_before_any_ticket_and_keeps_outputs_zero() {
        use std::{future::Future, task::Context, task::Waker};

        let period = Duration::from_millis(2);
        for armed in [false, true] {
            for (late, slot) in [
                (period, 14),         // Host deadline missed, even with an adjacent DC slot.
                (period * 2, 16),     // Review reproducer: delayed past the first slot.
                (Duration::ZERO, 13), // Duplicate DC slot.
                (Duration::ZERO, 15), // Skip despite an on-time host clock.
                (Duration::ZERO, 12), // Reference clock moved backwards.
            ] {
                let clock = crate::cycle::Gate::new(period);
                let mut scan = Box::pin(clock.begin());
                let mut context = Context::from_waker(Waker::noop());
                if armed {
                    assert!(scan.as_mut().poll(&mut context).is_pending());
                }
                let now = Instant::now();
                let handoff = DcContinuity::new(now, now - period, 27_000_000, period);
                let started = handoff.deadline + late;
                clock.consume_at(started, |image| assert!(image.is_none()));
                handoff.check(&clock, started, slot * 2_000_000 + 1_000_000);
                clock.publish_at([0u8], started + period, started);
                assert!(matches!(
                    scan.as_mut().poll(&mut context),
                    std::task::Poll::Ready(Err(_))
                ));
                assert!(clock
                    .status()
                    .fault
                    .as_deref()
                    .unwrap()
                    .contains("restart required"));
                // Neither another healthy exchange nor an on-time handoff
                // may re-arm this run or put a frame on the output mirror.
                handoff.check(&clock, handoff.deadline, 29_000_000);
                for n in 1..=3 {
                    let now = started + period * n;
                    clock.consume_at(now, |image| assert!(image.is_none()));
                    clock.publish_at([1u8], now + period, now);
                }
                let status = clock.status();
                assert_eq!(
                    (status.issued, status.committed, status.consumed),
                    (0, 0, 0)
                );
            }
        }
    }

    #[test]
    fn startup_handoff_accepts_adjacent_slot_with_subperiod_host_lateness() {
        use std::{future::Future, task::Context, task::Poll, task::Waker};

        let period = Duration::from_millis(2);
        for late in [Duration::ZERO, period - Duration::from_nanos(1)] {
            let clock = crate::cycle::Gate::new(period);
            let mut scan = Box::pin(clock.begin());
            let mut context = Context::from_waker(Waker::noop());
            assert!(scan.as_mut().poll(&mut context).is_pending());
            let now = Instant::now();
            let handoff = DcContinuity::new(now, now - period, 27_000_000, period);
            let started = handoff.deadline + late;
            clock.consume_at(started, |image| assert!(image.is_none()));
            handoff.check(&clock, started, 29_000_000);
            let deadline = started + period;
            clock.publish_at([0u8], deadline, started);
            let Poll::Ready(Ok((ticket, image))) = scan.as_mut().poll(&mut context) else {
                panic!("adjacent startup handoff must issue the first ticket");
            };
            assert_eq!(image, [0u8]);
            clock.commit_at(ticket, [1u8], started).unwrap();
            clock.consume_at(deadline, |image| assert_eq!(image, Some(&[1u8])));
            let status = clock.status();
            assert!(status.fault.is_none());
            assert_eq!(
                (status.issued, status.committed, status.consumed),
                (1, 1, 1)
            );
        }
    }

    #[test]
    fn steady_dc_slot_skip_latches_even_below_the_host_period_allowance() {
        use std::{
            future::Future,
            task::{Context, Poll, Waker},
        };
        let period = Duration::from_millis(2);
        let origin = Instant::now();
        let clock = crate::cycle::Gate::new(period);
        let mut scan = Box::pin(clock.begin());
        let mut cx = Context::from_waker(Waker::noop());
        assert!(scan.as_mut().poll(&mut cx).is_pending());
        let mut handoff = Some(DcContinuity::new(
            origin,
            origin - period,
            27_000_000,
            period,
        ));
        observe_dc_exchange(&clock, &mut handoff, origin, 29_000_000, origin + period);
        clock.publish_at([0u8], origin + period, origin);
        let Poll::Ready(Ok((ticket, _))) = scan.as_mut().poll(&mut cx) else {
            panic!("ticket")
        };
        clock
            .commit_at(ticket, [7u8], origin + Duration::from_micros(694))
            .unwrap();
        // A complete frame committed 1306 us early is still accepted 1030 us
        // late by the old host-only gate, despite the reference clock skip.
        let started = origin + period + Duration::from_micros(1030);
        clock.consume_at(started, |image| assert_eq!(image, Some(&[7u8])));
        observe_dc_exchange(&clock, &mut handoff, started, 32_033_928, started + period);
        assert!(
            clock.is_faulted(),
            "steady slot 14 -> 16 must latch after startup"
        );
        clock.publish_at([9u8], started + period, started);
        clock.consume_at(started + period, |image| assert!(image.is_none()));
        assert_eq!(clock.status().issued, 1);
    }

    #[test]
    fn steady_dc_accepts_adjacent_slots_with_phase_jitter_not_host_interval_thresholds() {
        let period = Duration::from_millis(2);
        let origin = Instant::now();
        let clock = crate::cycle::Gate::<[u8; 1]>::new(period);
        let mut handoff = Some(DcContinuity::new(
            origin,
            origin - period,
            27_000_000,
            period,
        ));
        // Some intervals exceed 2 ms, but every reference-clock slot is adjacent.
        for n in 0..10_000u64 {
            let phase = [800_000, 1_271_209, 950_000, 1_100_000][n as usize % 4];
            let dc_ns = (14 + n) * 2_000_000 + phase;
            let now = origin + Duration::from_nanos(n * 2_000_000 + phase - 800_000);
            let next = now + Duration::from_nanos(3_000_000 - phase);
            observe_dc_exchange(&clock, &mut handoff, now, dc_ns, next);
            assert!(!clock.is_faulted(), "{n}: {:?}", clock.status());
            assert_eq!(handoff.as_ref().unwrap().last_dc_ns, dc_ns);
        }
    }

    #[test]
    fn steady_dc_classifies_invalid_samples_and_preserves_the_first_fault() {
        let period = Duration::from_millis(2);
        let origin = Instant::now();
        for (bad_dc, reason) in [
            (31_500_000, "duplicate"),
            (30_900_000, "DC time moved backwards"),
            (34_033_928, "skipped"),
            (0, "invalid zero"),
        ] {
            let clock = crate::cycle::Gate::<[u8; 1]>::new(period);
            let mut handoff = Some(DcContinuity::new(
                origin,
                origin - period,
                27_000_000,
                period,
            ));
            for n in 0..2 {
                let now = origin + period * n;
                observe_dc_exchange(
                    &clock,
                    &mut handoff,
                    now,
                    29_000_000 + u64::from(n) * 2_000_000,
                    now + period,
                );
            }
            let now = origin + period * 2;
            observe_dc_exchange(&clock, &mut handoff, now, bad_dc, now + period);
            let fault = clock.status().fault.unwrap();
            assert!(fault.starts_with(reason), "{fault}");
            assert!(fault.contains("previous_dc_ns=31000000"));
            assert!(fault.contains(&format!("dc_ns={bad_dc}")));
            observe_dc_exchange(
                &clock,
                &mut handoff,
                now + period,
                35_000_000,
                now + period * 2,
            );
            assert_eq!(clock.status().fault.as_ref(), Some(&fault));
            clock.consume_at(now + period, |image| assert!(image.is_none()));
            assert!(smol::block_on(clock.begin()).is_err());
        }
    }

    #[test]
    fn dc_time_wrap_is_rejected_and_send_limit_is_phase_relative() {
        let period = Duration::from_millis(2);
        let origin = Instant::now();
        let clock = crate::cycle::Gate::<[u8; 1]>::new(period);
        let mut handoff = Some(DcContinuity::new(
            origin,
            origin - period,
            u64::MAX - 1000,
            period,
        ));
        observe_dc_exchange(&clock, &mut handoff, origin, 1000, origin + period);
        assert!(clock
            .status()
            .fault
            .unwrap()
            .starts_with("DC time moved backwards"));
        for phase in [0, 33_928, 1_000_000, 1_271_209, 1_999_999] {
            let h = DcContinuity::new(origin + period, origin, 40_000_000 + phase, period);
            assert_eq!(
                h.send_before - origin,
                Duration::from_nanos(4_000_000 - phase)
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn synchronized_linux_worker_startup_reaches_transport_on_missing_interface() {
        // Exercise the production worker's stack and executor construction
        // without transmitting on any host interface.
        const MISSING: &str = "ia2-test-absent";
        assert!(!std::path::Path::new("/sys/class/net")
            .join(MISSING)
            .exists());
        let config = EthercatConfig {
            scan_sync: true,
            nic: MISSING.into(),
            bringup: Default::default(),
            cycle_us: 2_000,
            dc_sync: EthercatDcSync::Sync0,
            dc_static_sync_iterations: 0,
            slaves: vec![],
            channels: vec![],
            gear: vec![],
        };
        let result = RealEthercat::connect("offline-stack-test".into(), &config).await;
        assert!(
            matches!(result, Err(IoError::Connect(message)) if message.contains("tx_rx_task on ia2-test-absent"))
        );
    }

    struct PumpResource(mpsc::Sender<()>);

    impl Drop for PumpResource {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }

    fn pending_pump() -> (SocketPump, mpsc::Receiver<()>) {
        let (ready_tx, ready_rx) = mpsc::channel();
        let (dropped_tx, dropped_rx) = mpsc::channel();
        let resource = PumpResource(dropped_tx);
        let pump = SocketPump::spawn(async move {
            let _resource = resource;
            ready_tx.send(()).unwrap();
            std::future::pending::<Result<(), ()>>().await
        });
        ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        (pump, dropped_rx)
    }

    #[test]
    fn locally_polled_pump_releases_socket_on_stop_return_and_unwind() {
        for exit in 0..3 {
            let (released, dropped) = mpsc::channel();
            let worker = thread::spawn(move || {
                let owner = thread::current().id();
                let executor = Arc::new(smol::Executor::new());
                let (ready, running) = smol::channel::bounded(1);
                let resource = PumpResource(released);
                let mut pump = SocketPump::spawn_on(
                    async move {
                        let _resource = resource;
                        assert_eq!(thread::current().id(), owner);
                        ready.send(()).await.unwrap();
                        std::future::pending::<Result<(), ()>>().await
                    },
                    Some(executor.clone()),
                );
                smol::block_on(executor.run(async move {
                    running.recv().await.unwrap();
                    match exit {
                        0 => {
                            pump.stop().await;
                            assert!(!pump.is_dead());
                        }
                        1 => drop(pump),
                        _ => panic!("worker unwound with a locally polled socket"),
                    }
                }));
            });
            // Bound failure if cancellation stops driving the local executor.
            dropped.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(worker.join().is_err(), exit == 2);
        }
    }

    #[test]
    fn locally_polled_pump_failure_requests_rebuild_and_drains() {
        for outcome in 0..3 {
            let executor = Arc::new(smol::Executor::new());
            let (released, dropped) = mpsc::channel();
            let resource = PumpResource(released);
            let pump = SocketPump::spawn_on(
                async move {
                    let _resource = resource;
                    match outcome {
                        0 => Ok(()),
                        1 => Err("receive error"),
                        _ => panic!("local socket task panic"),
                    }
                },
                Some(executor.clone()),
            );
            smol::block_on(executor.run(async {
                let deadline = Instant::now() + Duration::from_secs(2);
                while !pump.is_dead() {
                    assert!(Instant::now() < deadline);
                    smol::future::yield_now().await;
                }
            }));
            drop(pump);
            dropped
                .try_recv()
                .expect("failed local pump released its socket");
        }
    }

    #[test]
    fn stop_releases_pending_socket_before_handover_without_reporting_pump_death() {
        let (mut pump, dropped) = pending_pump();
        smol::block_on(pump.stop());
        // A queued cancellation alone is insufficient: the resource must
        // already be gone when Stop allows the next transport to start.
        dropped
            .try_recv()
            .expect("socket released before Stop returns");
        assert!(!pump.is_dead(), "intentional Stop is not transport failure");
        let (replacement, replacement_dropped) = pending_pump();
        drop(pump);
        assert!(replacement_dropped.try_recv().is_err());
        assert!(!replacement.is_dead());
        drop(replacement);
        replacement_dropped.try_recv().unwrap();
    }

    #[test]
    fn early_return_and_worker_panic_drain_pending_socket() {
        for panic_worker in [false, true] {
            let (pump, dropped) = pending_pump();
            let worker = thread::spawn(move || {
                let _pump = pump;
                if panic_worker {
                    panic!("cyclic worker failed before final flush");
                }
            });
            assert_eq!(worker.join().is_err(), panic_worker);
            dropped.try_recv().expect("socket gone before worker join");
        }
    }

    #[test]
    fn unexpected_pump_return_error_and_panic_request_rebuild_and_are_drained() {
        for outcome in 0..3 {
            let (tx, rx) = mpsc::channel();
            let resource = PumpResource(tx);
            let pump = SocketPump::spawn(async move {
                let _resource = resource;
                match outcome {
                    0 => Ok(()),
                    1 => Err("receive error"),
                    _ => panic!("socket task panic"),
                }
            });
            rx.recv_timeout(Duration::from_secs(2)).unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            while !pump.is_dead() {
                assert!(Instant::now() < deadline, "pump exit must request rebuild");
                thread::yield_now();
            }
            drop(pump); // A pump panic must not propagate into owner teardown.
        }
    }

    /// Respond through EtherCrab's actual PDU storage/parser, with no NIC
    /// or privilege. The only request must be BRD(Type), never a write to
    /// reset or configure the surviving slaves.
    fn census_reply(working_counter: u16) -> Result<(), String> {
        use std::task::Poll;
        let storage = Storage::new();
        let (mut tx, mut rx, pdu_loop) = storage.try_split().unwrap();
        let maindevice =
            MainDevice::new(pdu_loop, Timeouts::default(), MainDeviceConfig::default());
        smol::block_on(async {
            let response = std::future::poll_fn(|cx| {
                tx.replace_waker(cx.waker());
                let Some(frame) = tx.next_sendable_frame() else {
                    return Poll::Pending;
                };
                let mut reply = Vec::new();
                frame
                    .send_blocking(|request| {
                        // Ethernet(14), EtherCAT(2), datagram header(10),
                        // one Type byte, WKC(2).
                        assert_eq!(request[16], 0x07, "BRD, not a reset/write");
                        assert_eq!(&request[20..22], &[0, 0], "ESC Type register");
                        assert_eq!(u16::from_le_bytes([request[22], request[23]]) & 0x7ff, 1);
                        reply = request.to_vec();
                        Ok(request.len())
                    })
                    .unwrap();
                reply[6] ^= 0x02; // Returned frame, not our outgoing MAC.
                reply[27..29].copy_from_slice(&working_counter.to_le_bytes());
                rx.receive_frame(&reply).unwrap();
                Poll::Ready(())
            });
            let (result, ()) =
                smol::future::zip(probe_rewalk_topology(&maindevice, 4), response).await;
            assert!(tx.next_sendable_frame().is_none());
            result
        })
    }

    #[test]
    fn incomplete_or_changed_bus_is_rejected_by_one_read_only_census() {
        for count in [0, 1, 3, 5] {
            let error = census_reply(count).expect_err("do not reconfigure a changed bus");
            assert!(error.contains("expected 4 subdevices"), "{error}");
            assert!(error.contains("WorkingCounter"), "{error}");
        }
    }

    #[test]
    fn complete_count_allows_full_rewalk_without_claiming_identity_or_health() {
        census_reply(4).unwrap();
        // The probe only returns permission to walk. Identity validation
        // and the transition to OP still occur in the supervisor below it.
    }

    #[test]
    fn absent_census_response_times_out_cooperatively() {
        use std::future::Future;
        let storage = Storage::new();
        let (_tx, _rx, pdu_loop) = storage.try_split().unwrap();
        let maindevice =
            MainDevice::new(pdu_loop, Timeouts::default(), MainDeviceConfig::default());
        // No response path at all: exercise EtherCrab's real PDU timeout,
        // not a mocked sleep. Counting polls distinguishes timer wakeups
        // from spinning; this does not claim hardware scan-jitter coverage.
        let mut polls = 0;
        let result = smol::block_on(async {
            let mut probe = std::pin::pin!(probe_rewalk_topology(&maindevice, 4));
            std::future::poll_fn(|cx| {
                polls += 1;
                probe.as_mut().poll(cx)
            })
            .await
        });
        let error = result.unwrap_err();
        assert!(error.contains("Timeout(Pdu)"), "{error}");
        assert!(polls < 100, "PDU wait should park, not busy-poll: {polls}");
    }

    // The bus-side paths need a real NIC + CAP_NET_RAW, so these use
    // stand-in worker threads and inspect teardown and delivery separately.

    pub(super) fn device_with_outputs(stopped_flag: bool) -> RealEthercat {
        let mut outputs = HashMap::new();
        outputs.insert(0u16, vec![0xffu8; 4]);
        RealEthercat {
            capture: None,
            cycle: None,
            staged: None,
            sdo: crate::sdo::channel(
                Arc::new(AtomicBool::new(true)),
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicU64::new(0)),
            )
            .0,
            name: "axis".into(),
            channels: HashMap::new(),
            gear_routing: crate::gear::GearRouting {
                writes: HashMap::new(),
                reads: HashMap::new(),
            },
            pdi: Arc::new(Mutex::new(PdiMirror {
                inputs: HashMap::new(),
                outputs,
            })),
            outputs_inhibited: Arc::new(AtomicBool::new(false)),
            shutdown: Arc::new(AtomicBool::new(false)),
            stopped: Arc::new(AtomicBool::new(stopped_flag)),
            healthy: Arc::new(AtomicBool::new(true)),
            reinitializing: Arc::new(AtomicBool::new(false)),
            shutdown_confirmation: Arc::new(Mutex::new(Err(
                "zero-output delivery unconfirmed: no final zero-output exchange was completed"
                    .into(),
            ))),
            discovered: Vec::new(),
            _thread: None,
        }
    }

    /// An available cyclic worker accepts the zero image. Shutdown must
    /// still collect an actual exchange result before reporting delivery.
    #[tokio::test]
    async fn failsafe_zeroes_the_output_mirror_and_reports_ok_while_the_worker_runs() {
        let mut dev = device_with_outputs(false);
        dev.enter_failsafe().await.expect("worker alive => Ok");
        assert_eq!(
            dev.pdi.lock().expect("mirror").outputs[&0],
            vec![0u8; 4],
            "the output image must be zeroed regardless"
        );
    }

    /// A panic under the PDI lock poisons it. The failsafe must still zero
    /// the outputs and return normally rather than panic itself — the
    /// bridge runs it OUTSIDE its `catch_unwind`, so a panic here costs the
    /// remaining devices their own failsafe.
    #[test]
    fn failsafe_survives_a_poisoned_pdi_lock() {
        let mut dev = device_with_outputs(false);
        let pdi = dev.pdi.clone();
        let _ = std::thread::spawn(move || {
            let _held = pdi.lock().unwrap();
            panic!("poison the PDI mirror");
        })
        .join();
        assert!(dev.pdi.is_poisoned(), "precondition: lock is poisoned");

        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            rt.block_on(dev.enter_failsafe())
        }));
        let result = outcome.expect("enter_failsafe panicked on a poisoned PDI lock");
        result.expect("available worker accepts the zero image");
        let mirror = lock_pdi(&dev.pdi);
        assert_eq!(
            mirror.outputs[&0],
            vec![0u8; 4],
            "outputs must still be zeroed"
        );
    }

    /// The cyclic worker locks through `lock_pdi` too (`copy_outputs_to_bus!`
    /// and friends). It needs a NIC to run, so pin the helper they share: a
    /// poisoned mirror must hand back its contents, not panic.
    #[test]
    fn lock_pdi_returns_the_mirror_even_when_poisoned() {
        let dev = device_with_outputs(false);
        let pdi = dev.pdi.clone();
        let _ = std::thread::spawn(move || {
            let mut held = pdi.lock().unwrap();
            held.outputs.get_mut(&0).unwrap()[0] = 0x55;
            panic!("poison the PDI mirror mid-write");
        })
        .join();
        assert!(dev.pdi.is_poisoned());
        assert_eq!(lock_pdi(&dev.pdi).outputs[&0], vec![0x55, 0xff, 0xff, 0xff]);
    }

    /// With the worker stopped no frame will ever carry those zeros. The
    /// mirror is still zeroed — if anything revives, the safe image is what
    /// it finds — but reporting Ok would tell the caller a safe state was
    /// commanded when nothing was transmitted.
    #[tokio::test]
    async fn failsafe_reports_failure_when_the_cyclic_worker_has_stopped() {
        let mut dev = device_with_outputs(true);
        let err = match dev.enter_failsafe().await {
            Err(e) => e.to_string(),
            Ok(()) => panic!("a dead worker cannot deliver a failsafe"),
        };
        assert!(err.contains("cyclic worker has stopped"), "{err}");
        assert!(
            err.contains("SyncManager"),
            "the fallback mechanism is named: {err}"
        );
        assert_eq!(
            dev.pdi.lock().expect("mirror").outputs[&0],
            vec![0u8; 4],
            "the mirror is zeroed even when it cannot be sent"
        );
    }

    #[tokio::test]
    async fn stop_during_rewalk_zeroes_mirror_and_joins_but_does_not_confirm_delivery() {
        let mut dev = device_with_outputs(false);
        dev.reinitializing.store(true, Ordering::Relaxed);
        // This is the bench failure: a live worker parks in re-walk/backoff,
        // then exits without owning a cyclic group or attempting a flush.
        let shutdown = dev.shutdown.clone();
        let stopped = dev.stopped.clone();
        dev._thread = Some(thread::spawn(move || {
            while !shutdown.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(2));
            }
            stopped.store(true, Ordering::Relaxed);
        }));
        let error = dev.enter_failsafe().await.unwrap_err().to_string();
        assert!(error.contains("re-walk/backoff"), "{error}");
        assert_eq!(lock_pdi(&dev.pdi).outputs[&0], vec![0; 4]);
        let start = Instant::now();
        let error = dev.shutdown().await.unwrap_err().to_string();
        assert!(
            error.contains("worker joined and socket drained"),
            "{error}"
        );
        assert!(error.contains("no final zero-output exchange"), "{error}");
        assert!(dev.stopped.load(Ordering::Relaxed));
        assert!(dev._thread.is_none());
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn shutdown_propagates_the_workers_protocol_confirmation() {
        for outcome in [
            Ok(()),
            Err("final exchange timed out".into()),
            Err("partial WKC".into()),
            Err("zero-output delivery confirmed; SAFE-OP transition unconfirmed: timed out waiting for SAFE-OP".into()),
        ] {
            let mut dev = device_with_outputs(false);
            let shutdown = dev.shutdown.clone();
            let stopped = dev.stopped.clone();
            let exchange = dev.shutdown_confirmation.clone();
            let worker_outcome = outcome.clone();
            dev._thread = Some(thread::spawn(move || {
                while !shutdown.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(2));
                }
                *exchange.lock().unwrap() = worker_outcome;
                stopped.store(true, Ordering::Relaxed);
            }));
            dev.enter_failsafe().await.unwrap();
            let result = dev.shutdown().await;
            assert_eq!(result.is_ok(), outcome.is_ok());
            if let Err(expected) = outcome {
                assert!(result.unwrap_err().to_string().contains(&expected));
            }
        }
    }

    #[tokio::test]
    async fn shutdown_cannot_release_the_adapter_while_its_worker_still_owns_the_socket() {
        let mut dev = device_with_outputs(false);
        let (release, stalled) = mpsc::channel();
        let stopped = dev.stopped.clone();
        let exchange = dev.shutdown_confirmation.clone();
        dev._thread = Some(thread::spawn(move || {
            stalled.recv().unwrap();
            *exchange.lock().unwrap() = Ok(());
            stopped.store(true, Ordering::Relaxed);
        }));

        assert!(tokio::time::timeout(
            WORKER_JOIN_WARN_AFTER + Duration::from_millis(50),
            dev.shutdown(),
        )
        .await
        .is_err());
        assert!(
            dev._thread.is_some(),
            "a cancelled waiter must retain ownership"
        );
        assert!(!dev.stopped.load(Ordering::Relaxed));

        release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(1), dev.shutdown())
            .await
            .unwrap()
            .unwrap();
        assert!(dev._thread.is_none());
        assert!(dev.stopped.load(Ordering::Relaxed));
    }

    #[tokio::test]
    async fn shutdown_does_not_report_a_panicked_worker_as_joined() {
        let mut dev = device_with_outputs(false);
        let stopped = dev.stopped.clone();
        // Even an earlier success cannot mask a subsequent panic.
        *dev.shutdown_confirmation.lock().unwrap() = Ok(());
        dev._thread = Some(thread::spawn(move || {
            stopped.store(true, Ordering::Relaxed);
            panic!("worker panic after exchange");
        }));
        let error = dev.shutdown().await.unwrap_err().to_string();
        assert!(error.contains("worker join failed"), "{error}");
    }

    #[test]
    fn final_exchange_requires_zero_full_wkc_and_all_op() {
        use ethercrab::SubDeviceState::{Op, SafeOp};
        let states = [Op; 4];
        assert!(check_final_exchange(true, 12, 4, 12, &states).is_ok());
        for (zero, count, wkc, states) in [
            (false, 4, 12, states.as_slice()),
            (true, 4, 9, states.as_slice()),
            (true, 4, 15, states.as_slice()),
            (true, 4, 12, &states[..3]),
            (true, 4, 12, &[Op, Op, Op, SafeOp]),
            (true, 0, 0, &[]),
        ] {
            assert!(check_final_exchange(zero, 12, count, wkc, states).is_err());
        }
    }

    #[test]
    fn safe_op_confirmation_keeps_zero_pdo_cycles_running() {
        let cycles = std::cell::Cell::new(0);
        let (progress, observed) = smol::channel::bounded(3);
        let result = smol::block_on(hold_zero_until_safe_op(
            Instant::now(),
            |sent_at| {
                cycles.set(cycles.get() + 1);
                progress.try_send(()).unwrap();
                std::future::ready(Ok(sent_at + Duration::from_millis(2)))
            },
            async {
                for _ in 0..3 {
                    observed.recv().await.unwrap();
                }
                Ok(())
            },
            Duration::from_secs(1),
        ));
        assert_eq!(result, Ok(()));
        assert_eq!(cycles.get(), 3);
    }

    #[test]
    fn safe_op_reports_communication_failure_or_slave_refusal() {
        let pdo_error = smol::block_on(hold_zero_until_safe_op(
            Instant::now(),
            |_| std::future::ready(Err("PDO exchange failed".into())),
            std::future::pending(),
            Duration::from_secs(1),
        ));
        assert_eq!(pdo_error.unwrap_err(), "PDO exchange failed");

        let refusal = smol::block_on(hold_zero_until_safe_op(
            Instant::now(),
            |_| std::future::pending(),
            std::future::ready(Err("station 0x1003 reported AL error".into())),
            Duration::from_secs(1),
        ));
        let outcome = Mutex::new(Ok(()));
        record_shutdown_safe_op(&outcome, refusal);
        assert_eq!(
            outcome.into_inner().unwrap().unwrap_err(),
            "zero-output delivery confirmed; SAFE-OP transition unconfirmed: station 0x1003 reported AL error"
        );
    }

    #[test]
    fn safe_op_budget_bounds_an_unresponsive_bus() {
        let result = smol::block_on(hold_zero_until_safe_op(
            Instant::now(),
            |_| std::future::pending(),
            std::future::pending(),
            Duration::from_millis(10),
        ));
        assert_eq!(result.unwrap_err(), "timed out waiting for SAFE-OP");
    }

    #[test]
    fn final_wkc_accounts_for_io_directions_and_lrw_chunk_boundaries() {
        assert_eq!(
            final_exchange_wkc(&[(28, 12), (28, 12), (28, 12), (27, 8)], false),
            12
        );
        assert_eq!(
            final_exchange_wkc(&[(28, 12), (28, 12), (28, 12), (27, 8)], true),
            12
        );
        assert_eq!(final_exchange_wkc(&[(4, 0), (0, 4), (0, 0)], false), 3);
        // A single input FMMU crosses only the first DC frame's boundary.
        assert_eq!(final_exchange_wkc(&[(1090, 0)], false), 1);
        assert_eq!(final_exchange_wkc(&[(1090, 0)], true), 2);
        // Input/output segments crossing several LRWs contribute once per
        // direction per chunk. No triple-count assumption per subdevice.
        assert_eq!(final_exchange_wkc(&[(1200, 1200)], false), 6);
        assert_eq!(final_exchange_wkc(&[(1100, 1100)], false), 3);
        assert_eq!(final_exchange_wkc(&[(1100, 1100)], true), 6);
    }

    #[test]
    fn reinit_backoff_is_immediate_then_capped() {
        // The walk right after a demotion must be immediate: the common
        // case is a bus that is back and just needs the ESM walk.
        assert_eq!(reinit_backoff(0), Duration::ZERO);
        assert_eq!(reinit_backoff(1), Duration::from_secs(1));
        assert_eq!(reinit_backoff(2), Duration::from_secs(2));
        assert_eq!(reinit_backoff(3), Duration::from_secs(4));
        // Cap: an unplugged cable must not grow the delay unboundedly.
        assert_eq!(reinit_backoff(4), Duration::from_secs(5));
        assert_eq!(reinit_backoff(1000), Duration::from_secs(5));
    }

    #[test]
    fn walk_fail_aborts_first_init_and_retries_reinit() {
        let (tx, rx) = mpsc::sync_channel::<InitResult>(1);
        let mut attempt = 0u64;
        // First init: abort, and the error reaches the connect handshake.
        assert!(walk_fail(true, &tx, &mut attempt, "boom".into()));
        assert!(matches!(rx.try_recv(), Ok(InitResult::Err(m)) if m == "boom"));
        assert_eq!(attempt, 0, "first-init failure is not a retry");
        // Re-walk: no abort, no handshake message, attempt counted.
        assert!(!walk_fail(false, &tx, &mut attempt, "boom again".into()));
        assert!(
            rx.try_recv().is_err(),
            "re-walk failures never touch init_tx"
        );
        assert_eq!(attempt, 1);
        assert!(!walk_fail(false, &tx, &mut attempt, "boom x3".into()));
        assert_eq!(attempt, 2);
    }

    #[test]
    fn watchdog_step_latches_stall_and_recovery_edges() {
        // Advancing counter, not stalled: no edge, stays clear.
        assert_eq!(watchdog_step(10, 11, false), (false, None));
        // Counter froze: stall edge fires exactly once...
        assert_eq!(watchdog_step(11, 11, false), (true, Some(true)));
        // ...and repeats of the frozen state are silent.
        assert_eq!(watchdog_step(11, 11, true), (true, None));
        // Counter moves again: recovery edge fires exactly once...
        assert_eq!(watchdog_step(11, 12, true), (false, Some(false)));
        // ...and steady advance stays silent again.
        assert_eq!(watchdog_step(12, 13, false), (false, None));
    }

    #[test]
    fn bus_shape_logs_baseline_then_edges_only() {
        use ethercrab::SubDeviceState as S;
        let mut prev = None;
        let mut edges = 0u64;
        let base = [S::Op, S::Op, S::Op];
        // First call: baseline, not an edge.
        assert!(!note_bus_shape(&mut prev, &mut edges, &base, 9));
        assert_eq!(edges, 0);
        // Unchanged shape: silent.
        assert!(!note_bus_shape(&mut prev, &mut edges, &base, 9));
        // AL demotion: edge.
        let demoted = [S::Op, S::Op, S::SafeOp];
        assert!(note_bus_shape(&mut prev, &mut edges, &demoted, 9));
        assert_eq!(edges, 1);
        // Same demoted shape again: silent (edge-triggered, not per-cycle).
        assert!(!note_bus_shape(&mut prev, &mut edges, &demoted, 9));
        // WKC step alone is also an edge.
        assert!(note_bus_shape(&mut prev, &mut edges, &demoted, 8));
        assert_eq!(edges, 2);
        // Recovery back to baseline is an edge too.
        assert!(note_bus_shape(&mut prev, &mut edges, &base, 9));
        assert_eq!(edges, 3);
    }

    #[test]
    fn bus_shape_flap_suppressor_caps_logging() {
        use ethercrab::SubDeviceState as S;
        let mut prev = None;
        let mut edges = 0u64;
        let a = [S::Op];
        let b = [S::SafeOp];
        assert!(!note_bus_shape(&mut prev, &mut edges, &a, 1)); // baseline
        let mut logged = 0;
        for i in 0..2000 {
            let shape: &[S] = if i % 2 == 0 { &b } else { &a };
            if note_bus_shape(&mut prev, &mut edges, shape, 1) {
                logged += 1;
            }
        }
        assert_eq!(edges, 2000);
        // First 10 verbatim + every 1000th thereafter: 10 + 2 = 12.
        assert_eq!(logged, 12);
    }

    #[tokio::test]
    async fn synchronized_real_bit_packer_stages_outputs_and_latches_inputs_without_a_bus() {
        let mut dev = device_with_outputs(false);
        dev.pdi.lock().unwrap().outputs.get_mut(&0).unwrap().fill(0);
        dev.pdi.lock().unwrap().inputs.insert(0, vec![5, 0]);
        for (name, offset, direction) in [
            ("a", 0, EthercatPdoDirection::RxPdo),
            ("b", 2, EthercatPdoDirection::RxPdo),
            ("feedback", 0, EthercatPdoDirection::TxPdo),
        ] {
            dev.channels.insert(
                name.into(),
                EthercatChannel {
                    name: name.into(),
                    slave_index: 0,
                    direction,
                    pdo_index: 0x7000,
                    sub_index: 0,
                    bit_length: 16,
                    data_type: project::EthercatDataType::U16,
                    pdi_byte_offset: offset,
                    pdi_bit_offset: 0,
                },
            );
        }
        let clock = Arc::new(crate::cycle::Gate::new(Duration::from_millis(50)));
        dev.cycle = Some(clock.clone());
        let mirror = dev.pdi.clone();
        let publish = async {
            tokio::task::yield_now().await;
            let image = mirror.lock().unwrap().clone();
            let now = Instant::now();
            clock.publish_at(image, now + clock.period, now);
        };
        let (begun, ()) = tokio::join!(dev.begin_cycle(), publish);
        begun.unwrap();
        mirror.lock().unwrap().inputs.insert(0, vec![9, 0]);
        assert_eq!(dev.read_channel("feedback").await.unwrap().to_i32(), 5);
        dev.write_channel("a", ChannelValue::U16(11)).await.unwrap();
        assert_eq!(mirror.lock().unwrap().outputs[&0], vec![0; 4]);
        dev.write_channel("b", ChannelValue::U16(22)).await.unwrap();
        dev.finish_cycle().await.unwrap();
        assert_eq!(mirror.lock().unwrap().outputs[&0], vec![0; 4]);
        clock.consume_at(Instant::now() + clock.period, |image| {
            mirror
                .lock()
                .unwrap()
                .outputs
                .clone_from(&image.unwrap().outputs);
        });
        assert_eq!(mirror.lock().unwrap().outputs[&0], vec![11, 0, 22, 0]);
        dev.enter_failsafe().await.unwrap();
        assert_eq!(mirror.lock().unwrap().outputs[&0], vec![0; 4]);
        assert!(dev.begin_cycle().await.is_err());
    }
}

/// What the cyclic worker does when it meets a poisoned PDI mirror.
///
/// The worker's real macros (`copy_outputs_to_bus!`, `gear_tick!`,
/// `copy_inputs_from_bus!`) are run against an in-memory bus surface — no
/// NIC, no runtime — so these exercise the production code, not a copy. The
/// DC and free-run loops call the same macros, and the macros' arity makes it
/// a compile error for either loop (or a final shutdown flush) to omit the
/// latch. What cannot run offline is the loops themselves and a frame
/// actually reaching a drive; that needs the bench.
///
/// The bridge fails devices one after another and awaits each, so the worker
/// can run any number of cycles before `enter_failsafe` reaches this device.
/// Every test here models exactly that: it never calls `enter_failsafe`, so
/// the safe state has to come from the worker itself, from the first cycle.
#[cfg(test)]
mod worker_poison_latch {
    use super::*;
    use std::cell::{RefCell, RefMut};

    struct FakeSlave {
        inputs: Vec<u8>,
        outputs: RefCell<Vec<u8>>,
    }

    impl FakeSlave {
        fn outputs_raw_mut(&self) -> RefMut<'_, Vec<u8>> {
            self.outputs.borrow_mut()
        }

        fn inputs_raw(&self) -> &[u8] {
            &self.inputs
        }
    }

    struct FakeGroup(Vec<FakeSlave>);

    impl FakeGroup {
        fn iter(&self, _maindevice: &()) -> std::slice::Iter<'_, FakeSlave> {
            self.0.iter()
        }

        /// What this slave's output surface holds, i.e. what the next
        /// `tx_rx` would put on the wire.
        fn wire(&self) -> Vec<u8> {
            self.0[0].outputs.borrow().clone()
        }
    }

    fn group(outputs_len: usize, inputs: Vec<u8>) -> FakeGroup {
        FakeGroup(vec![FakeSlave {
            inputs,
            // Not zero: a cycle that forgets to overwrite the surface shows.
            outputs: RefCell::new(vec![0xEE; outputs_len]),
        }])
    }

    /// The scan thread dying while holding the lock, after a partial write.
    fn poison_after_partial_write(pdi: &Mutex<PdiMirror>, offset: usize) {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut held = pdi.lock().unwrap();
            held.outputs.get_mut(&0).unwrap()[offset] = 0x55;
            panic!("test injection: scan thread panicked mid-write of its output image");
        }));
        assert!(outcome.is_err());
        assert!(pdi.is_poisoned(), "precondition: the mirror is poisoned");
    }

    fn mirror(outputs: Vec<u8>) -> Mutex<PdiMirror> {
        Mutex::new(PdiMirror {
            inputs: HashMap::new(),
            outputs: HashMap::from([(0, outputs)]),
        })
    }

    #[tokio::test]
    async fn final_flush_in_both_modes_records_errors_and_checks_the_actual_bus_image() {
        struct Reply {
            working_counter: u16,
            subdevice_states: Vec<ethercrab::SubDeviceState>,
        }
        use ethercrab::SubDeviceState::{Op, SafeOp};
        for dc in [false, true] {
            for (image, wkc, state, timeout, confirmed) in [
                (vec![0; 4], 3, Op, false, true),
                (vec![0; 4], 3, Op, true, false),
                (vec![0; 4], 2, Op, false, false),
                (vec![0; 4], 3, SafeOp, false, false),
                (vec![1; 4], 3, Op, false, false),
                // Short mirror leaves old nonzero bus bytes: checking
                // the mirror alone would falsely confirm this exchange.
                (vec![0; 2], 3, Op, false, false),
            ] {
                let group = group(4, vec![0; 4]);
                let pdi = mirror(image);
                let latch = AtomicBool::new(false);
                let inhibited = AtomicBool::new(false);
                let outcome = Mutex::new(Err("no exchange completed".into()));
                let reply = if timeout {
                    Err("PDU timeout")
                } else {
                    Ok(Reply {
                        working_counter: wkc,
                        subdevice_states: vec![state],
                    })
                };
                // Run the exact production macro shared by tx_rx_dc and
                // tx_rx, against a bus surface initially holding 0xEE.
                let may_request_safe_op = final_zero_exchange!(
                    group,
                    (),
                    pdi,
                    latch,
                    inhibited,
                    outcome,
                    dc,
                    std::future::ready(reply)
                );
                assert_eq!(may_request_safe_op, confirmed);
                assert_eq!(outcome.lock().unwrap().is_ok(), confirmed);
                if timeout {
                    assert!(outcome
                        .lock()
                        .unwrap()
                        .as_ref()
                        .unwrap_err()
                        .contains("PDU timeout"));
                }
            }
        }
    }

    /// One follower axis: controlword at output byte 0, i32 target at byte 2;
    /// statusword at input byte 2, i32 actual at input byte 4. The gear is
    /// engaged with a non-zero master velocity, so every healthy tick advances
    /// the target.
    fn engaged_gear() -> (Vec<crate::gear::GearEngine>, crate::gear::GearRouting) {
        let config = project::EthercatGear {
            slave_index: 0,
            target_pos_offset: 2,
            actual_pos_offset: 4,
            status_word_offset: 2,
            master: project::GearMaster::Virtual,
            engage_channel: "gear_engage".into(),
            ratio_num_channel: "ratio_num".into(),
            ratio_den_channel: "ratio_den".into(),
            ratio_step_channel: "ratio_step".into(),
            phase_channel: "phase_ofs".into(),
            master_vel_channel: "master_vel".into(),
            max_travel_channel: "gear_max_travel".into(),
            engaged_channel: "gear_engaged".into(),
            trip_channel: "gear_trip".into(),
            ratio_apply_channel: "gear_ratio_apply".into(),
            ratio_ack_channel: "gear_ratio_ack".into(),
        };
        let (engines, routing) = crate::gear::build(&[config]);
        for (channel, value) in [
            ("ratio_num", 1.0),
            ("ratio_den", 1.0),
            ("ratio_step", 1.0),
            ("master_vel", 100.0),
            ("gear_max_travel", 1e9),
        ] {
            routing
                .write(channel, &ChannelValue::F64(value))
                .unwrap()
                .unwrap();
        }
        engage(&routing);
        (engines, routing)
    }

    fn engage(routing: &crate::gear::GearRouting) {
        routing
            .write("gear_engage", &ChannelValue::Bool(true))
            .unwrap()
            .unwrap();
    }

    /// CiA402 Operation Enabled (statusword 0x1637), actual position zero.
    fn enabled_drive_inputs() -> Vec<u8> {
        vec![0, 0, 0x37, 0x16, 0, 0, 0, 0]
    }

    fn target(group: &FakeGroup) -> i32 {
        crate::gear::read_i32(&group.0[0].outputs.borrow(), 2).unwrap()
    }

    fn engaged_feedback(routing: &crate::gear::GearRouting) -> ChannelValue {
        routing.read("gear_engaged").unwrap()
    }

    #[test]
    fn timer_driven_output_fence_drops_the_whole_frame_before_failsafe_io() {
        let mut dev = tests::device_with_outputs(false);
        let pdi = &dev.pdi;
        lock_pdi(pdi).outputs.insert(0, vec![0x0f, 0, 0, 0, 0, 0]);
        let g = group(6, enabled_drive_inputs());
        let md = ();
        let poison_latch = AtomicBool::new(false);
        let (mut engines, routing) = engaged_gear();

        prepare_timer_outputs!(
            g,
            md,
            pdi,
            poison_latch,
            engines,
            true,
            dev.outputs_inhibited
        );
        assert!(
            target(&g) > 0,
            "precondition: a gear target reached the wire image"
        );
        assert_eq!(engaged_feedback(&routing), ChannelValue::Bool(true));

        dev.inhibit_outputs();
        let pdi = &dev.pdi;
        assert_eq!(
            lock_pdi(pdi).outputs[&0][0],
            0x0f,
            "the old mirror is still nonzero"
        );
        for bus_ok in [false, true] {
            engage(&routing);
            prepare_timer_outputs!(
                g,
                md,
                pdi,
                poison_latch,
                engines,
                bus_ok,
                dev.outputs_inhibited
            );
            assert_eq!(g.wire(), vec![0; 6]);
            assert_eq!(engaged_feedback(&routing), ChannelValue::Bool(false));
        }
    }

    #[test]
    fn a_poisoned_mirror_is_never_transmitted_not_even_once() {
        let pdi = mirror(vec![0xff; 4]);
        let g = group(4, Vec::new());
        let md = ();
        let latch = AtomicBool::new(false);
        let mut engines: Vec<crate::gear::GearEngine> = Vec::new();
        poison_after_partial_write(&pdi, 0);

        // No catch_unwind: a worker that panics here fails the test. Staying
        // alive and sending safe outputs is the contract, not stopping.
        for cycle in 0..4 {
            copy_outputs_to_bus!(g, md, pdi, latch);
            gear_tick!(g, md, engines, true, latch);
            assert_eq!(
                g.wire(),
                vec![0; 4],
                "cycle {cycle}: the half-written image reached the output surface"
            );
        }
        assert!(latch.load(Ordering::Relaxed), "the safe state is latched");
    }

    #[test]
    fn a_poisoned_mirror_drops_the_enable_and_the_gear_every_cycle() {
        let pdi = mirror(vec![0x0f, 0, 0, 0, 0, 0]);
        let g = group(6, enabled_drive_inputs());
        let md = ();
        let latch = AtomicBool::new(false);
        let (mut engines, routing) = engaged_gear();

        // Healthy cycles first: enabled and advancing.
        let mut last = 0;
        for _ in 0..2 {
            copy_outputs_to_bus!(g, md, pdi, latch);
            gear_tick!(g, md, engines, true, latch);
            assert_eq!(&g.wire()[..2], &[0x0f, 0], "precondition: drive enabled");
            assert!(target(&g) > last, "precondition: the gear is advancing");
            last = target(&g);
        }
        assert_eq!(engaged_feedback(&routing), ChannelValue::Bool(true));
        let held = last;
        poison_after_partial_write(&pdi, 2);

        // The assertions sit AFTER gear_tick!, i.e. on what the exchange
        // would actually carry — the ordering both cyclic loops use.
        for cycle in 0..3 {
            copy_outputs_to_bus!(g, md, pdi, latch);
            gear_tick!(g, md, engines, true, latch);
            let wire = g.wire();
            assert_eq!(
                &wire[..2],
                &[0, 0],
                "cycle {cycle}: the enable (controlword) must be dropped"
            );
            assert_eq!(
                target(&g),
                held,
                "cycle {cycle}: the gear target must be held, not advanced"
            );
            assert_eq!(
                engaged_feedback(&routing),
                ChannelValue::Bool(false),
                "cycle {cycle}: the engine must report disengaged"
            );
        }
    }

    #[test]
    fn a_stale_engage_request_after_the_latch_cannot_restart_the_gear() {
        let pdi = mirror(vec![0x0f, 0, 0, 0, 0, 0]);
        let g = group(6, enabled_drive_inputs());
        let md = ();
        let latch = AtomicBool::new(false);
        let (mut engines, routing) = engaged_gear();
        copy_outputs_to_bus!(g, md, pdi, latch);
        gear_tick!(g, md, engines, true, latch);
        let held = target(&g);
        poison_after_partial_write(&pdi, 2);
        copy_outputs_to_bus!(g, md, pdi, latch);
        gear_tick!(g, md, engines, true, latch);

        // The slow plane (or a still-running scan thread) raises engage again.
        engage(&routing);
        for cycle in 0..3 {
            copy_outputs_to_bus!(g, md, pdi, latch);
            gear_tick!(g, md, engines, true, latch);
            assert_eq!(
                &g.wire()[..2],
                &[0, 0],
                "cycle {cycle}: enable stays dropped"
            );
            assert_eq!(target(&g), held, "cycle {cycle}: the gear stays held");
            assert_eq!(engaged_feedback(&routing), ChannelValue::Bool(false));
        }
    }

    #[test]
    fn the_latch_outlives_input_copies_and_later_writers() {
        let pdi = Mutex::new(PdiMirror {
            inputs: HashMap::from([(0, vec![0; 4])]),
            outputs: HashMap::from([(0, vec![0xff; 4])]),
        });
        let g = group(4, vec![1, 2, 3, 4]);
        let md = ();
        let latch = AtomicBool::new(false);
        let changes = AtomicU64::new(0);
        poison_after_partial_write(&pdi, 1);

        for cycle in 0..3 {
            // Something writes a fresh non-zero image into the (still
            // poisoned) mirror between cycles.
            lock_pdi(&pdi).outputs.get_mut(&0).unwrap().fill(0xAA);
            copy_outputs_to_bus!(g, md, pdi, latch);
            assert_eq!(
                g.wire(),
                vec![0; 4],
                "cycle {cycle}: later writer got through"
            );
            // The post-cycle input copy runs through the same lock and must
            // neither panic nor release the latch.
            copy_inputs_from_bus!(g, md, pdi, latch, changes);
            assert_eq!(
                lock_pdi(&pdi).inputs[&0],
                vec![1, 2, 3, 4],
                "inputs still flow"
            );
            assert!(latch.load(Ordering::Relaxed));
        }
    }

    /// Control: the safe state must not trigger without poison, or the whole
    /// thing is a switch that zeroes healthy plants.
    #[test]
    fn a_healthy_mirror_passes_through_untouched_and_never_latches() {
        let pdi = mirror(vec![0x0f, 0, 0, 0, 0, 0]);
        let g = group(6, enabled_drive_inputs());
        let md = ();
        let latch = AtomicBool::new(false);
        let (mut engines, routing) = engaged_gear();

        let mut last = 0;
        for cycle in 0..3 {
            copy_outputs_to_bus!(g, md, pdi, latch);
            gear_tick!(g, md, engines, true, latch);
            assert_eq!(
                &g.wire()[..2],
                &[0x0f, 0],
                "cycle {cycle}: enable delivered"
            );
            assert!(target(&g) > last, "cycle {cycle}: gear advancing");
            last = target(&g);
        }
        assert_eq!(engaged_feedback(&routing), ChannelValue::Bool(true));
        assert!(!latch.load(Ordering::Relaxed), "nothing latched");
        assert!(!pdi.is_poisoned());
    }

    #[test]
    fn a_device_with_a_poisoned_mirror_is_not_healthy() {
        let dev = tests::device_with_outputs(false);
        assert!(dev.is_healthy(), "precondition");
        let pdi = dev.pdi.clone();
        let _ = std::thread::spawn(move || {
            let _held = pdi.lock().unwrap();
            panic!("poison the PDI mirror");
        })
        .join();
        assert!(!dev.is_healthy(), "a torn mirror is not a healthy device");
    }
    /// The first lock that meets the poison need not be an output copy: the
    /// post-cycle input copy can be the one. It must latch and zero on its own,
    /// not leave that to a later output copy, and still deliver the inputs.
    #[test]
    fn an_input_copy_alone_latches_and_zeroes_the_poison() {
        let pdi = Mutex::new(PdiMirror {
            inputs: HashMap::from([(0, vec![0; 4])]),
            outputs: HashMap::from([(0, vec![0xff; 4])]),
        });
        let g = group(4, vec![1, 2, 3, 4]);
        let md = ();
        let latch = AtomicBool::new(false);
        let changes = AtomicU64::new(0);
        poison_after_partial_write(&pdi, 1);

        copy_inputs_from_bus!(g, md, pdi, latch, changes);

        assert!(latch.load(Ordering::Relaxed), "the input copy latched");
        let image = lock_pdi(&pdi);
        assert_eq!(image.outputs[&0], vec![0; 4], "and zeroed the outputs");
        assert_eq!(
            image.inputs[&0],
            vec![1, 2, 3, 4],
            "and still copied the inputs"
        );
    }

    /// The latch is what keeps the outputs safe, not the mutex flag: if the
    /// poison is ever cleared (nothing does today), the next writer's image
    /// must still not get through.
    #[test]
    fn the_latch_outlives_clearing_the_mutex_poison() {
        let pdi = mirror(vec![0xff; 4]);
        let g = group(4, vec![]);
        let md = ();
        let latch = AtomicBool::new(false);
        poison_after_partial_write(&pdi, 1);
        copy_outputs_to_bus!(g, md, pdi, latch);
        assert!(latch.load(Ordering::Relaxed));

        pdi.clear_poison();
        assert!(
            !pdi.is_poisoned(),
            "precondition: the mutex no longer says poisoned"
        );
        for cycle in 0..3 {
            lock_pdi(&pdi).outputs.get_mut(&0).unwrap().fill(0xaa);
            copy_outputs_to_bus!(g, md, pdi, latch);
            assert_eq!(
                g.wire(),
                vec![0; 4],
                "cycle {cycle}: a later image got through"
            );
            assert!(latch.load(Ordering::Relaxed));
        }
    }

    /// Held target is for a drive that is still enabled. A drive that is no
    /// longer in Operation Enabled makes the engine shadow its actual
    /// position instead, so a later enable cannot jump to a stale target.
    #[test]
    fn a_latched_gear_shadows_the_actual_position_when_the_drive_is_disabled() {
        let pdi = mirror(vec![0x0f, 0, 0, 0, 0, 0]);
        let mut g = group(6, enabled_drive_inputs());
        let md = ();
        let latch = AtomicBool::new(false);
        let (mut engines, routing) = engaged_gear();
        copy_outputs_to_bus!(g, md, pdi, latch);
        gear_tick!(g, md, engines, true, latch);
        assert!(
            target(&g) > 0,
            "precondition: the gear was driving a target"
        );
        poison_after_partial_write(&pdi, 2);

        // statusword 0x0040 is Switch On Disabled; actual position 1234.
        g.0[0].inputs[2..4].copy_from_slice(&0x0040u16.to_le_bytes());
        g.0[0].inputs[4..8].copy_from_slice(&1234i32.to_le_bytes());
        copy_outputs_to_bus!(g, md, pdi, latch);
        gear_tick!(g, md, engines, true, latch);

        assert_eq!(&g.wire()[..2], &[0, 0]);
        assert_eq!(target(&g), 1234, "the target follows the actual position");
        assert_eq!(engaged_feedback(&routing), ChannelValue::Bool(false));
    }

    /// A cycle whose previous exchange failed gives the engine stale inputs
    /// and `GearEngine::tick` returns early. The outputs must be safe on every
    /// such cycle; the `engaged` feedback is NOT asserted there because tick
    /// republishes the previous value (see `GearEngine::disengage`). The next
    /// good cycle must report disengaged and keep the target held.
    #[test]
    fn outputs_stay_safe_across_failed_exchanges_and_the_next_good_cycle_reports_disengaged() {
        let pdi = mirror(vec![0x0f, 0, 0, 0, 0, 0]);
        let g = group(6, enabled_drive_inputs());
        let md = ();
        let latch = AtomicBool::new(false);
        let (mut engines, routing) = engaged_gear();

        let mut last = 0;
        for _ in 0..2 {
            copy_outputs_to_bus!(g, md, pdi, latch);
            gear_tick!(g, md, engines, true, latch);
            assert!(target(&g) > last, "precondition: the gear advances");
            last = target(&g);
        }
        let held = last;
        poison_after_partial_write(&pdi, 2);

        for cycle in 0..3 {
            copy_outputs_to_bus!(g, md, pdi, latch);
            gear_tick!(g, md, engines, false, latch);
            assert!(latch.load(Ordering::Relaxed));
            assert_eq!(&g.wire()[..2], &[0, 0], "cycle {cycle}: controlword zero");
            assert_eq!(target(&g), held, "cycle {cycle}: target held");
        }

        copy_outputs_to_bus!(g, md, pdi, latch);
        gear_tick!(g, md, engines, true, latch);
        assert_eq!(&g.wire()[..2], &[0, 0]);
        assert_eq!(target(&g), held);
        assert_eq!(
            engaged_feedback(&routing),
            ChannelValue::Bool(false),
            "the first good cycle reports disengaged"
        );
    }
}

//! Per-adapter acknowledgements. Write by name, materialize the wire
//! vectors only for readers. A failed retry remains visible while pending.
use super::{
    panic_message, DeviceFailsafeError, FailsafeStatus, IoDevice, LatchAck, OutputLatchError,
};
use indexmap::{IndexMap, IndexSet};
use parking_lot::Mutex;
use std::{
    collections::HashSet,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

pub(super) type SharedFailsafeStatus = Arc<Delivery>;

#[derive(Default)]
pub(super) struct Delivery(Mutex<Option<Attempts>>);

#[derive(Default)]
struct Attempts {
    pending: IndexSet<String>,
    acknowledged: IndexSet<String>,
    errors: IndexMap<String, DeviceFailsafeError>,
}

impl Delivery {
    /// Even an empty batch matters: it distinguishes a latch with no
    /// connected adapters from a run that never made an attempt.
    pub(super) fn begin<'a>(&self, names: impl IntoIterator<Item = &'a str>) {
        let mut slot = self.0.lock();
        let batch = slot.get_or_insert_with(Attempts::default);
        let names = names.into_iter();
        batch
            .pending
            .reserve(names.size_hint().0.saturating_sub(batch.pending.len()));
        for name in names {
            if batch.pending.contains(name) {
                continue;
            }
            let key = batch
                .acknowledged
                .swap_take(name)
                .unwrap_or_else(|| name.to_owned());
            batch.pending.insert(key);
        }
    }

    pub(super) fn record(&self, name: &str, failure: Option<DeviceFailsafeError>) {
        let mut slot = self.0.lock();
        let batch = slot.get_or_insert_with(Attempts::default);
        let key = batch
            .pending
            .swap_take(name)
            .or_else(|| batch.errors.swap_remove_entry(name).map(|(key, _)| key))
            .unwrap_or_else(|| name.to_owned());
        if let Some(error) = failure {
            batch.acknowledged.swap_remove(name);
            batch.errors.insert(key, error);
        } else {
            batch.errors.swap_remove(name);
            batch.acknowledged.insert(key);
        }
    }

    pub(super) fn snapshot(&self) -> Option<FailsafeStatus> {
        self.0.lock().as_ref().map(|batch| FailsafeStatus {
            pending: batch.pending.iter().cloned().collect(),
            acknowledged: batch.acknowledged.iter().cloned().collect(),
            unconfirmed: batch.errors.values().cloned().collect(),
        })
    }

    pub(super) fn pending(&self) -> bool {
        self.0
            .lock()
            .as_ref()
            .is_some_and(|batch| !batch.pending.is_empty())
    }

    pub(super) fn retry_names(&self) -> HashSet<String> {
        self.0
            .lock()
            .as_ref()
            .map(|batch| batch.errors.keys().cloned().collect())
            .unwrap_or_default()
    }

    pub(super) fn failures(&self) -> Vec<DeviceFailsafeError> {
        self.0
            .lock()
            .as_ref()
            .map(|batch| batch.errors.values().cloned().collect())
            .unwrap_or_default()
    }

    pub(super) fn acknowledge(&self, ack: LatchAck, newly: bool) {
        let errors = self.failures();
        let _ = ack.send(if errors.is_empty() {
            Ok(newly)
        } else {
            Err(OutputLatchError::FailsafeUnconfirmed { errors })
        });
    }
}

/// The scan owner and a late reconnect can finish in either order.
/// Neither may overwrite the other one's evidence.
#[derive(Default)]
pub(super) struct ShutdownErrors {
    pub(super) scan: OnceLock<String>,
    pub(super) reconnect: OnceLock<String>,
}

impl ShutdownErrors {
    pub(super) fn message(&self) -> Option<String> {
        match (self.scan.get(), self.reconnect.get()) {
            (Some(scan), Some(reconnect)) => Some(format!("{scan}. {reconnect}")),
            (Some(reason), None) | (None, Some(reason)) => Some(reason.clone()),
            _ => None,
        }
    }

    pub(super) fn record(
        &self,
        attempts: &[DeviceFailsafeError],
        closes: &[String],
        retain: Option<String>,
    ) {
        let mut reasons = Vec::new();
        // Bound the summary sent to every error subscriber. The complete
        // adapter report and per-close logs remain available.
        if let Some(first) = attempts.first() {
            reasons.push(summary(
                format!(
                    "Safe-value write unconfirmed for {} ({})",
                    first.device, first.error
                ),
                attempts.len(),
            ));
        }
        if let Some(first) = closes.first() {
            reasons.push(summary(format!("Close failed for {first}"), closes.len()));
        }
        reasons.extend(retain);
        if !reasons.is_empty() {
            let _ = self.scan.set(reasons.join(". "));
        }
    }
}

fn summary(first: String, count: usize) -> String {
    if count == 1 {
        first
    } else {
        format!("{first} and {} more", count - 1)
    }
}

/// Isolate each adapter's asynchronous operation. A panic on one
/// transport must not unwind an unrelated device's shutdown.
pub(super) async fn isolate_device_call<F>(call: F) -> Result<Result<(), iocore::IoError>, String>
where
    F: std::future::Future<Output = Result<(), iocore::IoError>>,
{
    use futures_util::FutureExt;
    std::panic::AssertUnwindSafe(call)
        .catch_unwind()
        .await
        .map_err(|panic| panic_message(panic.as_ref()))
}

/// Publish an unconfirmed result after the observation window. The owner
/// continues its safe-value operation so a slow link can finish its sweep.
const FAILSAFE_ACK_TIMEOUT: Duration = Duration::from_secs(2);

/// Every runtime-owned safe-value pass uses the same per-device accounting
/// and panic boundary. Callers mark the target batch pending first.
pub(super) async fn attempt_device_failsafe(
    device: &mut dyn IoDevice,
    shared: &SharedFailsafeStatus,
) -> Result<(), DeviceFailsafeError> {
    let name = device.name().to_string();
    let started = Instant::now();
    let operation = isolate_device_call(device.enter_failsafe());
    tokio::pin!(operation);
    let outcome = match tokio::time::timeout(FAILSAFE_ACK_TIMEOUT, &mut operation).await {
        Ok(outcome) => outcome,
        Err(_) => {
            shared.record(
                &name,
                Some(DeviceFailsafeError {
                    device: name.clone(),
                    error: "safe-value acknowledgement timed out; attempt still in progress".into(),
                }),
            );
            tracing::warn!(device = %name, "adapter failsafe acknowledgement timed out");
            operation.await
        }
    };
    let result = match outcome {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(DeviceFailsafeError {
            device: name.clone(),
            error: error.to_string(),
        }),
        Err(panic) => Err(DeviceFailsafeError {
            device: name.clone(),
            error: format!("adapter panicked: {panic}"),
        }),
    };
    shared.record(&name, result.as_ref().err().cloned());
    tracing::info!(device = %name, elapsed_us = started.elapsed().as_micros() as u64,
        acknowledged = result.is_ok(), "adapter failsafe attempt finished");
    if let Err(error) = &result {
        tracing::error!(device = %error.device, error = %error.error, "adapter safe-value call unconfirmed; ordinary output inhibition is unchanged");
    }
    result
}

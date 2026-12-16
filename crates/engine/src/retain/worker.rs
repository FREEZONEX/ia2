use super::*;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct CheckpointReceipt {
    pub run_id: String,
    #[ts(type = "number")]
    pub data_generation: u64,
    #[ts(type = "number")]
    pub scan_count: u64,
    #[ts(type = "number")]
    pub sampled_at_unix_ms: u64,
    #[ts(type = "number")]
    pub completed_at_unix_ms: u64,
    pub sha256: String,
    pub storage: project::AtomicWriteReceipt,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct CheckpointExport {
    /// Exact bytes whose SHA256 appears in the receipt; preserves JSON spelling.
    pub checkpoint_json: String,
    pub receipt: CheckpointReceipt,
    pub state: RetainState,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum FinalSave {
    #[default]
    NotRequested,
    Pending,
    Durable,
    Unconfirmed,
    Failed,
    Skipped,
    TimedOut,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct PersistenceHealth {
    #[ts(type = "number")]
    pub data_generation: u64,
    #[ts(type = "number")]
    pub sampled_generation: u64,
    #[ts(type = "number | null")]
    pub pending_age_ms: Option<u64>,
    pub writing: bool,
    pub queued: bool,
    pub last_replacement: Option<CheckpointReceipt>,
    pub last_durable: Option<CheckpointReceipt>,
    pub last_error: Option<String>,
    pub final_save: FinalSave,
    pub budget_exceeded: bool,
    pub on_loss: project::LossAction,
    #[ts(type = "number | null")]
    pub max_loss_ms: Option<u64>,
}
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct RetainStatus {
    pub run_id: String,
    #[ts(as = "RetainPolicy")]
    pub policy: Arc<Published<RetainPolicy>>,
    pub attention: Option<String>,
    #[ts(as = "RecoveryResult")]
    pub recovery: Arc<Published<RecoveryResult>>,
    pub persistence: PersistenceHealth,
}
impl RetainStatus {
    /// Lease a complete serialized section, only if these bytes already
    /// belong to the run. Slice identity includes the length.
    pub fn shared_json(&self, data: &[u8]) -> Option<Arc<serde_json::value::RawValue>> {
        [self.policy.json.as_ref(), self.recovery.json.as_ref()]
            .into_iter()
            .flatten()
            .find(|raw| std::ptr::eq(raw.get().as_bytes(), data))
            .cloned()
    }
}

#[derive(Default)]
struct WriterStatus {
    last_replacement: Option<CheckpointReceipt>,
    last_durable: Option<CheckpointReceipt>,
    export: Option<Arc<CheckpointExport>>,
    last_error: Option<String>,
    final_save: FinalSave,
}

struct Observation {
    recovery: Arc<Published<RecoveryResult>>,
    last_error: Option<String>,
    pending_age_ms: Option<u64>,
    budget_exceeded: bool,
    attention: Option<String>,
}

/// HTTP readers can take the status locks. Scan-round publication uses only
/// atomics and try_send on a mailbox of capacity ONE; it never takes them.
static NEXT_CONTROL: AtomicU64 = AtomicU64::new(1);

pub struct RetainControl {
    id: u64,
    run_id: String,
    path: Option<PathBuf>,
    policy: Arc<Published<RetainPolicy>>,
    plan: Result<Plan, String>,
    recovery: Mutex<Arc<Published<RecoveryResult>>>,
    writer: Mutex<WriterStatus>,
    start: Instant,
    generation: AtomicU64,
    observed_scans: AtomicU64,
    sampled: AtomicU64,
    durable: AtomicU64,
    durable_sample_ms: AtomicU64,
    first_dirty_ms: AtomicU64,
    writing: AtomicBool,
    queued: AtomicU64,
    enabled: AtomicBool,
    active: AtomicBool,
    scan_active: AtomicBool,
    writer_failed: AtomicBool,
    resolution: std::sync::OnceLock<Option<ResolutionEvidence>>,
}
impl RetainControl {
    pub fn new(config: RetainConfig, units: &[crate::ProgramUnit]) -> Arc<Self> {
        let plan = Plan::from_units(
            if config.path.is_some() { units } else { &[] },
            &config.policy,
        );
        Self::from_plan(config, plan)
    }
    pub(crate) fn from_plan(config: RetainConfig, plan: Result<Plan, String>) -> Arc<Self> {
        let id = NEXT_CONTROL.fetch_add(1, Ordering::Relaxed);
        let run_id = format!(
            "{}-{}-{id}",
            std::process::id(),
            crate::monitor::wall_now_us()
        );
        Arc::new(Self {
            id,
            run_id,
            path: config.path,
            policy: Published::new(config.policy),
            plan,
            recovery: Mutex::new(Published::new(RecoveryResult::new(
                RecoveryKind::Pending,
                false,
                "RETAIN admission pending",
            ))),
            writer: Mutex::new(WriterStatus::default()),
            start: Instant::now(),
            generation: AtomicU64::new(0),
            observed_scans: AtomicU64::new(0),
            sampled: AtomicU64::new(0),
            durable: AtomicU64::new(0),
            durable_sample_ms: AtomicU64::new(0),
            first_dirty_ms: AtomicU64::new(u64::MAX),
            writing: AtomicBool::new(false),
            queued: AtomicU64::new(0),
            enabled: AtomicBool::new(false),
            active: AtomicBool::new(true),
            scan_active: AtomicBool::new(true),
            writer_failed: AtomicBool::new(false),
            resolution: std::sync::OnceLock::new(),
        })
    }
    pub(crate) fn prepare(self: &Arc<Self>) -> Result<(Restored, Option<RetainWriter>), String> {
        let plan = match &self.plan {
            Ok(p) => p,
            Err(e) => {
                *self.recovery.lock() = Published::new(RecoveryResult::new(
                    RecoveryKind::ConfigurationError,
                    false,
                    e,
                ));
                self.finish_without_writer();
                return Err(e.clone());
            }
        };
        let mut prepared = storage::prepare(self.path.as_deref(), &self.policy, plan);
        let _ = self.resolution.set(prepared.result.resolution.clone());
        let writer = if let Some(mut lease) = prepared.lease {
            match RetainWriter::spawn(self.clone(), move |bytes| lease.save_bytes(bytes)) {
                Ok(writer) => Some(writer),
                Err(error) => {
                    let result = &mut prepared.result;
                    result.kind = RecoveryKind::ProtectionFailed;
                    result.admitted = false;
                    result.writes_enabled = false;
                    result.reason = format!("cannot start RETAIN writer: {error}");
                    None
                }
            }
        } else {
            None
        };
        let recovery = Published::new(prepared.result);
        self.enabled
            .store(recovery.writes_enabled, Ordering::Release);
        *self.recovery.lock() = recovery.clone();
        if !recovery.admitted {
            self.finish_without_writer();
            return Err(recovery.reason.clone());
        }
        Ok((prepared.restored, writer))
    }

    pub(crate) fn run_id(&self) -> &str {
        &self.run_id
    }

    // Keep the panel and alarm supervisor independent of the number of
    // recovery keys and configured required entries.
    fn observe(
        &self,
        recovery: Arc<Published<RecoveryResult>>,
        writer: &WriterStatus,
    ) -> Observation {
        let pending_age_ms = self.pending_age();
        let budget_exceeded = self.exceeds_budget(pending_age_ms);
        let last_error = writer.last_error.clone().or_else(|| {
            self.writer_failed
                .load(Ordering::Acquire)
                .then(|| "RETAIN writer panicked".into())
        });
        let attention = if !recovery.admitted && recovery.kind != RecoveryKind::Pending
            || recovery.kind == RecoveryKind::ColdStart
        {
            Some(recovery.reason.clone())
        } else if let Some(error) = &last_error {
            Some(error.clone())
        } else if budget_exceeded {
            Some("RETAIN persistence loss budget exceeded".into())
        } else {
            None
        };
        Observation {
            recovery,
            last_error,
            pending_age_ms,
            budget_exceeded,
            attention,
        }
    }

    pub fn attention(&self) -> Option<String> {
        let recovery = self.recovery.lock().clone();
        self.observe(recovery, &self.writer.lock()).attention
    }

    pub fn status(&self) -> RetainStatus {
        let recovery = self.recovery.lock().clone();
        let writer = self.writer.lock();
        let Observation {
            recovery,
            last_error,
            pending_age_ms,
            budget_exceeded,
            attention,
        } = self.observe(recovery, &writer);
        RetainStatus {
            run_id: self.run_id.clone(),
            policy: self.policy.clone(),
            attention,
            recovery,
            persistence: PersistenceHealth {
                data_generation: self.generation.load(Ordering::Acquire),
                sampled_generation: self.sampled.load(Ordering::Acquire),
                pending_age_ms,
                writing: self.writing.load(Ordering::Acquire),
                queued: self.queued.load(Ordering::Acquire) > 0,
                last_replacement: writer.last_replacement.clone(),
                last_durable: writer.last_durable.clone(),
                last_error,
                final_save: writer.final_save,
                budget_exceeded,
                on_loss: self.policy.on_loss,
                max_loss_ms: self.policy.max_loss_ms,
            },
        }
    }
    pub fn supervise(self: &Arc<Self>, alarms: Arc<Mutex<crate::monitor::AlarmEngine>>) {
        alarms.lock().set_retain_owner(self.id);
        let control = self.clone();
        tokio::spawn(async move {
            loop {
                let attention = control.attention();
                let done = !control.active.load(Ordering::Acquire)
                    && !control.scan_active.load(Ordering::Acquire);
                if done {
                    let mut engine = alarms.lock();
                    engine.note_retain(
                        control.id,
                        attention.as_deref(),
                        crate::monitor::wall_now_us(),
                    );
                    break;
                }
                if let Some(mut engine) = alarms.try_lock() {
                    engine.note_retain(
                        control.id,
                        attention.as_deref(),
                        crate::monitor::wall_now_us(),
                    );
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
    }
    pub fn checkpoint(&self) -> Option<Arc<CheckpointExport>> {
        self.writer.lock().export.clone()
    }
    /// Explicit handling never un-latches or restarts a runtime. The owning
    /// process must be stopped; the on-disk lease also excludes other processes.
    pub fn resolve(&self, request: &ResolveRequest) -> Result<ResolveResult, String> {
        if self.active.load(Ordering::Acquire) || self.scan_active.load(Ordering::Acquire) {
            return Err("stop this run and wait for its RETAIN writer before resolving".into());
        }
        storage::resolve(
            self.path.as_deref(),
            &self.policy,
            self.plan.as_ref().map_err(Clone::clone)?,
            request,
        )
    }
    pub(crate) fn entries(&self) -> &[Entry] {
        self.plan.as_ref().map_or(&[], |p| p.entries.as_slice())
    }
    pub(crate) fn sample_interval(&self) -> Duration {
        Duration::from_millis(self.policy.sample_interval_ms)
    }
    pub(crate) fn mark_scan(&self, scan: u64) {
        if !self.enabled.load(Ordering::Relaxed) {
            return;
        }
        let previous = self.observed_scans.swap(scan, Ordering::Relaxed);
        self.mark_change(scan.saturating_sub(previous));
    }
    /// The same offset indexes all three RETAIN buffers for the life of the run.
    pub(crate) fn mark_write(&self, unit: usize, slot: u16) -> Option<usize> {
        let index = self
            .entries()
            .binary_search_by_key(&(unit, slot), |e| (e.unit, e.slot))
            .ok()?;
        self.mark_change(1);
        Some(index)
    }
    fn mark_change(&self, count: u64) {
        if count > 0 && self.enabled.load(Ordering::Acquire) {
            if self.generation.load(Ordering::Acquire) == self.durable.load(Ordering::Acquire) {
                self.first_dirty_ms
                    .store(self.elapsed_ms(), Ordering::Release);
            }
            self.generation.fetch_add(count, Ordering::Release);
        }
    }
    fn elapsed_ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }
    fn pending_age(&self) -> Option<u64> {
        (self.enabled.load(Ordering::Acquire)
            && self.generation.load(Ordering::Acquire) > self.durable.load(Ordering::Acquire))
        .then(|| {
            self.elapsed_ms().saturating_sub(
                self.first_dirty_ms
                    .load(Ordering::Acquire)
                    .max(self.durable_sample_ms.load(Ordering::Acquire)),
            )
        })
    }
    pub(crate) fn budget_exceeded(&self) -> bool {
        self.exceeds_budget(self.pending_age())
    }
    fn exceeds_budget(&self, pending_age_ms: Option<u64>) -> bool {
        self.policy
            .max_loss_ms
            .zip(pending_age_ms)
            .is_some_and(|(budget, age)| age > budget)
    }
    pub(crate) fn must_inhibit(&self) -> bool {
        self.policy.on_loss == project::LossAction::Inhibit && self.budget_exceeded()
    }
    pub(crate) fn finish_without_writer(&self) {
        self.active.store(false, Ordering::Release);
        self.writer.lock().final_save = FinalSave::Skipped;
    }

    /// A previous write, even of the same generation, cannot acknowledge
    /// the final sample. A stopped partial scan deliberately has no sample.
    pub(crate) fn final_error(&self) -> Option<String> {
        let writer = self.writer.lock();
        let reason = match writer.final_save {
            FinalSave::Failed => "failed",
            FinalSave::Unconfirmed => "directory sync unconfirmed",
            FinalSave::TimedOut => return Some("Final RETAIN checkpoint timed out".into()),
            FinalSave::NotRequested
            | FinalSave::Pending
            | FinalSave::Skipped
            | FinalSave::Durable => return None,
        };
        let mut message = format!("Final RETAIN checkpoint {reason}");
        if let Some(error) = &writer.last_error {
            message.push_str(": ");
            message.push_str(error);
        }
        Some(message)
    }
    pub(crate) fn scan_finished(&self) {
        self.scan_active.store(false, Ordering::Release);
    }
    pub fn mark_final_timeout(&self) {
        self.writer.lock().final_save = FinalSave::TimedOut;
    }
}

struct Sample {
    raw: Vec<u64>,
    generation: u64,
    scan_count: u64,
    sampled_at_unix_ms: u64,
    sampled_ms: u64,
    final_sample: bool,
}
struct Activity(Arc<RetainControl>);
impl Drop for Activity {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.writer_failed.store(true, Ordering::Release);
        }
        self.0.writing.store(false, Ordering::Release);
        self.0.queued.store(0, Ordering::Release);
        self.0.active.store(false, Ordering::Release);
    }
}

pub(crate) struct RetainWriter {
    control: Arc<RetainControl>,
    samples: Option<mpsc::Sender<Sample>>,
    final_sample: Option<Sample>,
    capture_error: Option<&'static str>,
    buffers: mpsc::Receiver<Vec<u64>>,
    spare: Option<Vec<u64>>,
    completion: oneshot::Receiver<FinalSave>,
}
impl RetainWriter {
    fn spawn(
        control: Arc<RetainControl>,
        save: impl FnMut(&[u8]) -> Result<(project::AtomicWriteReceipt, String), String>
            + Send
            + 'static,
    ) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel::<Sample>(1);
        // One writer, one queued sample and a final sample taken before
        // adapter shutdown. All three buffers are allocated at activation.
        let (recycle, buffers) = mpsc::channel(3);
        let plan = control
            .plan
            .as_ref()
            .map_err(|e| std::io::Error::other(e.clone()))?;
        for _ in 0..3 {
            recycle
                .try_send(plan.capture.buffer(plan.entries.len()))
                .expect("new buffer pool");
        }
        // A thread creation failure must also release the checkpoint lease.
        // A job enqueued on a shared blocking pool can outlive admission.
        let shared = control.clone();
        let (finished, completion) = oneshot::channel();
        std::thread::Builder::new()
            .name("ia2-retain".into())
            .spawn(move || {
                let activity = Activity(shared.clone());
                let result = Self::persist(&shared, rx, recycle, save);
                // Both the lease and the activity flag are gone before the
                // scan thread can announce a completed teardown.
                drop(activity);
                let _ = finished.send(result);
            })?;
        Ok(Self {
            control,
            samples: Some(tx),
            final_sample: None,
            capture_error: None,
            buffers,
            spare: None,
            completion,
        })
    }

    fn persist(
        shared: &RetainControl,
        mut rx: mpsc::Receiver<Sample>,
        recycle: mpsc::Sender<Vec<u64>>,
        mut save: impl FnMut(&[u8]) -> Result<(project::AtomicWriteReceipt, String), String>,
    ) -> FinalSave {
        let plan = shared.plan.as_ref().expect("validated RETAIN plan");
        let mut final_save = FinalSave::Skipped;
        let mut spare = None;
        while let Some(sample) = rx.blocking_recv() {
            shared.queued.fetch_sub(1, Ordering::AcqRel);
            shared.writing.store(true, Ordering::Release);
            let (mut state, bytes) = spare.take().unwrap_or_else(|| {
                let mut state = plan.initial.clone();
                state.resolution = shared.resolution.get().cloned().flatten();
                (state, Vec::new())
            });
            plan.fill(&mut state, &sample.raw);
            state.data_generation = sample.generation;
            state.scan_count = sample.scan_count;
            state.saved_at_unix_ms = sample.sampled_at_unix_ms;
            let _ = recycle.try_send(sample.raw);
            let mut checkpoint_json = String::new();
            let result = codec::encode(&state, bytes).and_then(|text| {
                checkpoint_json = text;
                save(checkpoint_json.as_bytes())
            });
            let outcome = match result {
                Ok((storage, sha256)) => {
                    let receipt = CheckpointReceipt {
                        run_id: shared.run_id.clone(),
                        data_generation: sample.generation,
                        scan_count: sample.scan_count,
                        sampled_at_unix_ms: sample.sampled_at_unix_ms,
                        completed_at_unix_ms: now_ms(),
                        sha256,
                        storage,
                    };
                    let mut status = shared.writer.lock();
                    status.last_replacement = Some(receipt.clone());
                    if receipt.storage.durable {
                        status.last_error = None;
                        status.last_durable = Some(receipt.clone());
                        let old = status.export.replace(Arc::new(CheckpointExport {
                            checkpoint_json,
                            receipt,
                            state,
                        }));
                        shared
                            .durable_sample_ms
                            .store(sample.sampled_ms, Ordering::Release);
                        shared.durable.store(sample.generation, Ordering::Release);
                        drop(status);
                        // An active export keeps its original receipt and bytes.
                        // Never wait for it and never clone it under the lock.
                        spare = old
                            .and_then(Arc::into_inner)
                            .map(|old| (old.state, old.checkpoint_json.into_bytes()));
                        FinalSave::Durable
                    } else {
                        status.last_error = receipt.storage.directory_sync_error;
                        spare = Some((state, checkpoint_json.into_bytes()));
                        FinalSave::Unconfirmed
                    }
                }
                Err(e) => {
                    tracing::warn!(error=%e,"RETAIN checkpoint failed");
                    shared.writer.lock().last_error = Some(e);
                    spare = Some((state, checkpoint_json.into_bytes()));
                    FinalSave::Failed
                }
            };
            // A paused run can have many samples with the same generation.
            // Only this particular write can confirm the final checkpoint.
            if sample.final_sample {
                final_save = outcome;
            }
            shared.writing.store(false, Ordering::Release);
        }
        final_save
    }

    /// Scan side. Copy raw cells in plan order only after reserving capacity.
    /// A partial image can never displace the last complete checkpoint.
    pub(crate) fn sample(
        &mut self,
        read: impl FnOnce(&crate::capture::Capture, &mut [u64]) -> Option<()>,
        scan_count: u64,
        final_sample: bool,
    ) {
        let permit = if final_sample {
            None
        } else {
            let Some(permit) = self.samples.as_ref().and_then(|tx| tx.try_reserve().ok()) else {
                return;
            };
            Some(permit)
        };
        let Some(mut raw) = self
            .spare
            .take()
            .or_else(|| crate::runtime::receive_ready(&mut self.buffers))
        else {
            if final_sample {
                self.capture_error = Some("no buffer for final RETAIN sample");
            }
            return;
        };
        let plan = self.control.plan.as_ref().expect("validated RETAIN plan");
        if read(&plan.capture, &mut raw).is_none() {
            if final_sample {
                self.capture_error = Some("unable to capture final RETAIN values");
            }
            self.spare = Some(raw);
            return;
        }
        let generation = self.control.generation.load(Ordering::Acquire);
        let sample = Sample {
            raw,
            generation,
            scan_count,
            sampled_at_unix_ms: now_ms(),
            sampled_ms: self.control.elapsed_ms(),
            final_sample,
        };
        if let Some(permit) = permit {
            self.control.queued.fetch_add(1, Ordering::AcqRel);
            self.control.sampled.store(generation, Ordering::Release);
            permit.send(sample);
        } else {
            self.final_sample = Some(sample);
        }
    }

    /// Called after device teardown, outside all scan rounds. Timeout does not
    /// cancel a blocking OS write: the worker keeps its exclusive lease until
    /// it actually exits; a replacement run cannot race it.
    pub(crate) async fn finish(mut self) {
        self.control.writer.lock().final_save = FinalSave::Pending;
        let tx = self.samples.take().unwrap();
        let shared = self.control.clone();
        let capture_error = self.capture_error;
        let wait = async {
            if let Some(sample) = self.final_sample.take() {
                shared.sampled.store(sample.generation, Ordering::Release);
                let permit = tx
                    .reserve()
                    .await
                    .map_err(|_| "RETAIN writer closed".to_string())?;
                shared.queued.fetch_add(1, Ordering::AcqRel);
                permit.send(sample);
            }
            drop(tx);
            let outcome = self
                .completion
                .await
                .map_err(|_| "RETAIN writer exited without a receipt".to_owned())?;
            // A failed capture must also drain any queued periodic write.
            match capture_error {
                Some(error) => Err(error.to_owned()),
                None => Ok(outcome),
            }
        };
        let result = tokio::time::timeout(Duration::from_secs(2), wait).await;
        let mut status = shared.writer.lock();
        status.final_save = match result {
            Err(_) => FinalSave::TimedOut,
            Ok(Err(e)) => {
                status.last_error = Some(e);
                FinalSave::Failed
            }
            Ok(Ok(outcome)) => outcome,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn control(action: project::LossAction) -> Arc<RetainControl> {
        let compiled =
            crate::compile("PROGRAM main VAR RETAIN value : DINT; END_VAR END_PROGRAM").unwrap();
        let units = [crate::ProgramUnit {
            instance: "a".into(),
            task_name: "t".into(),
            interval_ms: 10,
            priority: 1,
            compiled,
        }];
        let control = RetainControl::new(
            RetainConfig {
                path: Some(PathBuf::from("unused")),
                policy: RetainPolicy {
                    project_id: Some("test".into()),
                    max_loss_ms: Some(20),
                    on_loss: action,
                    ..Default::default()
                },
            },
            &units,
        );
        control.enabled.store(true, Ordering::Release);
        *control.recovery.lock() =
            Published::new(RecoveryResult::new(RecoveryKind::FirstStart, true, "test"));
        control
    }
    fn raw(n: u64) -> impl FnOnce(&crate::capture::Capture, &mut [u64]) -> Option<()> {
        move |_, values| {
            let [value] = values else { return None };
            *value = n;
            Some(())
        }
    }
    #[tokio::test]
    async fn stalled_disk_has_one_pending_sample_growing_age_and_final_receipt() {
        let control = control(project::LossAction::Inhibit);
        let (entered, mut receives) = mpsc::unbounded_channel();
        let (release, blocker) = std::sync::mpsc::channel();
        let mut writer = RetainWriter::spawn(control.clone(), move |json| {
            let s: RetainState = serde_json::from_slice(json).unwrap();
            entered.send(s.scan_count).unwrap();
            if s.scan_count == 1 {
                blocker.recv().unwrap();
            }
            Ok((
                project::AtomicWriteReceipt {
                    replaced: true,
                    durable: true,
                    directory_sync_error: None,
                },
                "hash".into(),
            ))
        })
        .unwrap();
        control.mark_scan(1);
        writer.sample(raw(1), 1, false);
        assert_eq!(receives.recv().await, Some(1));
        for n in 2..1000 {
            control.mark_scan(n);
            writer.sample(raw(n), n, false);
        }
        tokio::time::sleep(Duration::from_millis(35)).await;
        let status = control.status();
        assert!(status.persistence.writing);
        assert!(status.persistence.queued);
        assert!(status.persistence.pending_age_ms.unwrap() >= 20);
        assert!(control.must_inhibit());
        assert_eq!(control.queued.load(Ordering::Acquire), 1);
        control.mark_scan(1000);
        writer.sample(raw(1000), 1000, true);
        release.send(()).unwrap();
        writer.finish().await;
        let status = control.status();
        assert_eq!(status.persistence.final_save, FinalSave::Durable);
        assert_eq!(status.persistence.last_durable.unwrap().scan_count, 1000);
        assert_eq!(status.persistence.pending_age_ms, None);
        assert_eq!(
            control.checkpoint().unwrap().state.vars["a.value"].bits,
            "1000"
        );
    }
    #[tokio::test]
    async fn write_and_directory_sync_failures_are_distinct_and_final_save_is_honest() {
        for directory_sync in [false, true] {
            let control = control(project::LossAction::Warn);
            let mut writer = RetainWriter::spawn(control.clone(), move |_| {
                if directory_sync {
                    Ok((
                        project::AtomicWriteReceipt {
                            replaced: true,
                            durable: false,
                            directory_sync_error: Some("directory sync unsupported".into()),
                        },
                        "hash".into(),
                    ))
                } else {
                    Err("disk full / write / file sync / rename denied".into())
                }
            })
            .unwrap();
            control.mark_scan(7);
            writer.sample(raw(7), 7, true);
            writer.finish().await;
            let status = control.status();
            assert!(status.persistence.last_durable.is_none());
            assert!(status.persistence.last_error.is_some());
            assert_eq!(
                status.persistence.last_replacement.is_some(),
                directory_sync
            );
            assert_eq!(
                status.persistence.final_save,
                if directory_sync {
                    FinalSave::Unconfirmed
                } else {
                    FinalSave::Failed
                }
            );
            assert!(control.checkpoint().is_none());
        }
    }
    #[tokio::test]
    async fn final_timeout_is_retained_even_if_the_write_later_completes() {
        let control = control(project::LossAction::Warn);
        let (release, blocker) = std::sync::mpsc::channel();
        let mut writer = RetainWriter::spawn(control.clone(), move |_| {
            blocker.recv().unwrap();
            Ok((
                project::AtomicWriteReceipt {
                    replaced: true,
                    durable: true,
                    directory_sync_error: None,
                },
                "hash".into(),
            ))
        })
        .unwrap();
        control.mark_scan(1);
        writer.sample(raw(1), 1, true);
        writer.finish().await;
        assert_eq!(control.status().persistence.final_save, FinalSave::TimedOut);
        assert!(control.active.load(Ordering::Acquire));
        release.send(()).unwrap();
        for _ in 0..100 {
            if !control.active.load(Ordering::Acquire) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(control.status().persistence.final_save, FinalSave::TimedOut);
        assert!(control.status().persistence.last_durable.is_some());
    }
    #[tokio::test]
    async fn writer_panic_does_not_authorize_resolution_during_a_live_scan() {
        let control = control(project::LossAction::Warn);
        let mut writer =
            RetainWriter::spawn(control.clone(), |_| panic!("injected storage worker panic"))
                .unwrap();
        control.mark_scan(1);
        writer.sample(raw(1), 1, true);
        writer.finish().await;
        assert_eq!(control.status().persistence.final_save, FinalSave::Failed);
        assert!(control.status().persistence.last_error.is_some());
        assert!(!control.active.load(Ordering::Acquire));
        let request = ResolveRequest {
            expected_source_sha256: digest(&[]),
            migration_source_sha256: None,
            action: ResolutionAction::ColdStart,
            initialize_required: false,
            attested_source_identity: None,
            rules: vec![],
        };
        assert!(control
            .resolve(&request)
            .unwrap_err()
            .contains("stop this run"));
        control.scan_finished();
        assert!(!control.scan_active.load(Ordering::Acquire));
    }
}

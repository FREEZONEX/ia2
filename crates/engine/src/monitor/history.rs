//! Embedded zero-config historian.
//!
//! Samples the live snapshot stream at a fixed cadence (default 1 Hz)
//! into a bounded window of shared frames (up to 7200 samples ≈ 2 h), and
//! — when given a directory — appends the same samples as JSONL
//! segments. Runs have separate time origins. The last sampled run
//! remains available for investigation after a restart.
//!
//! Query serves min/max/last buckets so a trend over any window is one
//! HTTP GET — no client-side accumulation, no history lost on reload.

mod persistence;
mod query;
mod replay;
mod row;

use row::{RowValues, Sources};

pub use query::{HistoryError, HistoryQuery};

use indexmap::IndexSet;
use persistence::{PersistQueue, Row};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;

use parking_lot::RwLock;
use serde::Serialize;
use ts_rs::TS;

use crate::runtime::{VarSnapshot, VarValue};

/// Default sampling cadence — one sample per second per variable.
pub const DEFAULT_SAMPLE_INTERVAL_US: u64 = 1_000_000;
/// Default frame capacity (2 h at 1 Hz).
pub const DEFAULT_CAPACITY: usize = 7200;
/// A schedule can expose over 100,000 tags. Enforce an aggregate
/// ceiling as well as a per-series window, including on disk replay.
const MAX_SAMPLES: usize = 2_097_152;

/// One downsampled bucket of a variable's history.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct HistoryPoint {
    /// Bucket start, microseconds.
    pub t_us: u64,
    pub min: f64,
    pub max: f64,
    /// Last sample in the bucket — what a stepped trend line draws.
    pub v: f64,
    /// True if any sample in this bucket was stale; do not plot as live data.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub stale: Option<bool>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct HistorySeries {
    pub name: String,
    pub points: Vec<HistoryPoint>,
}

/// Full response of GET /history — series plus the window the data
/// actually covers, so clients can render "history starts here".
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct HistoryResponse {
    /// Identifies the clock used by every point in this response.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub run_id: Option<String>,
    /// The current response names the last sampled run, when available.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub previous_run_id: Option<String>,
    pub series: Vec<HistorySeries>,
    /// Oldest sample time held for any requested variable (0 = none).
    pub oldest_us: u64,
    pub sample_interval_us: u64,
}

/// A non-finite value represents an absent point. Such values never
/// reach a bucket or the on-disk numeric map.
#[derive(Clone, Copy)]
struct Cell {
    value: f64,
    stale: bool,
}

impl PartialEq for Cell {
    fn eq(&self, other: &Self) -> bool {
        self.value.to_bits() == other.value.to_bits() && self.stale == other.stale
    }
}

impl Cell {
    fn read(var: &VarValue) -> Option<Self> {
        let value = var.numeric.filter(|v| v.is_finite())?;
        let stale = var.input.as_ref().is_some_and(|q| q.stale);
        Some(Self { value, stale })
    }

    const ABSENT: Self = Self {
        value: f64::NAN,
        stale: false,
    };
}

#[derive(Clone)]
struct Frame {
    stride: usize,
    offset: usize,
    timestamp: u64,
    cells: Arc<RowValues>,
}

impl Frame {
    fn new(timestamp: u64, cells: Arc<RowValues>) -> Self {
        Self {
            timestamp,
            cells,
            stride: 1,
            offset: 0,
        }
    }

    fn get(&self, index: usize) -> Option<Cell> {
        self.cells
            .get(index * self.stride + self.offset)
            .copied()
            .filter(|c| c.value.is_finite())
    }
}

/// Readers pin one immutable view. A concurrent sample need only copy
/// the frame handles. The tag index and numeric payloads stay shared.
#[derive(Clone, Default)]
struct Recording {
    run_id: Option<Arc<str>>,
    names: Arc<IndexSet<Arc<str>>>,
    frames: VecDeque<Frame>,
}

/// At most two time origins share a fixed point budget. Never store
/// snapshot strings or input metadata beyond the single comparison image.
struct Windows {
    pending: usize,
    current: Arc<Recording>,
    previous: Option<Arc<Recording>>,
    sources: Sources,
    last_sample_us: u64,
    capacity: usize,
    budget: usize,
}

impl Windows {
    fn new(capacity: usize) -> Self {
        Self {
            current: Arc::default(),
            pending: 0,
            previous: None,
            sources: Sources::default(),
            last_sample_us: 0,
            capacity,
            budget: MAX_SAMPLES,
        }
    }

    fn reset(&mut self, run_id: Option<&str>) {
        self.current = Arc::new(Recording {
            run_id: run_id.map(Arc::from),
            ..Recording::default()
        });
        self.sources = Sources::default();
        self.pending = 0;
        self.last_sample_us = 0;
    }

    fn start(&mut self, run_id: &str) {
        if self.current.run_id.as_deref() == Some(run_id) {
            return;
        }
        // A short run can stop before its first sample. Preserve the
        // last recording until a successor has actually sampled data.
        if !self.current.frames.is_empty() {
            self.trim(MAX_SAMPLES / 2);
            let occupied = self.current.frames.len() * self.current.names.len();
            self.budget = MAX_SAMPLES - occupied;
            self.previous = Some(self.current.clone());
        }
        self.reset(Some(run_id));
    }

    fn trim(&mut self, budget: usize) -> bool {
        let limit = self.capacity.min(budget / self.current.names.len().max(1));
        let discard = self.current.frames.len().saturating_sub(limit);
        if discard != 0 {
            Arc::make_mut(&mut self.current).frames.drain(..discard);
        }
        self.current.frames.len() >= limit
    }

    fn begin(&mut self, run_id: Option<&str>, timestamp: u64, interval: u64) -> bool {
        if self.current.run_id.as_deref() != run_id || timestamp < self.last_sample_us {
            self.reset(run_id);
        }
        if timestamp - self.last_sample_us < interval {
            return false;
        }
        self.last_sample_us = timestamp;
        true
    }

    // Stable column numbers let a variable become numeric partway
    // through a run. Earlier frames have no entry for the new column.
    fn column(&mut self, name: &str) -> Option<usize> {
        if let Some(i) = self.current.names.get_index_of(name) {
            return Some(i);
        }
        let i = self.current.names.len();
        if i >= ia2_st::MAX_PUBLIC_SYMBOLS {
            return None;
        }
        let name: Arc<str> = name.into();
        let view = Arc::make_mut(&mut self.current);
        Arc::make_mut(&mut view.names).insert(name);
        Some(i)
    }

    fn collect<'a>(&mut self, values: impl Iterator<Item = (&'a str, Cell)>) -> Option<Vec<Cell>> {
        let mut cells = Vec::with_capacity(self.current.names.len());
        for (name, cell) in values {
            if self
                .current
                .names
                .get_index(cells.len())
                .is_some_and(|n| n.as_ref() == name)
            {
                cells.push(cell);
            } else if let Some(i) = self.column(name) {
                if i >= cells.len() {
                    cells.resize(i + 1, Cell::ABSENT);
                }
                cells[i] = cell;
            }
        }
        (!cells.is_empty()).then_some(cells)
    }

    fn sample(&mut self, vars: &[Arc<VarValue>]) -> Option<Arc<RowValues>> {
        if let Some(last) = self.current.frames.back() {
            if let Some(row) = self.sources.reuse(vars, &last.cells) {
                return Some(row);
            }
        }
        self.sources.clear();
        let cells = self.collect(
            vars.iter()
                .filter_map(|var| Some((var.name.as_str(), Cell::read(var)?))),
        )?;
        if let Some(last) = self.current.frames.back() {
            if self
                .sources
                .observe(vars, &self.current.names, &last.cells, &cells)
            {
                return Some(last.cells.clone());
            }
        }
        Some(Arc::new(RowValues::from_values(cells)))
    }

    fn push(&mut self, frame: Frame) {
        let view = Arc::make_mut(&mut self.current);
        if self.pending == Recording::BLOCK {
            view.seal();
            self.pending = 0;
        }
        self.pending += 1;
        view.frames.push_back(frame);
        self.trim(self.budget);
    }
}

impl Recording {
    const BLOCK: usize = 16;

    // Keep recent samples in arrival order. Pack completed groups by
    // tag so a long trend can read adjacent values together. Never
    // copy more than 256 KiB at a time or expand a constant group.
    fn seal(&mut self) {
        let width = self.names.len();
        let Some(start) = self.frames.len().checked_sub(Self::BLOCK) else {
            return;
        };
        if width * Self::BLOCK * std::mem::size_of::<Cell>() > 256 * 1024 {
            return;
        }
        let group = self.frames.range(start..);
        let first = &self.frames[start].cells;
        if group.clone().all(|f| Arc::ptr_eq(&f.cells, first)) {
            return;
        }
        let mut packed = Vec::with_capacity(Self::BLOCK * width);
        for i in 0..width {
            for f in group.clone() {
                packed.push(f.cells.get(i).copied().unwrap_or(Cell::ABSENT));
            }
        }
        let packed = Arc::new(RowValues::from_values(packed));
        for (offset, f) in self.frames.range_mut(start..).enumerate() {
            f.offset = offset;
            f.stride = Self::BLOCK;
            f.cells = packed.clone();
        }
    }
}

/// Thread-safe historian handle, cheap to share behind an Arc.
pub struct Historian {
    inner: RwLock<Windows>,
    sample_interval_us: u64,
    /// `None` for an in-memory historian (the IDE server's).
    persist: Option<PersistQueue>,
}

impl Historian {
    pub fn new(sample_interval_us: u64, capacity: usize, persist_dir: Option<PathBuf>) -> Self {
        Self::open(sample_interval_us, capacity, persist_dir, None)
    }

    pub(crate) fn for_edge(dir: PathBuf, scope: String) -> Self {
        Self::open(
            DEFAULT_SAMPLE_INTERVAL_US,
            DEFAULT_CAPACITY,
            Some(dir),
            Some(scope),
        )
    }

    fn open(
        sample_interval_us: u64,
        capacity: usize,
        dir: Option<PathBuf>,
        scope: Option<String>,
    ) -> Self {
        let mut inner = Windows::new(capacity);
        let persist = dir.map(|dir| PersistQueue::open(dir, &mut inner, scope));
        Self {
            inner: RwLock::new(inner),
            sample_interval_us: sample_interval_us.max(100_000),
            persist,
        }
    }

    /// A historian whose persistence goes to `sink` instead of segment files,
    /// to exercise the queue (a sink that blocks stands in for a stalled disk).
    #[cfg(test)]
    fn with_sink(
        sample_interval_us: u64,
        capacity: usize,
        queue_lines: usize,
        flush_wait: std::time::Duration,
        mut sink: Box<dyn FnMut(&str) + Send>,
    ) -> Self {
        Self {
            inner: RwLock::new(Windows::new(capacity)),
            sample_interval_us: sample_interval_us.max(100_000),
            persist: Some(PersistQueue::spawn(
                queue_lines,
                flush_wait,
                None,
                move |s| {
                    sink(s);
                    Ok(())
                },
            )),
        }
    }

    /// Samples lost to queue saturation or a failed disk write.
    pub fn persist_dropped(&self) -> u64 {
        self.persist.as_ref().map_or(0, PersistQueue::dropped)
    }

    /// Zero-config in-memory historian (IDE-side default).
    pub fn in_memory() -> Self {
        Self::new(DEFAULT_SAMPLE_INTERVAL_US, DEFAULT_CAPACITY, None)
    }

    /// Drop both windows (project closed). Persistence files are left
    /// alone — they belong to the edge's post-mortem story.
    pub fn clear(&self) {
        let mut windows = self.inner.write();
        *windows = Windows::new(windows.capacity);
    }

    /// Called before publishing the run, including when recovery is
    /// rejected and a first snapshot may never arrive.
    pub fn start_run(&self, run_id: &str) {
        self.inner.write().start(run_id);
    }

    /// Only finite numeric and Boolean values are recorded.
    pub fn note_snapshot(&self, snap: &VarSnapshot) {
        let mut inner = self.inner.write();
        let run_id = snap.run_id.as_deref();
        if inner.current.run_id.is_some() && inner.current.run_id.as_deref() != run_id {
            return;
        }
        if !inner.begin(run_id, snap.timestamp_us, self.sample_interval_us) {
            return;
        }
        let Some(cells) = inner.sample(&snap.vars) else {
            return;
        };
        let frame = Frame::new(snap.timestamp_us, cells);
        if let Some(persist) = &self.persist {
            persist.offer(Row {
                run_id: inner.current.run_id.clone(),
                names: inner.current.names.clone(),
                frame: frame.clone(),
            });
        }
        inner.push(frame);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{VarSnapshot, VarValue};
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    fn snap(t_us: u64, v: f32) -> VarSnapshot {
        VarSnapshot {
            instances: None,
            run_id: None,
            sequence: None,
            changes: None,
            timestamp_us: t_us,
            scan_count: 0,
            device_health: None,
            vars: vec![std::sync::Arc::new(VarValue {
                name: "flow".into(),
                type_name: "REAL".into(),
                value: format!("{v}"),
                bits: v.to_bits() as u64,
                numeric: Some(v.into()),
                access: None,
                input: None,
            })],
        }
    }

    #[test]
    fn a_restarted_program_keeps_being_recorded() {
        // `snap.timestamp_us` is elapsed-since-this-run, so it restarts at 0
        // every time a program is started. The IDE server shares ONE historian
        // across runs (clear() only fires on project close), so a throttle
        // that only ever compares forward silently drops every sample of the
        // new run until its clock passes the old run's last one — a ten-minute
        // run costs ten minutes of the next run's history, with a flat trend
        // and no error anywhere.
        let h = Historian::new(1_000_000, 100, None);
        for t in [1_000_000u64, 2_000_000, 600_000_000] {
            h.note_snapshot(&snap(t, 1.0));
        }
        assert_eq!(
            h.query(&[], 0, u64::MAX, 1000).unwrap().series[0]
                .points
                .len(),
            3,
            "first run recorded"
        );

        // Restart: the clock rewinds.
        h.note_snapshot(&snap(1_000_000, 2.0));
        h.note_snapshot(&snap(2_000_000, 3.0));
        let points = h.query(&[], 0, u64::MAX, 1000).unwrap().series[0]
            .points
            .clone();

        // A fresh window, and one that actually records — the bug was that it
        // recorded NOTHING until the new run outlived the old one.
        assert_eq!(
            points.len(),
            2,
            "the new run's samples must be kept: {points:?}"
        );
        assert_eq!(points[0].v, 2.0, "and they must be the NEW run's values");
        assert_eq!(points[1].v, 3.0);
        // Per-run axis: keeping run 1's samples alongside would leave the ring
        // non-monotonic, which `query` cannot bucket.
        assert!(
            points.windows(2).all(|w| w[0].t_us < w[1].t_us),
            "points must stay ordered in time: {points:?}"
        );
    }

    #[test]
    fn samples_throttle_and_buckets_carry_min_max() {
        let h = Historian::new(1_000_000, 100, None);
        h.note_snapshot(&snap(1_000_000, 1.0));
        h.note_snapshot(&snap(1_200_000, 99.0)); // inside throttle window — dropped
        h.note_snapshot(&snap(2_000_000, 2.0));
        h.note_snapshot(&snap(3_000_000, 8.0));
        h.note_snapshot(&snap(4_000_000, 4.0));

        // One 10s bucket: min/max/last across the KEPT samples.
        let resp = h.query(&["flow".into()], 0, 0, 10_000).unwrap();
        assert_eq!(resp.series.len(), 1);
        let pts = &resp.series[0].points;
        assert_eq!(pts.len(), 1);
        assert_eq!(pts[0].min, 1.0);
        assert_eq!(pts[0].max, 8.0, "throttled 99.0 must NOT appear");
        assert_eq!(pts[0].v, 4.0);
        assert_eq!(resp.oldest_us, 1_000_000);

        // 1s buckets: one point per sample.
        let resp = h.query(&["flow".into()], 0, 0, 1_000).unwrap();
        assert_eq!(resp.series[0].points.len(), 4);
    }

    #[test]
    fn ring_capacity_bounds_memory() {
        let h = Historian::new(100_000, 10, None);
        for i in 0..50u64 {
            h.note_snapshot(&snap(i * 1_000_000, i as f32));
        }
        let resp = h.query(&[], 0, 0, 1_000).unwrap();
        assert_eq!(resp.series[0].points.len(), 10, "ring trimmed to capacity");
        assert_eq!(resp.oldest_us, 40 * 1_000_000);
    }

    /// A `Historian` holding four 1 s samples (1 s .. 4 s) of `flow`.
    fn four_samples() -> Historian {
        let h = Historian::new(1_000_000, 100, None);
        for (t, v) in [(1, 1.0), (2, 8.0), (3, 3.0), (4, 4.0)] {
            h.note_snapshot(&snap(t * 1_000_000, v));
        }
        h
    }

    #[test]
    fn query_when_step_is_too_large_for_microseconds_then_one_bucket_not_a_panic() {
        // `step_ms` is a request parameter. Past u64::MAX / 1000 the product
        // into microseconds overflows, and 2^61 ms wraps to EXACTLY zero —
        // the next thing the bucketing does is `% step_us`.
        for step_ms in [u64::MAX / 1000 + 1, 1 << 61, u64::MAX] {
            let h = four_samples();
            let resp = h.query(&["flow".into()], 0, 0, step_ms).unwrap();
            let pts = &resp.series[0].points;
            assert_eq!(pts.len(), 1, "step_ms={step_ms}: one bucket: {pts:?}");
            assert_eq!(pts[0].min, 1.0, "step_ms={step_ms}");
            assert_eq!(pts[0].max, 8.0, "step_ms={step_ms}");
            assert_eq!(
                pts[0].v, 4.0,
                "step_ms={step_ms}: last sample of the window"
            );
        }
    }

    #[test]
    fn query_when_step_is_the_largest_that_fits_then_unchanged() {
        // The boundary itself must not be caught by the guard above.
        let h = four_samples();
        let resp = h.query(&["flow".into()], 0, 0, u64::MAX / 1000).unwrap();
        assert_eq!(resp.series[0].points.len(), 1);
    }

    #[test]
    fn query_when_step_is_zero_then_it_means_one_millisecond() {
        let h = four_samples();
        let resp = h.query(&["flow".into()], 0, 0, 0).unwrap();
        assert_eq!(resp.series[0].points.len(), 4, "one point per 1 s sample");
    }

    #[test]
    fn query_when_window_is_inverted_or_empty_then_no_points() {
        let h = four_samples();
        // from after to: nothing can satisfy both bounds.
        let resp = h
            .query(&["flow".into()], 3_500_000, 1_500_000, 1_000)
            .unwrap();
        assert!(resp.series[0].points.is_empty(), "{:?}", resp.series);
        // from beyond the newest sample.
        let resp = h.query(&["flow".into()], u64::MAX, 0, 1_000).unwrap();
        assert!(resp.series[0].points.is_empty());
        // The window bounds are inclusive and to_us = 0 means open-ended.
        let resp = h
            .query(&["flow".into()], 2_000_000, 3_000_000, 1_000)
            .unwrap();
        assert_eq!(resp.series[0].points.len(), 2);
        let resp = h.query(&["flow".into()], 2_000_000, 0, 1_000).unwrap();
        assert_eq!(resp.series[0].points.len(), 3);
        // The extremes together.
        let resp = h.query(&["flow".into()], 0, u64::MAX, u64::MAX).unwrap();
        assert_eq!(resp.series[0].points.len(), 1);
    }

    #[test]
    fn query_names_the_requested_series_even_when_nothing_was_recorded() {
        let h = Historian::new(1_000_000, 100, None);
        let resp = h.query(&["never_seen".into()], 0, 0, 1_000).unwrap();
        assert_eq!(resp.series.len(), 1);
        assert!(resp.series[0].points.is_empty());
        assert_eq!(resp.oldest_us, 0, "0 = none");
    }

    #[test]
    fn a_panic_while_the_lock_is_held_does_not_take_later_calls_down() {
        // The historian is fed by a background task and read by request
        // handlers. With a poisoning lock one panic under it turns every
        // later call into another panic — the feeding task included, so
        // recording would stop for good. Hold the lock, panic, and check the
        // next caller still works and still sees what was recorded.
        let h = four_samples();
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = h.inner.write();
            panic!("a caller died holding the historian lock");
        }));
        assert!(caught.is_err());

        h.note_snapshot(&snap(5_000_000, 5.0));
        let pts = &h.query(&["flow".into()], 0, 0, 1_000).unwrap().series[0].points;
        assert_eq!(pts.len(), 5, "history survives and keeps recording");
        h.clear();
        assert!(h.query(&[], 0, 0, 1_000).unwrap().series.is_empty());
    }

    /// A disk that stalls must not stall the feeder or the readers. The write
    /// used to run inside `note_snapshot` under the lock `query` takes, so one
    /// stuck write froze the task feeding alarms and the live feed, with every
    /// history request queued behind it.
    #[test]
    fn a_stalled_disk_does_not_block_recording_or_queries() {
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let delivered = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let delivered_in = delivered.clone();
        let h = std::sync::Arc::new(Historian::with_sink(
            1_000_000,
            1000,
            4,
            Duration::from_secs(5),
            Box::new(move |_line| {
                // Stands in for a write that does not return.
                let _ = release_rx.recv();
                delivered_in.fetch_add(1, Ordering::Relaxed);
            }),
        ));

        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let feeder = {
            let h = h.clone();
            std::thread::spawn(move || {
                for i in 1..=50u64 {
                    h.note_snapshot(&snap(i * 1_000_000, i as f32));
                }
                let points = h.query(&["flow".into()], 0, 0, 1000).unwrap().series[0]
                    .points
                    .len();
                done_tx.send(points).unwrap();
            })
        };
        let points = done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("recording and querying finish while the disk is stuck");
        feeder.join().unwrap();

        assert_eq!(points, 50, "every sample is in memory and served");
        let dropped = h.persist_dropped();
        assert!(
            dropped >= 45,
            "all but the queue's worth miss the disk: {dropped}"
        );

        // The disk comes back: what was queued is written, in order.
        for _ in 0..8 {
            let _ = release_tx.send(());
        }
        drop(h);
        let written = delivered.load(Ordering::Relaxed) as u64;
        assert_eq!(written + dropped, 50, "nothing is lost silently");
    }

    /// Dropping a historian must not hang the process on a stuck disk.
    #[test]
    fn dropping_does_not_wait_for_a_stuck_disk() {
        let (_release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let h = Historian::with_sink(
            1_000_000,
            100,
            4,
            Duration::from_millis(100),
            Box::new(move |_line| {
                let _ = release_rx.recv();
            }),
        );
        h.note_snapshot(&snap(1_000_000, 1.0));
        let started = Instant::now();
        drop(h);
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "took {:?}: a stuck disk held up the drop",
            started.elapsed()
        );
    }

    #[test]
    fn persistence_survives_restart() {
        let dir = tempfile::tempdir().unwrap();
        {
            let h = Historian::new(1_000_000, 100, Some(dir.path().to_path_buf()));
            h.note_snapshot(&snap(1_000_000, 1.5));
            h.note_snapshot(&snap(2_000_000, 2.5));
        }
        // "Restart": a fresh historian preloads the segments.
        let h2 = Historian::new(1_000_000, 100, Some(dir.path().to_path_buf()));
        let resp = h2.query(&["flow".into()], 0, 0, 1_000).unwrap();
        let pts = &resp.series[0].points;
        assert_eq!(pts.len(), 2, "history survived the restart");
        assert_eq!(pts[1].v, 2.5);
    }

    #[test]
    fn stale_quality_survives_bucketing_and_persistence() {
        let dir = tempfile::tempdir().unwrap();
        let h = Historian::new(1_000_000, 100, Some(dir.path().to_path_buf()));
        h.note_snapshot(&snap(1_000_000, 1.5));
        let mut stale = snap(2_000_000, 1.5);
        std::sync::Arc::make_mut(&mut stale.vars[0]).input = Some(crate::InputQuality {
            device: "meter".into(),
            channel: "flow".into(),
            stale: true,
        });
        h.note_snapshot(&stale);
        h.note_snapshot(&snap(3_000_000, 2.5));
        let all = h.query(&[], 0, 0, 10_000).unwrap();
        assert_eq!(
            all.series[0].points[0].stale,
            Some(true),
            "mixed bucket is not fresh"
        );
        drop(h);
        let h = Historian::new(1_000_000, 100, Some(dir.path().to_path_buf()));
        let points = &h.query(&[], 0, 0, 1_000).unwrap().series[0].points;
        assert_eq!(points.len(), 3);
        assert_eq!(points[0].stale, None);
        assert_eq!(points[1].stale, Some(true));
        assert_eq!(points[2].stale, None, "recovery resumes fresh samples");
    }

    #[test]
    fn preloaded_rewind_does_not_underflow_query() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("history-00000000000000000001.jsonl"),
            "{\"t\":50000000,\"v\":{\"flow\":5.0},\"stale\":[]}\n\
             {\"t\":60000000,\"v\":{\"flow\":6.0},\"stale\":[]}\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("history-00000000000000000002.jsonl"),
            "{\"t\":1000000,\"v\":{\"flow\":1.0},\"stale\":[]}\n\
             {\"t\":2000000,\"v\":{\"flow\":2.0},\"stale\":[]}\n",
        )
        .unwrap();

        let h = Historian::new(1_000_000, 100, Some(dir.path().to_path_buf()));
        let resp = h.query(&["flow".into()], 1_500_000, 0, 1_000).unwrap();
        assert_eq!(resp.series[0].points.len(), 1);
        assert_eq!(resp.series[0].points[0].v, 2.0);
        let all = h.query(&["flow".into()], 0, 0, 1_000).unwrap();
        assert_eq!(all.series[0].points.len(), 2);
        assert_eq!(all.series[0].points[0].v, 1.0);
        assert_eq!(all.series[0].points[1].v, 2.0);
    }
}

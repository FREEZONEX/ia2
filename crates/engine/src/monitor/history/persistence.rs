//! Only the writer thread formats and appends JSONL. Backpressure drops
//! disk rows with a visible counter. It never blocks PLC supervision.
use super::{Cell, Frame, Windows};
use serde::{ser::SerializeMap, Serialize, Serializer};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicU64, AtomicUsize, Ordering},
    mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender},
    Arc,
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(super) const SEGMENT_BYTES: usize = 8 * 1024 * 1024;
pub(super) const MAX_ROW_BYTES: usize = 128 * 1024 * 1024;
const KEEP: usize = 3;
const QUEUE_BYTES: usize = 32 * 1024 * 1024;
const QUEUE_ROWS: usize = 512;
const FLUSH_WAIT: Duration = Duration::from_secs(2);

pub(super) struct Row {
    pub run_id: Option<Arc<str>>,
    pub names: Arc<indexmap::IndexSet<Arc<str>>>,
    pub frame: Frame,
}

impl Row {
    fn bytes(&self) -> usize {
        self.frame.cells.bytes()
            + self.names.capacity() * std::mem::size_of::<(Arc<str>, usize, usize)>()
    }

    fn samples(&self) -> impl Iterator<Item = (&str, Cell)> {
        self.names
            .iter()
            .enumerate()
            .filter_map(|(i, name)| Some((name.as_ref(), self.frame.get(i)?)))
    }

    fn json(&self, scope: Option<&str>) -> Result<String, serde_json::Error> {
        #[derive(Serialize)]
        struct Line<'a> {
            #[serde(skip_serializing_if = "Option::is_none")]
            scope: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            run_id: Option<&'a str>,
            t: u64,
            #[serde(serialize_with = "values")]
            v: &'a Row,
            stale: Vec<&'a str>,
        }
        fn values<S: Serializer>(row: &Row, serializer: S) -> Result<S::Ok, S::Error> {
            let mut map = serializer.serialize_map(None)?;
            for (name, cell) in row.samples() {
                map.serialize_entry(name, &cell.value)?;
            }
            map.end()
        }
        let stale = self
            .samples()
            .filter_map(|(name, c)| c.stale.then_some(name))
            .collect();
        let mut line = serde_json::to_string(&Line {
            scope,
            run_id: self.run_id.as_deref(),
            t: self.frame.timestamp,
            v: self,
            stale,
        })?;
        line.push('\n');
        Ok(line)
    }
}

#[derive(Default)]
struct Stats {
    buffered: AtomicUsize,
    dropped: AtomicU64,
}

impl Stats {
    fn drop_row(&self) {
        let dropped = self.dropped.fetch_add(1, Ordering::Relaxed) + 1;
        if dropped.is_power_of_two() {
            tracing::warn!(
                dropped,
                "history persistence lost rows; in-memory samples remain available"
            );
        }
    }
}

pub(super) struct PersistQueue {
    tx: Option<SyncSender<Row>>,
    // Only accessed with exclusive ownership in Drop. Keep the queue
    // shareable while producers are active.
    flushed: parking_lot::Mutex<Receiver<()>>,
    stats: Arc<Stats>,
    flush_wait: Duration,
}

impl PersistQueue {
    pub fn open(dir: PathBuf, memory: &mut Windows, scope: Option<String>) -> Self {
        if let Err(e) = std::fs::create_dir_all(&dir) {
            tracing::warn!(%e, dir = %dir.display(), "history directory unavailable");
        } else {
            preload(&dir, memory, scope.as_deref());
        }
        let mut store = Segments {
            dir,
            file: None,
            written: 0,
        };
        Self::spawn(QUEUE_ROWS, FLUSH_WAIT, scope, move |line| {
            store.append(line)
        })
    }

    pub fn spawn(
        queue_lines: usize,
        flush_wait: Duration,
        scope: Option<String>,
        mut sink: impl FnMut(&str) -> io::Result<()> + Send + 'static,
    ) -> Self {
        let (tx, rx) = sync_channel::<Row>(queue_lines);
        let stats = Arc::new(Stats::default());
        let worker = stats.clone();
        let (done, flushed) = sync_channel(1);
        let thread = std::thread::Builder::new()
            .name("history-writer".into())
            .spawn(move || {
                while let Ok(row) = rx.recv() {
                    let result = row
                        .json(scope.as_deref())
                        .map_err(io::Error::other)
                        .and_then(|s| sink(&s));
                    worker.buffered.fetch_sub(row.bytes(), Ordering::Relaxed);
                    if let Err(e) = result {
                        tracing::debug!(%e, "history append failed");
                        worker.drop_row();
                    }
                }
                // The receipt covers release of the open segment as well.
                drop(sink);
                let _ = done.send(());
            })
            .map_err(|e| tracing::warn!(%e, "history writer unavailable"))
            .ok();
        Self {
            tx: thread.is_some().then_some(tx),
            flushed: parking_lot::Mutex::new(flushed),
            stats,
            flush_wait,
        }
    }

    pub fn offer(&self, row: Row) {
        let Some(tx) = &self.tx else {
            self.stats.drop_row();
            return;
        };
        let bytes = row.bytes();
        if self
            .stats
            .buffered
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                n.checked_add(bytes).filter(|n| *n <= QUEUE_BYTES)
            })
            .is_err()
        {
            self.stats.drop_row();
            return;
        }
        if tx.try_send(row).is_err() {
            self.stats.buffered.fetch_sub(bytes, Ordering::Relaxed);
            self.stats.drop_row();
        }
    }

    pub fn dropped(&self) -> u64 {
        self.stats.dropped.load(Ordering::Relaxed)
    }
}

impl Drop for PersistQueue {
    fn drop(&mut self) {
        if self.tx.take().is_none() {
            return;
        }
        match self.flushed.get_mut().recv_timeout(self.flush_wait) {
            Ok(()) => {}
            Err(RecvTimeoutError::Timeout) => {
                tracing::warn!("history writer exceeded its flush deadline")
            }
            Err(RecvTimeoutError::Disconnected) => {
                tracing::error!("history writer exited before completing its queue")
            }
        }
    }
}

struct Segments {
    dir: PathBuf,
    file: Option<std::fs::File>,
    written: usize,
}

impl Segments {
    fn append(&mut self, line: &str) -> io::Result<()> {
        if line.len() > MAX_ROW_BYTES {
            return Err(io::Error::other("history row exceeds the replay limit"));
        }
        if self.file.is_none() || self.written >= SEGMENT_BYTES {
            let files = segment_paths(&self.dir)?;
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_micros();
            let id = files.last().map_or(now, |(last, _)| now.max(last + 1));
            if id >= 10u128.pow(20) {
                return Err(io::Error::other("history segment number exhausted"));
            }
            let path = self.dir.join(format!("history-{id:020}.jsonl"));
            let file = project::create_stream(&path, line.as_bytes())?;
            self.file = Some(file);
            self.written = 0;
            for (_, old) in files.iter().take(files.len().saturating_sub(KEEP - 1)) {
                if let Err(e) = std::fs::remove_file(old) {
                    tracing::warn!(%e, path = %old.display(), "history prune failed");
                }
            }
        } else if let Some(file) = &mut self.file {
            if let Err(e) = file.write_all(line.as_bytes()) {
                self.file = None;
                return Err(e);
            }
        }
        self.written += line.len();
        Ok(())
    }
}

fn segment_paths(dir: &Path) -> io::Result<Vec<(u128, PathBuf)>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name();
        let Some(digits) = name
            .to_str()
            .and_then(|s| s.strip_prefix("history-"))
            .and_then(|s| s.strip_suffix(".jsonl"))
            .filter(|s| s.len() == 20 && s.bytes().all(|c| c.is_ascii_digit()))
        else {
            continue;
        };
        if let Ok(id) = digits.parse() {
            files.push((id, entry.path()));
        }
    }
    files.sort_unstable_by_key(|(id, _)| *id);
    Ok(files)
}

fn preload(dir: &Path, memory: &mut Windows, scope: Option<&str>) {
    let Ok(files) = segment_paths(dir) else {
        return;
    };
    for (_, path) in files.iter().rev().take(KEEP) {
        match super::replay::load(path, memory, scope) {
            Ok(true) => break,
            Ok(false) => continue,
            Err(error) => tracing::warn!(%error,path=%path.display(), "history restore incomplete"),
        }
    }
}

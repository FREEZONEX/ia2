//! Console pipes can fill or go away. Neither the scanner nor HTTP workers
//! may wait for a reader. This sink is for diagnostics, never for receipts.
use std::{
    io::{self, Write},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc::{self, SyncSender},
    },
    time::Duration,
};

const CAPACITY: usize = 256;
pub const MAX_EVENT_BYTES: usize = 16 * 1024;
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// Number of formatted events lost to size, queue capacity or I/O errors.
pub fn dropped() -> u64 {
    DROPPED.load(Ordering::Relaxed)
}

enum Record {
    Event(Box<[u8]>),
    Finish(mpsc::Sender<()>),
}

#[derive(Clone)]
pub struct Console(SyncSender<Record>);

/// Keep the guard alive for the lifetime of the host. A final flush is
/// best effort. An unresponsive log collector cannot hold process exit.
#[must_use]
pub struct Drain(SyncSender<Record>);

pub fn start(mut output: impl Write + Send + 'static) -> io::Result<(Console, Drain)> {
    let (tx, rx) = mpsc::sync_channel(CAPACITY);
    std::thread::Builder::new()
        .name("ia2-console".into())
        .spawn(move || {
            while let Ok(record) = rx.recv() {
                match record {
                    Record::Event(bytes) => {
                        if output.write_all(&bytes).is_err() {
                            DROPPED.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    Record::Finish(done) => {
                        let _ = output.flush();
                        let _ = done.send(());
                        return;
                    }
                }
            }
        })?;
    Ok((Console(tx.clone()), Drain(tx)))
}

impl Write for Console {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // tracing-subscriber formats one event before calling write_all.
        // A write error here would make the formatter log directly to stderr.
        if buf.len() > MAX_EVENT_BYTES || self.0.try_send(Record::Event(buf.into())).is_err() {
            DROPPED.fetch_add(1, Ordering::Relaxed);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Drain {
    fn drop(&mut self) {
        let (tx, rx) = mpsc::channel();
        if self.0.try_send(Record::Finish(tx)).is_ok() {
            let _ = rx.recv_timeout(Duration::from_millis(200));
        }
    }
}

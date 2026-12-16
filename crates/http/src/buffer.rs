//! All views of an HTTP buffer, including unread chunks in transport,
//! keep its memory permit alive until the last reader drops it.
use std::io::{self, Write};
use tokio::sync::{Semaphore, SemaphorePermit};

pub(crate) struct Buffer {
    pub(crate) bytes: Vec<u8>,
    pool: &'static Semaphore,
    memory: SemaphorePermit<'static>,
}

impl AsRef<[u8]> for Buffer {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl Buffer {
    pub(crate) fn new(pool: &'static Semaphore) -> Self {
        Self {
            pool,
            bytes: Vec::new(),
            memory: pool
                .try_acquire_many(0)
                .expect("static pool is always open"),
        }
    }

    #[cold]
    fn grow(&mut self, need: usize) -> io::Result<()> {
        if need > 256 * 1024 * 1024 {
            return Err(io::Error::other("response exceeds 256 MiB"));
        }
        let size = need.max(1024).next_power_of_two();
        let extra = size - self.memory.num_permits();
        let permit = self.pool.try_acquire_many(extra as u32).map_err(|_| {
            io::Error::new(io::ErrorKind::WouldBlock, "transport memory limit reached")
        })?;
        self.memory.merge(permit);
        self.bytes
            .try_reserve_exact(size - self.bytes.len())
            .map_err(io::Error::other)?;
        Ok(())
    }
}

impl Write for Buffer {
    #[inline]
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.write_all(bytes)?;
        Ok(bytes.len())
    }

    #[inline]
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        let need = self.bytes.len().saturating_add(bytes.len());
        if need > self.bytes.capacity() {
            self.grow(need)?;
        }
        self.bytes.extend_from_slice(bytes);
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

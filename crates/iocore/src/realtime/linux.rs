//! One consumer, one coalesced permit, an absolute CLOCK_MONOTONIC
//! deadline. A signal between checking the permit and parking makes the
//! kernel compare fail with EAGAIN, so even a pre-wait wake is retained.
use rustix::io::Errno;
use rustix::thread::futex::{self, Flags};
use rustix::time::{clock_gettime, ClockId, Timespec};
use std::io;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Instant;

pub struct DeadlineTimer(Arc<AtomicU32>);
pub struct TimerWake(Arc<AtomicU32>);

impl DeadlineTimer {
    pub fn open() -> io::Result<(Self, TimerWake)> {
        let flag = Arc::new(AtomicU32::new(0));
        Ok((Self(flag.clone()), TimerWake(flag)))
    }

    pub fn wait(&mut self, deadline: Instant) -> io::Result<()> {
        loop {
            if self.0.swap(0, Ordering::Acquire) != 0 {
                return Ok(());
            }
            // Sample Instant second. An intervening preemption can only
            // shorten this wait. Recheck the original deadline on timeout.
            let now = clock_gettime(ClockId::Monotonic);
            let Some(delay) = deadline.checked_duration_since(Instant::now()) else {
                return Ok(());
            };
            let until = Timespec::try_from(delay)
                .ok()
                .and_then(|d| now.checked_add(d))
                .ok_or_else(|| io::Error::other("scan deadline overflow"))?;
            match futex::wait_bitset(&self.0, Flags::PRIVATE, 0, Some(&until), NonZeroU32::MAX) {
                Ok(()) | Err(Errno::INTR | Errno::AGAIN) => {}
                Err(Errno::TIMEDOUT) if Instant::now() >= deadline => return Ok(()),
                Err(Errno::TIMEDOUT) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
}

impl TimerWake {
    pub fn wake(&self) -> io::Result<()> {
        if self.0.swap(1, Ordering::Release) == 0 {
            futex::wake(&self.0, Flags::PRIVATE, 1)?;
        }
        Ok(())
    }
}

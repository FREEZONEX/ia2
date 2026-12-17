//! An interruptible, high-resolution Windows scan clock. A dedicated
//! one-shot timer avoids changing the system timer resolution. An auto-reset
//! event retains one wake even if a command arrives before the wait starts.
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null;
use std::sync::Arc;
use std::time::Instant;
use windows_sys::Win32::{
    Foundation::{WAIT_FAILED, WAIT_OBJECT_0},
    System::Threading::{
        CreateEventW, CreateWaitableTimerExW, SetEvent, SetWaitableTimer, WaitForMultipleObjects,
        CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, SYNCHRONIZATION_SYNCHRONIZE,
        TIMER_MODIFY_STATE,
    },
};

pub struct DeadlineTimer {
    timer: OwnedHandle,
    event: Arc<OwnedHandle>,
}

pub struct TimerWake(Arc<OwnedHandle>);

impl DeadlineTimer {
    pub fn open() -> io::Result<(Self, TimerWake)> {
        // SAFETY: no names or security attributes. Each non-null result
        // transfers one independent kernel handle to an OwnedHandle.
        let timer = unsafe {
            CreateWaitableTimerExW(
                null(),
                null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                SYNCHRONIZATION_SYNCHRONIZE | TIMER_MODIFY_STATE,
            )
        };
        if timer.is_null() {
            return Err(io::Error::last_os_error());
        }
        let timer = unsafe { OwnedHandle::from_raw_handle(timer) };
        // SAFETY: unnamed, initially clear, automatic reset after one wake.
        let event = unsafe { CreateEventW(null(), 0, 0, null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        let event = Arc::new(unsafe { OwnedHandle::from_raw_handle(event) });
        Ok((
            Self {
                timer,
                event: event.clone(),
            },
            TimerWake(event),
        ))
    }

    pub fn wait(&mut self, deadline: Instant) -> io::Result<()> {
        // A command wins a tie. Re-arming clears a previous expiration
        // without clearing a pending command.
        let handles = [self.event.as_raw_handle(), self.timer.as_raw_handle()];
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            // Negative FILETIME units (100 ns) are relative to now.
            // Never convert the monotonic deadline to a wall clock time.
            let due = -i64::try_from(left.as_nanos().div_ceil(100))
                .map_err(|_| io::Error::other("scan deadline overflow"))?;
            // SAFETY: the timer is owned by this worker. No callback or
            // context pointer is retained after the call.
            if unsafe { SetWaitableTimer(handles[1], &due, 0, None, null(), 0) } == 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: both handles remain live throughout the wait.
            match unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) } {
                WAIT_OBJECT_0 => return Ok(()),
                n if n == WAIT_OBJECT_0 + 1 => continue, // verify Instant, even after an early wake
                WAIT_FAILED => return Err(io::Error::last_os_error()),
                _ => return Err(io::Error::other("unexpected Windows scan wait result")),
            }
        }
    }
}

impl TimerWake {
    pub fn wake(&self) -> io::Result<()> {
        // SAFETY: Arc holds the event open even if the worker just exited.
        if unsafe { SetEvent(self.0.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

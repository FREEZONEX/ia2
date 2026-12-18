//! High-resolution Windows waits for scan and I/O deadlines. One-shot
//! timers leave the system timer resolution unchanged. The scan thread
//! uses an auto-reset event to retain a command wake between waits.
use std::ffi::{c_void, OsStr};
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use windows_sys::Win32::{
    Foundation::{WAIT_FAILED, WAIT_OBJECT_0},
    System::Threading::{
        CloseThreadpoolWait, CreateEventW, CreateThreadpoolWait, CreateWaitableTimerExW,
        DisassociateCurrentThreadFromCallback, GetCurrentProcess, GetCurrentThread,
        GetPriorityClass, GetThreadPriority, SetEvent, SetThreadPriority, SetThreadpoolWait,
        SetWaitableTimer, WaitForMultipleObjects, WaitForThreadpoolWaitCallbacks,
        CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, NORMAL_PRIORITY_CLASS,
        PTP_CALLBACK_INSTANCE, PTP_WAIT, SYNCHRONIZATION_SYNCHRONIZE, THREAD_PRIORITY_ABOVE_NORMAL,
        THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_NORMAL, TIMER_MODIFY_STATE,
    },
};

pub const WINDOWS_SCAN_PRIORITY: &str = "IA2_WINDOWS_SCAN_PRIORITY";

/// Configure only the dedicated scan worker. In a normal process +2 is
/// base priority 10. Never change process priority or CPU affinity.
pub fn configure_scan_priority(requested: Option<&OsStr>) -> io::Result<Option<u32>> {
    let priority = match requested {
        Some(v) if v == "0" => return Ok(None),
        Some(v) if v == "1" => THREAD_PRIORITY_ABOVE_NORMAL,
        Some(v) if v == "2" => THREAD_PRIORITY_HIGHEST,
        None => THREAD_PRIORITY_HIGHEST,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected 0, 1 or 2",
            ))
        }
    };
    set_relative_priority(priority, requested.is_some())
}

/// Device I/O stays below the normal +2 scan policy.
/// Honour lower scan settings and custom launcher priorities.
pub fn configure_modbus_priority() -> io::Result<Option<u32>> {
    if std::env::var_os(WINDOWS_SCAN_PRIORITY).is_some_and(|v| v != "2") {
        return Ok(None);
    }
    set_relative_priority(THREAD_PRIORITY_ABOVE_NORMAL, false)
}

fn set_relative_priority(priority: i32, required: bool) -> io::Result<Option<u32>> {
    // SAFETY: both pseudo-handles are valid on this thread throughout
    // these calls. They are never transferred and require no CloseHandle.
    unsafe {
        let thread = GetCurrentThread();
        let class = GetPriorityClass(GetCurrentProcess());
        if class == 0 {
            return Err(io::Error::last_os_error());
        }
        let current = GetThreadPriority(thread);
        if current == i32::MAX {
            // THREAD_PRIORITY_ERROR_RETURN
            return Err(io::Error::last_os_error());
        }
        if class != NORMAL_PRIORITY_CLASS || current != THREAD_PRIORITY_NORMAL {
            if !required {
                return Ok(None);
            }
            return Err(io::Error::other(
                "requires a normal process and thread priority",
            ));
        }
        if SetThreadPriority(thread, priority) == 0 {
            return Err(io::Error::last_os_error());
        }
        if GetThreadPriority(thread) != priority {
            return Err(io::Error::other("could not verify thread priority"));
        }
    }
    Ok(Some(priority as u32))
}

fn open_timer() -> io::Result<OwnedHandle> {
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
    Ok(unsafe { OwnedHandle::from_raw_handle(timer) })
}

fn arm_timer(timer: &OwnedHandle, left: Duration) -> io::Result<()> {
    // Negative FILETIME units (100 ns) are relative to now.
    // Never convert the monotonic deadline to a wall clock time.
    let due = -i64::try_from(left.as_nanos().div_ceil(100))
        .map_err(|_| io::Error::other("timer deadline overflow"))?;
    // SAFETY: the timer is owned by the caller. No callback or
    // context pointer is retained after the call.
    if unsafe { SetWaitableTimer(timer.as_raw_handle(), &due, 0, None, null(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub struct DeadlineTimer {
    timer: OwnedHandle,
    event: Arc<OwnedHandle>,
}

pub struct TimerWake(Arc<OwnedHandle>);

impl DeadlineTimer {
    pub fn open() -> io::Result<(Self, TimerWake)> {
        let timer = open_timer()?;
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
            arm_timer(&self.timer, left)?;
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

/// A one-shot deadline for an async I/O worker. A Windows thread-pool
/// wait wakes the task without blocking a Tokio thread or dedicating a
/// thread to each connection. Only the owning task rearms the timer.
pub struct AsyncDeadlineTimer {
    timer: OwnedHandle,
    wait: PTP_WAIT,
    _signal: Arc<mpsc::Sender<()>>,
    ready: mpsc::Receiver<()>,
    armed: Option<Instant>,
}

unsafe extern "system" fn elapsed(
    instance: PTP_CALLBACK_INSTANCE,
    context: *mut c_void,
    _: PTP_WAIT,
    _: u32,
) {
    // SAFETY: open passes a stable pointer to the sender. Drop stops
    // further callbacks and waits until this clone has finished.
    let sender = unsafe { &*context.cast::<mpsc::Sender<()>>() }.clone();
    // SAFETY: this is a live callback. We use no owner state from here
    // on, so waking or dropping the task cannot deadlock its destructor.
    unsafe { DisassociateCurrentThreadFromCallback(instance) };
    // A pending wake covers any further signals. The task checks the clock.
    let _ = sender.try_send(());
}

impl AsyncDeadlineTimer {
    pub fn open() -> io::Result<Self> {
        let timer = open_timer()?;
        let (tx, ready) = mpsc::channel(1);
        let signal = Arc::new(tx);
        let context = Arc::as_ptr(&signal).cast_mut().cast();
        // SAFETY: the Arc keeps the context alive through Drop. A null
        // environment selects the default thread pool.
        let wait = unsafe { CreateThreadpoolWait(Some(elapsed), context, null()) };
        if wait == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            timer,
            wait,
            _signal: signal,
            ready,
            armed: None,
        })
    }

    /// A competing write can cancel this future. Keep the same deadline
    /// armed across cancellations. A late notification never advances it.
    pub async fn wait(&mut self, deadline: Instant) -> io::Result<()> {
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            if self.armed != Some(deadline) {
                arm_timer(&self.timer, left)?;
                // SAFETY: both handles stay live until the wait is drained.
                unsafe { SetThreadpoolWait(self.wait, self.timer.as_raw_handle(), null()) };
                self.armed = Some(deadline);
            }
            // A signalled timer can still be waiting for a Windows pool
            // thread. Let Tokio wake us at the same deadline independently.
            // recv is cancel-safe. Recheck Instant before allowing a frame,
            // even on a late notification from an earlier wait.
            let _ = tokio::time::timeout_at(deadline.into(), self.ready.recv()).await;
            self.armed = None;
        }
    }
}

impl Drop for AsyncDeadlineTimer {
    fn drop(&mut self) {
        // SAFETY: unregister before draining outstanding callbacks. Neither
        // the timer handle nor the callback context is freed until then.
        unsafe {
            SetThreadpoolWait(self.wait, null_mut(), null());
            WaitForThreadpoolWaitCallbacks(self.wait, 1);
            CloseThreadpoolWait(self.wait);
        }
    }
}

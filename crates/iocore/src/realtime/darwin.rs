//! Rust Instant and Mach absolute time share the Darwin uptime clock.
//! Ordinary runs use a one-shot timer with minimal coalescing. Only an
//! explicit CPU budget opts the dedicated thread into a time constraint.

use mach2::kern_return::{KERN_ABORTED, KERN_SUCCESS};
use mach2::mach_time::{mach_absolute_time, mach_timebase_info, mach_wait_until};
use mach2::thread_policy::{
    thread_policy_get, thread_policy_set, thread_precedence_policy,
    thread_time_constraint_policy as Policy, THREAD_PRECEDENCE_POLICY,
    THREAD_PRECEDENCE_POLICY_COUNT, THREAD_STANDARD_POLICY, THREAD_STANDARD_POLICY_COUNT,
    THREAD_TIME_CONSTRAINT_POLICY as TIME, THREAD_TIME_CONSTRAINT_POLICY_COUNT as WORDS,
};
use std::marker::PhantomData;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::{
    mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    Arc, Weak,
};
use std::time::{Duration, Instant};
use std::{io, ptr, rc::Rc};

struct Timebase(mach_timebase_info);

impl Timebase {
    fn read() -> io::Result<Self> {
        let mut scale = mach_timebase_info::default();
        // SAFETY: writable result with the C layout from mach/mach_time.h.
        let result = unsafe { mach_timebase_info(&mut scale) };
        if result != KERN_SUCCESS || scale.numer == 0 || scale.denom == 0 {
            return Err(io::Error::other("invalid Mach clock scale"));
        }
        Ok(Self(scale))
    }

    fn ticks(&self, duration: Duration) -> u128 {
        (duration.as_nanos() * u128::from(self.0.denom)).div_ceil(u128::from(self.0.numer))
    }

    fn field(&self, duration: Duration) -> io::Result<u32> {
        u32::try_from(self.ticks(duration))
            .map_err(|_| io::Error::other("duration exceeds Mach policy range"))
    }
}

/// Adjust a dedicated, time-sharing thread within the task's priority
/// limits. Setting precedence opts the thread out of inherited QoS.
/// Its thread must exit after the run. Never apply this to a pool worker.
pub fn set_current_thread_precedence(importance: i32) -> io::Result<()> {
    // SAFETY: the live thread owns its borrowed Mach port.
    let port = unsafe { libc::pthread_mach_thread_np(libc::pthread_self()) };
    let mut policy = thread_precedence_policy { importance };
    let mut words = THREAD_PRECEDENCE_POLICY_COUNT;
    // SAFETY: policy has Mach's C layout. Its buffer stays live through
    // both synchronous calls. Both counts are in Mach integer words.
    let code = unsafe {
        thread_policy_set(
            port,
            THREAD_PRECEDENCE_POLICY,
            ptr::addr_of_mut!(policy).cast(),
            words,
        )
    };
    if code != KERN_SUCCESS {
        return Err(io::Error::other(format!(
            "setting Mach precedence returned {code}"
        )));
    }
    let mut default = 0;
    policy.importance = 0;
    // SAFETY: the policy buffer, word count and default flag are writable.
    let code = unsafe {
        thread_policy_get(
            port,
            THREAD_PRECEDENCE_POLICY,
            ptr::addr_of_mut!(policy).cast(),
            &mut words,
            &mut default,
        )
    };
    if code != KERN_SUCCESS
        || default != 0
        || words != THREAD_PRECEDENCE_POLICY_COUNT
        || policy.importance != importance
    {
        return Err(io::Error::other(format!(
            "cannot confirm Mach precedence ({code}), requested {importance}, read {}",
            policy.importance
        )));
    }
    Ok(())
}

/// Created only on the dedicated scan thread. Never let an async executor
/// migrate it or release the scheduling policy on a different thread.
struct Constraint {
    port: libc::mach_port_t,
    _local: PhantomData<Rc<()>>,
}

impl Constraint {
    fn install(mut request: Policy) -> io::Result<Self> {
        // SAFETY: the live thread owns its borrowed Mach port. The policy
        // has C layout. WORDS is its size in Mach integers, not bytes.
        let port = unsafe { libc::pthread_mach_thread_np(libc::pthread_self()) };
        let data = ptr::addr_of_mut!(request).cast();
        // SAFETY: all fields are initialized and the call retains no pointer.
        let code = unsafe { thread_policy_set(port, TIME, data, WORDS) };
        if code != KERN_SUCCESS {
            return Err(io::Error::other(format!(
                "thread_policy_set returned {code}"
            )));
        }
        let guard = Self {
            port,
            _local: PhantomData,
        };
        let mut count = WORDS;
        let mut default = 0;
        let mut actual = Policy {
            period: 0,
            computation: 0,
            constraint: 0,
            preemptible: 0,
        };
        // SAFETY: the writable policy and two in/out parameters live through
        // the synchronous call. A failed read leaves the guard in scope.
        let code = unsafe {
            thread_policy_get(
                port,
                TIME,
                ptr::addr_of_mut!(actual).cast(),
                &mut count,
                &mut default,
            )
        };
        if code != KERN_SUCCESS
            || count != WORDS
            || default != 0
            || actual.period != request.period
            || actual.computation != request.computation
            || actual.constraint != request.constraint
        {
            return Err(io::Error::other(format!(
                "cannot confirm Mach scan policy ({code}), requested {request:?}, read {actual:?}"
            )));
        }
        Ok(guard)
    }
}

impl Drop for Constraint {
    fn drop(&mut self) {
        // SAFETY: a standard policy takes zero elements, no buffer. The
        // borrowed thread port stays valid until after teardown. Even on
        // failure the dedicated thread exits instead of returning to a pool.
        let code = unsafe {
            thread_policy_set(
                self.port,
                THREAD_STANDARD_POLICY,
                ptr::null_mut(),
                THREAD_STANDARD_POLICY_COUNT,
            )
        };
        if code != KERN_SUCCESS {
            eprintln!("could not restore standard scan thread policy: Mach error {code}");
        }
    }
}

enum Wait {
    Timer(Arc<OwnedFd>),
    Absolute {
        _policy: Constraint,
        commands: Receiver<()>,
    },
}

pub struct DeadlineTimer {
    wait: Wait,
    scale: Timebase,
}

/// A stopped run can retain its status without retaining a file descriptor.
pub enum TimerWake {
    Event(Weak<OwnedFd>),
    Command(SyncSender<()>),
}

impl TimerWake {
    pub fn wake(&self) -> io::Result<()> {
        let queue = match self {
            Self::Command(tx) => {
                // One outstanding wake covers every queued command. A
                // disconnected timer belongs to a run that has stopped.
                let _ = tx.try_send(());
                return Ok(());
            }
            Self::Event(fd) => match fd.upgrade() {
                Some(queue) => queue,
                None => return Ok(()),
            },
        };
        // EV_CLEAR coalesces multiple commands into one wake. The producer
        // submits a change only and cannot steal a pending timer event.
        let event = libc::kevent {
            ident: 2,
            filter: libc::EVFILT_USER,
            flags: libc::EV_ADD | libc::EV_CLEAR,
            fflags: libc::NOTE_TRIGGER,
            data: 0,
            udata: ptr::null_mut(),
        };
        loop {
            // SAFETY: the strong reference keeps the descriptor live. One
            // initialized input and no output buffer, pointer or timeout.
            let n = unsafe {
                libc::kevent(
                    queue.as_raw_fd(),
                    &event,
                    1,
                    ptr::null_mut(),
                    0,
                    ptr::null(),
                )
            };
            if n >= 0 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
}

impl DeadlineTimer {
    pub fn open() -> io::Result<(Self, TimerWake)> {
        let scale = Timebase::read()?;
        // SAFETY: kqueue has no arguments. A nonnegative return is a new
        // descriptor owned by this thread. Transfer ownership exactly once.
        let fd = unsafe { libc::kqueue() };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fd was just checked and is not managed elsewhere.
        let queue = unsafe { OwnedFd::from_raw_fd(fd) };
        // SAFETY: F_SETFD takes an integer flag and fd remains owned above.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let queue = Arc::new(queue);
        let wake = TimerWake::Event(Arc::downgrade(&queue));
        Ok((
            Self {
                wait: Wait::Timer(queue),
                scale,
            },
            wake,
        ))
    }

    /// The kernel raises computation to at least half the constraint.
    /// Keep both explicit and verify the exact policy before running.
    pub fn with_budget(period: Duration, budget_us: u32) -> io::Result<(Self, TimerWake)> {
        let budget = Duration::from_micros(u64::from(budget_us));
        if budget.is_zero() || budget * 2 > period {
            return Err(io::Error::other(
                "scan budget must be positive and at most half the shortest task period",
            ));
        }
        let scale = Timebase::read()?;
        let policy = Constraint::install(Policy {
            period: scale.field(period)?,
            computation: scale.field(budget)?,
            constraint: scale.field(budget * 2)?,
            preemptible: 1,
        })?;
        let (tx, commands) = mpsc::sync_channel(1);
        Ok((
            Self {
                wait: Wait::Absolute {
                    _policy: policy,
                    commands,
                },
                scale,
            },
            TimerWake::Command(tx),
        ))
    }

    pub fn wait(&mut self, deadline: Instant) -> io::Result<()> {
        loop {
            // SAFETY: reading the Mach clock has no preconditions.
            let now = unsafe { mach_absolute_time() };
            let Some(delay) = deadline.checked_duration_since(Instant::now()) else {
                return Ok(());
            };
            let end = u128::from(now) + self.scale.ticks(delay);
            let overflow = |_| io::Error::other("Mach timer deadline overflow");
            match &self.wait {
                Wait::Timer(queue) => {
                    if arm(queue, isize::try_from(end).map_err(overflow)?)? {
                        return Ok(());
                    }
                }
                Wait::Absolute { commands, .. } => {
                    // Let commands interrupt the coarse part of the wait.
                    // Leave headroom for timer coalescing and finish on
                    // the absolute Mach clock. For long periods, repeat
                    // so the non-interruptible portion stays short.
                    if delay > Duration::from_micros(100) {
                        match commands.recv_timeout(delay - delay / 4) {
                            Ok(()) => return Ok(()),
                            Err(RecvTimeoutError::Disconnected) => {
                                return Err(io::Error::other("scan wake channel closed"))
                            }
                            Err(RecvTimeoutError::Timeout) if delay > Duration::from_millis(4) => {
                                continue
                            }
                            Err(RecvTimeoutError::Timeout) => {}
                        }
                    }
                    let end = u64::try_from(end).map_err(overflow)?;
                    // SAFETY: the deadline is an absolute uptime clock tick.
                    match unsafe { mach_wait_until(end) } {
                        KERN_SUCCESS | KERN_ABORTED => {}
                        code => {
                            return Err(io::Error::other(format!(
                                "mach_wait_until returned {code}"
                            )))
                        }
                    }
                }
            }
            // An interrupt, clock-read gap or early wake must never
            // dispatch before the deadline. Re-arm with the same identity.
            if Instant::now() >= deadline {
                return Ok(());
            }
        }
    }
}

/// True only for an explicit request to service the command queue.
fn arm(queue: &OwnedFd, end: isize) -> io::Result<bool> {
    let arm = libc::kevent {
        ident: 1,
        filter: libc::EVFILT_TIMER,
        flags: libc::EV_ADD | libc::EV_ONESHOT,
        fflags: libc::NOTE_MACHTIME | libc::NOTE_ABSOLUTE | libc::NOTE_CRITICAL,
        data: end,
        udata: ptr::null_mut(),
    };
    let mut event = arm;
    // SAFETY: input/output arrays each contain one distinct kevent.
    // The queue is private and the timer has no user data.
    let n = unsafe { libc::kevent(queue.as_raw_fd(), &arm, 1, &mut event, 1, ptr::null()) };
    if n < 0 {
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    } else if n == 1 && event.flags & libc::EV_ERROR != 0 {
        return Err(io::Error::from_raw_os_error(event.data as i32));
    }
    Ok(n == 1 && event.filter == libc::EVFILT_USER)
}

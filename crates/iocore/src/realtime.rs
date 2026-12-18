//! Monotonic deadline waits and explicit scheduling for dedicated cyclic threads.

use std::{env, io, time::Instant};

#[cfg(target_os = "macos")]
mod darwin;
#[cfg(target_os = "macos")]
pub use darwin::{set_current_thread_precedence, DeadlineTimer, TimerWake};
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::{DeadlineTimer, TimerWake};
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{
    configure_modbus_priority, configure_scan_priority, AsyncDeadlineTimer, DeadlineTimer,
    TimerWake, WINDOWS_SCAN_PRIORITY,
};

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
mod unsupported {
    use super::*;
    pub enum DeadlineTimer {}
    pub enum TimerWake {}

    impl DeadlineTimer {
        pub fn open() -> io::Result<(Self, TimerWake)> {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "no native scan timer",
            ))
        }

        pub fn wait(&mut self, _: Instant) -> io::Result<()> {
            match *self {}
        }
    }

    impl TimerWake {
        pub fn wake(&self) -> io::Result<()> {
            match *self {}
        }
    }
}
#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
pub use unsupported::{DeadlineTimer, TimerWake};

/// Set the calling thread's Linux timer slack to 1 ns (minimum coalescing).
/// Does not require elevated privileges and leaves scheduler policy, nice
/// value, and CPU affinity unchanged.
pub fn set_current_thread_min_timerslack() -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        // SAFETY: PR_SET_TIMERSLACK takes an unsigned long in nanoseconds
        // and changes only the calling thread's timer coalescing.
        if unsafe { libc::prctl(libc::PR_SET_TIMERSLACK, 1 as libc::c_ulong, 0, 0, 0) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "timer slack configuration requires Linux",
    ))
}

/// Sleep the calling thread until at least `deadline` using Linux
/// `clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME)`, avoiding userspace
/// millisecond timer-wheel quantization and `epoll_wait` timeout rounding.
/// Handles `EINTR` and rechecks `Instant::now()` before returning.
pub fn sleep_until(deadline: Instant) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        loop {
            let mut now = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            // SAFETY: now points to writable timespec storage. Linux Instant
            // uses the same monotonic clock without exposing its representation.
            if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) } != 0 {
                return Err(io::Error::last_os_error());
            }
            // Sample Instant second so a preemption between samples can only
            // move the kernel deadline earlier. Recheck before returning.
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Ok(());
            };
            let nanos = now.tv_nsec + remaining.subsec_nanos() as libc::c_long;
            let target = libc::timespec {
                tv_sec: now
                    .tv_sec
                    .saturating_add(remaining.as_secs() as _)
                    .saturating_add((nanos / 1_000_000_000) as _),
                tv_nsec: nanos % 1_000_000_000,
            };
            loop {
                // SAFETY: target is a normalized, initialized timespec, and
                // absolute waits do not use the remaining-time pointer.
                let result = unsafe {
                    libc::clock_nanosleep(
                        libc::CLOCK_MONOTONIC,
                        libc::TIMER_ABSTIME,
                        &target,
                        std::ptr::null_mut(),
                    )
                };
                match result {
                    0 => break,
                    libc::EINTR => continue,
                    code => return Err(io::Error::from_raw_os_error(code)),
                }
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = deadline;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "monotonic clock_nanosleep requires Linux",
        ))
    }
}

/// An opt-in Linux PM QoS request. The kernel releases this request when its
/// file is closed, including worker teardown, initialization failure and exit.
/// The aggregate constraint is system-wide while this handle is alive.
#[derive(Debug)]
pub struct CpuIdleLatency {
    #[cfg(target_os = "linux")]
    _request: std::fs::File,
    effective_us: i32,
}

impl CpuIdleLatency {
    pub fn from_environment(name: &str) -> io::Result<Option<Self>> {
        match env::var(name) {
            Ok(value) => Self::request(parse_idle_latency(name, &value)?).map(Some),
            Err(env::VarError::NotPresent) => Ok(None),
            Err(error) => Err(io::Error::new(io::ErrorKind::InvalidInput, error)),
        }
    }

    pub fn request(max_us: i32) -> io::Result<Self> {
        if !(0..=1_000_000).contains(&max_us) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "CPU idle latency must be 0..=1000000 microseconds",
            ));
        }
        #[cfg(target_os = "linux")]
        {
            let mut request = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open("/dev/cpu_dma_latency")?;
            let effective_us = install_idle_latency(&mut request, max_us)?;
            Ok(Self {
                _request: request,
                effective_us,
            })
        }
        #[cfg(not(target_os = "linux"))]
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "CPU idle latency requests require Linux",
        ))
    }

    pub fn effective_us(&self) -> i32 {
        self.effective_us
    }
}

pub fn parse_idle_latency(name: &str, value: &str) -> io::Result<i32> {
    value
        .parse::<i32>()
        .ok()
        .filter(|n| (0..=1_000_000).contains(n))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{name} must be 0..=1000000 microseconds"),
            )
        })
}

#[cfg(any(target_os = "linux", test))]
fn install_idle_latency(device: &mut (impl io::Read + io::Write), max_us: i32) -> io::Result<i32> {
    // This ABI takes a native-endian signed 32-bit integer. The write does
    // not advance the device offset; read returns the aggregate system limit.
    device.write_all(&max_us.to_ne_bytes())?;
    let mut bytes = [0; 4];
    device.read_exact(&mut bytes)?;
    let actual = i32::from_ne_bytes(bytes);
    if actual < 0 || actual > max_us {
        return Err(io::Error::other(format!(
            "CPU idle latency readback {actual} us exceeds requested {max_us} us"
        )));
    }
    Ok(actual)
}

pub fn configured_priority(name: &str) -> io::Result<Option<i32>> {
    match env::var(name) {
        Ok(value) => parse_priority(name, &value).map(Some),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(env::VarError::NotUnicode(_)) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{name} must be 1..=20"),
        )),
    }
}

pub fn parse_priority(name: &str, value: &str) -> io::Result<i32> {
    if !cfg!(target_os = "linux") {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("{name} requires Linux"),
        ));
    }
    value
        .parse::<i32>()
        .ok()
        .filter(|p| (1..=20).contains(p))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{name} must be 1..=20"),
            )
        })
}

// Linux UAPI <linux/sched.h>. Some libc targets omit SCHED_RESET_ON_FORK.
// Do not promote any thread or process that a driver later starts.
#[cfg(target_os = "linux")]
const ROUND_ROBIN: libc::c_int = libc::SCHED_RR | 0x4000_0000;

/// Apply and read back SCHED_RR plus reset-on-fork on the calling thread.
/// An explicit request must fail closed if permissions or readback fail.
pub fn set_current_thread_round_robin(priority: i32) -> io::Result<()> {
    if !(1..=20).contains(&priority) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "real-time priority must be 1..=20",
        ));
    }
    #[cfg(target_os = "linux")]
    {
        let params = KernelSchedParam {
            sched_priority: priority,
        };
        // SAFETY: pid 0 selects the calling thread. The kernel ABI takes
        // this single integer, and the call only reads it.
        if unsafe { libc::syscall(libc::SYS_sched_setscheduler, 0, ROUND_ROBIN, &params) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if linux_thread_policy()? != (ROUND_ROBIN, priority) {
            return Err(io::Error::other("round-robin scheduling readback mismatch"));
        }
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "round-robin scheduling requires Linux",
    ))
}

// Use the Linux ABI directly. Some musl builds stub the libc sched_* calls,
// and their POSIX sched_param layout includes extra sporadic-server fields.
#[cfg(target_os = "linux")]
#[repr(C)]
struct KernelSchedParam {
    sched_priority: libc::c_int,
}

#[cfg(target_os = "linux")]
fn linux_thread_policy() -> io::Result<(i32, i32)> {
    let mut params = KernelSchedParam { sched_priority: 0 };
    // SAFETY: pid 0 queries the calling thread. getscheduler has no pointer
    // and getparam writes one C integer into the kernel layout above.
    let policy = unsafe { libc::syscall(libc::SYS_sched_getscheduler, 0) };
    if policy < 0 || unsafe { libc::syscall(libc::SYS_sched_getparam, 0, &mut params) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((policy as i32, params.sched_priority))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_latency_request_validates_units_and_kernel_readback() {
        struct Device {
            request: Vec<u8>,
            reply: io::Cursor<Vec<u8>>,
        }
        impl io::Write for Device {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.request.extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        impl io::Read for Device {
            fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
                self.reply.read(bytes)
            }
        }
        for actual in [-1i32, 0, 20, 50, 51] {
            let mut device = Device {
                request: Vec::new(),
                reply: io::Cursor::new(actual.to_ne_bytes().to_vec()),
            };
            assert_eq!(
                install_idle_latency(&mut device, 50).is_ok(),
                (0..=50).contains(&actual)
            );
            assert_eq!(device.request, 50i32.to_ne_bytes());
        }
        let mut short = Device {
            request: Vec::new(),
            reply: io::Cursor::new(vec![0, 0]),
        };
        assert_eq!(
            install_idle_latency(&mut short, 50).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        for value in ["0", "50", "1000000"] {
            assert!(parse_idle_latency("LATENCY", value).is_ok());
        }
        for value in ["", "-1", "1000001", "50us", "1.5", "bogus"] {
            assert!(parse_idle_latency("LATENCY", value).is_err());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "explicit host qualification only: changes CPU idle QoS for this test's lifetime"]
    fn cpu_idle_latency_kernel_request_is_released_on_drop() {
        use io::Read;
        fn current() -> i32 {
            let mut file = std::fs::File::open("/dev/cpu_dma_latency").unwrap();
            let mut bytes = [0; 4];
            file.read_exact(&mut bytes).unwrap();
            i32::from_ne_bytes(bytes)
        }
        let before = current();
        let request = CpuIdleLatency::request(50).unwrap();
        assert_eq!(request.effective_us(), before.min(50));
        assert_eq!(current(), before.min(50));
        drop(request);
        assert_eq!(current(), before, "request leaked after its owner dropped");
    }

    #[test]
    fn priority_is_explicit_bounded_and_linux_only() {
        assert_eq!(
            parse_priority("TEST_RT", "9").ok(),
            cfg!(target_os = "linux").then_some(9)
        );
        for value in ["", "0", "-1", "21", "99", "9.0", "bogus"] {
            assert!(parse_priority("TEST_RT", value).is_err());
        }
        for value in [0, -1, 21, 99] {
            assert_eq!(
                set_current_thread_round_robin(value).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn policy_is_thread_local_and_permission_failure_is_explicit() {
        fn policy() -> (i32, i32) {
            linux_thread_policy().unwrap()
        }
        let parent = policy();
        std::thread::spawn(move || {
            let before = policy();
            match set_current_thread_round_robin(9) {
                Ok(()) => {
                    assert_eq!(policy(), (ROUND_ROBIN, 9));
                    eprintln!("child SCHED_RR 9 readback verified");
                }
                Err(error) => {
                    assert!(
                        matches!(error.raw_os_error(), Some(libc::EPERM | libc::EACCES)),
                        "{error}"
                    );
                    assert_eq!(policy(), before);
                    assert!(
                        env::var_os("IA2_REQUIRE_RT_TEST").is_none(),
                        "real-time permission required by test: {error}"
                    );
                    eprintln!("permission denial reported; no fallback reported as success");
                }
            }
        })
        .join()
        .unwrap();
        assert_eq!(policy(), parent, "parent thread policy changed");
    }

    #[test]
    fn native_timerslack_and_sleep_until_match_platform_contract() {
        #[cfg(target_os = "linux")]
        {
            use std::time::Duration;
            std::thread::spawn(|| {
                let before = linux_thread_policy().unwrap();
                set_current_thread_min_timerslack().unwrap();
                let after = linux_thread_policy().unwrap();
                assert_eq!(before, after, "timerslack must not alter scheduler policy");
                // SAFETY: PR_GET_TIMERSLACK takes no pointers and returns the thread's slack in ns.
                let slack = unsafe { libc::prctl(libc::PR_GET_TIMERSLACK, 0, 0, 0, 0) };
                assert_eq!(slack, 1, "expected 1 ns minimum timer slack");
                let past = Instant::now();
                sleep_until(past).unwrap();
                let start = Instant::now();
                for tick in 1..=10 {
                    let deadline = start + Duration::from_millis(2) * tick;
                    sleep_until(deadline).unwrap();
                    assert!(Instant::now() >= deadline);
                }
            })
            .join()
            .unwrap();
        }
        #[cfg(not(target_os = "linux"))]
        {
            assert_eq!(
                set_current_thread_min_timerslack().unwrap_err().kind(),
                io::ErrorKind::Unsupported
            );
            assert_eq!(
                sleep_until(Instant::now()).unwrap_err().kind(),
                io::ErrorKind::Unsupported
            );
        }
    }
}

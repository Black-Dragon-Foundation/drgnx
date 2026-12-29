//! The judge's evidence on macOS (`saman::stall::evidence::Source`): the process's CPU time (`getrusage`) over the
//! lateness, and the host's busy share (`host_statistics`, `HOST_CPU_LOAD_INFO`), both through the pure functions of
//! `saman::stall::judge`, which have their tests by value on every OS. macOS gives no thread's wait to run, no throttle
//! and no disk pressure, so the judge reads the process as one worker and the host's CPU as the pressure; the rest is
//! `Evidence`'s `None`s. This file compiles on a Mac only; the CI Mac builds it.

use saman::stall::evidence::Source;
use saman::stall::judge::{Evidence, busy_percent, process_evidence};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// How far back the looks reach.
const KEEP: Duration = Duration::from_secs(60);

/// The time since the first look: the looks' own clock, so a look holds a plain offset.
fn since_first() -> Duration {
    static FIRST: OnceLock<stund::real::Instant> = OnceLock::new();
    FIRST.get_or_init(stund::real::instant).elapsed()
}

/// One look: when (since the first), the process's CPU time so far and the host's CPU ticks [user, system, idle, nice].
struct Seen {
    at: Duration,
    cpu: Duration,
    ticks: Option<[u64; 4]>,
}

pub(super) struct Mac {
    looks: Mutex<std::collections::VecDeque<Seen>>,
}

impl Mac {
    pub(super) fn new() -> Mac {
        Mac {
            looks: Mutex::default(),
        }
    }
}

/// The process's user and system CPU time so far.
fn process_cpu() -> Duration {
    // SAFETY: `getrusage` fills the struct it is given and reads nothing else; a zeroed `rusage` is a valid value.
    let usage = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        if libc::getrusage(libc::RUSAGE_SELF, &mut usage) != 0 {
            return Duration::ZERO;
        }
        usage
    };
    let of = |t: libc::timeval| {
        Duration::new(
            u64::try_from(t.tv_sec).unwrap_or(0),
            u32::try_from(t.tv_usec).unwrap_or(0) * 1000,
        )
    };
    of(usage.ru_utime) + of(usage.ru_stime)
}

// declared here: `libc` marks its own declaration deprecated in favour of a crate we do not depend on
unsafe extern "C" {
    safe fn mach_host_self() -> libc::mach_port_t;
}

/// The host's CPU ticks: [user, system, idle, nice].
fn host_ticks() -> Option<[u64; 4]> {
    // SAFETY: `host_statistics` writes at most COUNT integers into the struct, which has room for them; the host port is
    // the process's own.
    unsafe {
        let mut info: libc::host_cpu_load_info = std::mem::zeroed();
        let mut count = (std::mem::size_of::<libc::host_cpu_load_info>()
            / std::mem::size_of::<libc::integer_t>())
            as libc::mach_msg_type_number_t;
        let r = libc::host_statistics(
            mach_host_self(),
            libc::HOST_CPU_LOAD_INFO,
            std::ptr::addr_of_mut!(info).cast::<libc::integer_t>(),
            &mut count,
        );
        (r == libc::KERN_SUCCESS).then(|| info.cpu_ticks.map(u64::from))
    }
}

impl Source for Mac {
    fn note(&self) {
        let now = since_first();
        let mut looks = saman::lock(&self.looks);
        looks.push_back(Seen {
            at: now,
            cpu: process_cpu(),
            ticks: host_ticks(),
        });
        while looks
            .front()
            .is_some_and(|l| now.saturating_sub(l.at) > KEEP)
        {
            looks.pop_front();
        }
    }

    fn read(&self, late: Duration) -> Evidence {
        let now = since_first();
        let looks = saman::lock(&self.looks);
        let Some(base) = looks
            .iter()
            .rev()
            .find(|l| now.saturating_sub(l.at) >= late)
            .or_else(|| looks.front())
        else {
            return Evidence::Unavailable;
        };
        let busy = match (base.ticks, host_ticks()) {
            (Some(a), Some(b)) => busy_percent(a, b),
            _ => None,
        };
        process_evidence(process_cpu().saturating_sub(base.cpu), busy)
    }
}

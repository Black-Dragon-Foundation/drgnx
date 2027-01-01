//! The readers of the judge's evidence ([`crate::stall::judge::Evidence`]): the kernel's files, read at each look of the stall
//! check and at the verdict.
//!
//! Linux reads `schedstat` of each worker, the hub's cgroup (`cpu.stat`, `cpu.pressure`, `io.pressure`) with
//! `/proc/pressure` as the fallback. Another OS installs its own [`Source`] ([`install`]; macOS: `eykt`, which has the
//! system calls); with none, the evidence is [`Evidence::Unavailable`], and the judge reads that as not proven: a warning,
//! never a fail.

use crate::stall::judge::{self, Evidence, Worker};
use crate::stall::{ThreadNow, pc_of, pc_present, syscall_of, threads_now};
use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use stund::real::Instant;

/// Where the evidence comes from on this OS.
pub trait Source: Send + Sync {
    /// The check's look (its one writer, at each tick): kept for [`Source::read`].
    fn note(&self);
    /// The evidence for a lateness LATE ending now.
    fn read(&self, late: Duration) -> Evidence;
}

static SOURCE: OnceLock<Box<dyn Source>> = OnceLock::new();

/// This OS's source, once, before the first look; a second call is ignored.
pub fn install(source: Box<dyn Source>) {
    // a second install is the same OS's: nothing to say
    SOURCE.get_or_init(|| source);
}

/// The check's look: see [`Source::note`].
pub fn note() {
    match SOURCE.get() {
        Some(s) => s.note(),
        None => Linux.note(),
    }
}

/// The evidence for a lateness LATE ending now: see [`Source::read`].
pub fn read(late: Duration) -> Evidence {
    match SOURCE.get() {
        Some(s) => s.read(late),
        None => Linux.read(late),
    }
}

/// How far back the looks reach: a lateness is measured from the look at its start.
const KEEP: Duration = Duration::from_secs(60);

/// One look: each worker's (tid, time on the CPU, wait on a run queue) and the container's throttled time so far.
struct Seen {
    at: Instant,
    workers: Vec<(i64, Duration, Duration)>,
    throttled: Option<Duration>,
    /// The hub's cgroup's `io.pressure` `some total=` so far: the counter's last value, kept here with the look that read
    /// it (this reader is its one owner), so the growth over a lateness is the difference of two looks.
    io_total: Option<Duration>,
}

fn looks() -> &'static Mutex<VecDeque<Seen>> {
    static LOOKS: OnceLock<Mutex<VecDeque<Seen>>> = OnceLock::new();
    LOOKS.get_or_init(Mutex::default)
}

/// A kernel file as text; none when it is not there (procfs and cgroupfs, not a disk: saman is below eitri).
fn text(path: &str) -> Option<String> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    use std::io::Read;
    let mut s = String::new();
    std::fs::File::open(path)
        .ok()?
        .read_to_string(&mut s)
        .ok()?;
    Some(s)
}

fn own_cgroup() -> Option<String> {
    judge::cgroup_dir(&text("/proc/self/cgroup")?)
}

fn throttled_now() -> Option<Duration> {
    judge::parse_throttled(&text(&format!("{}/cpu.stat", own_cgroup()?))?)
}

fn io_total_now() -> Option<Duration> {
    judge::parse_pressure_total(&text(&format!("{}/io.pressure", own_cgroup()?))?)
}

fn pressure_now() -> Option<judge::Pressure> {
    let dir = own_cgroup();
    let own = |f: &str| dir.as_ref().and_then(|d| text(&format!("{d}/{f}")));
    judge::pressure_from(
        own("cpu.pressure").as_deref(),
        own("io.pressure").as_deref(),
        text("/proc/pressure/cpu").as_deref(),
        text("/proc/pressure/io").as_deref(),
    )
}

fn workers_now() -> Vec<(i64, Duration, Duration)> {
    threads_now()
        .iter()
        .filter_map(|t| {
            let (cpu, wait) = judge::parse_schedstat(&super::proc_read(t.tid, "schedstat")?)?;
            Some((t.tid, cpu, wait))
        })
        .collect()
}

/// The Linux source.
struct Linux;

impl Source for Linux {
    fn note(&self) {
        if !cfg!(target_os = "linux") {
            return;
        }
        let now = stund::real::instant();
        let seen = Seen {
            at: now,
            workers: workers_now(),
            throttled: throttled_now(),
            io_total: io_total_now(),
        };
        let mut looks = crate::lock(looks());
        looks.push_back(seen);
        while looks
            .front()
            .is_some_and(|l| now.saturating_duration_since(l.at) > KEEP)
        {
            looks.pop_front();
        }
    }

    /// Each worker's time on the CPU and wait to run, and the throttle, since the look at or before the lateness began
    /// (the oldest look when none is that old), and the pressure now.
    fn read(&self, late: Duration) -> Evidence {
        if !cfg!(target_os = "linux") {
            return Evidence::Unavailable;
        }
        let now = stund::real::instant();
        let threads: Vec<ThreadNow> = threads_now();
        let (base_workers, base_throttle, base_io) = {
            let looks = crate::lock(looks());
            let Some(base) = looks
                .iter()
                .rev()
                .find(|l| now.saturating_duration_since(l.at) >= late)
                .or_else(|| looks.front())
            else {
                return Evidence::Unavailable;
            };
            (base.workers.clone(), base.throttled, base.io_total)
        };
        let current = workers_now();
        if current.is_empty() {
            return Evidence::Unavailable;
        }
        let workers = threads
            .iter()
            .filter_map(|t| {
                let (_, cpu, wait) = *current.iter().find(|(tid, _, _)| *tid == t.tid)?;
                let pc = pc_of(t.tid);
                let (bcpu, bwait) = base_workers
                    .iter()
                    .find(|(tid, _, _)| *tid == t.tid)
                    .map_or((Duration::ZERO, Duration::ZERO), |(_, c, w)| (*c, *w));
                Some(Worker {
                    thread: t.thread.clone(),
                    tid: t.tid,
                    state: t.state.clone(),
                    wchan: t.wchan.clone(),
                    on_cpu: cpu.saturating_sub(bcpu),
                    run_wait: wait.saturating_sub(bwait),
                    // where the worker is now: the readers of a held poll, for a worker that no poll names
                    call: syscall_of(t.tid),
                    pc,
                    pc_present: pc.and_then(pc_present),
                })
            })
            .collect();
        let throttled = match (throttled_now(), base_throttle) {
            (Some(n), Some(b)) => Some(n.saturating_sub(b)),
            _ => None,
        };
        // the cgroup's counter grew by the time some task of it waited for the disk over the lateness
        let io_stalled = match (io_total_now(), base_io) {
            (Some(n), Some(b)) => n.saturating_sub(b),
            _ => Duration::ZERO,
        };
        Evidence::Read {
            workers,
            throttled,
            pressure: pressure_now().map(|p| judge::Pressure { io_stalled, ..p }),
        }
    }
}

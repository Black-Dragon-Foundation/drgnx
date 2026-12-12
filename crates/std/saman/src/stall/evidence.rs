//! The readers of the judge's evidence ([`super::judge::Evidence`]): the kernel's files, read at each look of the stall
//! check and at the verdict. Linux reads `schedstat` of each worker, the hub's cgroup (`cpu.stat`, `cpu.pressure`,
//! `io.pressure`) with `/proc/pressure` as the fallback; any other OS gives [`Evidence::Unavailable`] (macOS has the same
//! facts in `thread_info`, `proc_pid_rusage` and `host_statistics64`, with no throttle; its reader is not written yet, and
//! the judge reads `Unavailable` as not proven: a warning, never a fail).

use super::judge::{self, Evidence, Worker};
use super::{Duration, Instant, Mutex, OnceLock, ThreadNow};
use std::collections::VecDeque;

/// How far back the looks reach: a lateness is measured from the look at its start.
const KEEP: Duration = Duration::from_secs(60);

/// One look: each worker's (tid, time on the CPU, wait on a run queue) and the container's throttled time so far.
struct Seen {
    at: Instant,
    workers: Vec<(i64, Duration, Duration)>,
    throttled: Option<Duration>,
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
    super::threads_now()
        .iter()
        .filter_map(|t| {
            let (cpu, wait) = judge::parse_schedstat(&super::proc_read(t.tid, "schedstat")?)?;
            Some((t.tid, cpu, wait))
        })
        .collect()
}

/// The stall check's look (its one writer, at each tick): kept for [`read`].
pub fn note() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let now = stund::real::instant();
    let seen = Seen {
        at: now,
        workers: workers_now(),
        throttled: throttled_now(),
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

/// The evidence for a lateness LATE ending now: each worker's time on the CPU and wait to run, and the throttle, since the
/// look at or before the lateness began (the oldest look when none is that old), and the pressure now.
pub fn read(late: Duration) -> Evidence {
    if !cfg!(target_os = "linux") {
        return Evidence::Unavailable;
    }
    let now = stund::real::instant();
    let threads: Vec<ThreadNow> = super::threads_now();
    let (base_workers, base_throttle) = {
        let looks = crate::lock(looks());
        let Some(base) = looks
            .iter()
            .rev()
            .find(|l| now.saturating_duration_since(l.at) >= late)
            .or_else(|| looks.front())
        else {
            return Evidence::Unavailable;
        };
        (base.workers.clone(), base.throttled)
    };
    let current = workers_now();
    if current.is_empty() {
        return Evidence::Unavailable;
    }
    let workers = threads
        .iter()
        .filter_map(|t| {
            let (_, cpu, wait) = *current.iter().find(|(tid, _, _)| *tid == t.tid)?;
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
            })
        })
        .collect();
    let throttled = match (throttled_now(), base_throttle) {
        (Some(n), Some(b)) => Some(n.saturating_sub(b)),
        _ => None,
    };
    Evidence::Read {
        workers,
        throttled,
        pressure: pressure_now(),
    }
}

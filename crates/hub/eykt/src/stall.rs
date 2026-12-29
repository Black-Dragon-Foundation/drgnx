//! The stall watchdog: names what holds one of the runtime's workers in sync work.
//!
//! The hub runs on async workers.  A task that does sync work on one (a blocking syscall, a contended std lock, a
//! long computation) stalls everything that worker would run; tasks on every worker stall the hub.  The watchdog runs a
//! canary task for each worker: it ticks a critical [`saman::beat::Beat`] every [`CANARY`] on a real interval.  The
//! hub's control thread reads those beats (it dumps, tells the user and stops the systemd ping when one stands still
//! past its budget).  A plain thread here checks them too: when a canary is more than the threshold late at two looks in
//! a row, it logs a warning naming each worker's task ([`crate::clock::spawn`]'s origin, held through [`Named`]), how
//! long that task has been in its poll, and the thread's kernel state (`/proc/self/task/TID`: state, wait channel,
//! syscall), so a stall is named by the code that held the worker.
//!
//! What a late runtime is, is the judge's word (`saman::stall::judge`): from the polls held past the threshold and the
//! evidence of the late time (each worker's time on the CPU and wait to run, the container's throttle, the CPU and disk
//! pressure of the hub's own cgroup, else the host's) it says one of `Quiet`, `Held` (the hub's code held a worker: a
//! named poll, a blocking job holding the pool, or a worker that ran on the CPU with no load on the machine), `Late` (the
//! machine did not run the hub's threads, or the disk is loaded and every held worker sleeps in the kernel) and
//! `Unexplained` (nothing shows a cause). [`saman::stall::judge::Episode`] counts the looks: a stall is two failing looks
//! in a row, and each machine cause is told once. A test fails on `Held` and on `Unexplained`; the hub warns, and the
//! beats read `Slow` for what is not `Held` until the lateness has lasted the unit's `WatchdogSec`
//! (`saman::stall::judge::reads_slow`), so no ping is held for a load of the machine. The sync call that waits is still
//! the owner's to fix (the line names its task). A canary that has not ticked since the hub's own work ended is still
//! late from that work until its next tick.
//!
//! On by default at [`DEFAULT_MS`]; `DRGNX_RATATOSKR_STALL_MS` sets the threshold in ms (at least two canary periods),
//! which is each canary's budget too.  Off on the virtual clock, whose advances judge waits themselves (tests of it use
//! `saman::stall::holders`, which does not read a clock).

use saman::owner::ThreadEnd;
use std::borrow::Cow;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

mod frames;
#[cfg(target_os = "macos")]
mod macos;

// The task names live with the concurrency standard (`saman::stall`); the watchdog and the hub's spawn read them here.
use saman::stall::judge::{Episode, Event};
use saman::stall::{Evidence, HeldPoll, Look, Verdict, holders, judge};
pub use saman::stall::{Named, enable, on, polling};

/// How often the checking thread looks.
pub const TICK: Duration = Duration::from_millis(50);

/// The canary tasks' period.
pub const CANARY: Duration = Duration::from_millis(100);

/// The threshold used when the variable is not set (and each canary's budget).
pub const DEFAULT_MS: u64 = 250;

/// The most canaries (one for each worker, up to this many): their beats need `'static` names.
const CANARY_NAMES: [&str; 8] = [
    "canary-0", "canary-1", "canary-2", "canary-3", "canary-4", "canary-5", "canary-6", "canary-7",
];

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    saman::lock(m)
}

/// The threshold from the environment: `DRGNX_RATATOSKR_STALL_MS`, else [`DEFAULT_MS`]; none (off) for a value that is
/// not a number.  VIRTUAL: the virtual clock runs (its advances judge waits themselves; off).
pub fn threshold(var: Option<&str>, virtual_clock: bool) -> Option<Duration> {
    if virtual_clock {
        return None;
    }
    let ms = match var.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) => v.parse::<u64>().ok()?,
        None => DEFAULT_MS,
    };
    let min = 2 * CANARY.as_millis() as u64;
    Some(Duration::from_millis(ms.max(min)))
}

/// `tokio::spawn` of F, named NAME for the watchdog when it runs: for the tasks that stay off the virtual clock's
/// tracking ([`crate::clock::spawn`] names the others).
pub fn spawn<F>(name: &'static str, f: F) -> crate::clock::Spawned<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    if on() {
        return crate::clock::spawn_untracked(module_path!(), Named::new(Cow::Borrowed(name), f));
    }
    crate::clock::spawn_untracked(module_path!(), f)
}

/// A stall's line, or none: the heartbeat LATE past THRESHOLD, or a poll in HELD (each already held past it), names
/// each held thread's task, how long, and its kernel state.
fn report(
    b: &saman::Blocking,
    late: Duration,
    threshold: Duration,
    held: &[(String, i64, String, u128)],
) -> Option<String> {
    if late <= threshold && held.is_empty() {
        return None;
    }
    if held.is_empty() {
        // each thread's kernel state and wait to run: an unnamed task's hold (a thread running, or in a syscall) reads
        // apart from the machine's (threads that waited to run)
        return Some(format!(
            "no named task held past the threshold (an unnamed task, or the runtime itself); threads: {}",
            saman::stall::threads_line(&saman::stall::threads_now())
        ));
    }
    Some(
        held.iter()
            .map(|(thread, tid, task, ms)| {
                format!("{thread} in {task} for {ms} ms ({})", kernel(b, *tid))
            })
            .collect::<Vec<_>>()
            .join("; "),
    )
}

/// The head of a stall's line: every poll in progress NOW (a task waiting on a lock names the one holding it), and the
/// judge's reason JUDGED (what made the look a hold: the file call, the files the hub maps, the evidence), so that the
/// stall file says which rule of the judge held the hub.
fn stall_head(now: String, judged: &str) -> String {
    format!("{now}; {judged}")
}

/// The kernel's view of thread TID: its state, wait channel and syscall line (what a sync call waits in), and the place of
/// the `saman::lock` call it waits in (`saman::stall::lock_wait`); Linux only.
/// `ratatoskr debug stacks` reads every thread of the hub's through it.
pub fn kernel(b: &saman::Blocking, tid: i64) -> String {
    if !cfg!(target_os = "linux") {
        return "no kernel view off Linux".into();
    }
    let read = |f: &str| {
        eitri::fs::read_to_string(b, format!("/proc/self/task/{tid}/{f}"))
            .map(|s| s.trim().to_owned())
            .unwrap_or_default()
    };
    let state = read("status")
        .lines()
        .find_map(|l| l.strip_prefix("State:").map(|s| s.trim().to_owned()))
        .unwrap_or_default();
    // the place that asked for the lock, and the time in its wait: a poll can be much older than the wait in it
    let lock = saman::stall::lock_wait(tid)
        .map(|w| {
            format!(
                ", waits {} ms for the lock asked for at {}:{}",
                w.since.elapsed().as_millis(),
                w.at.file(),
                w.at.line()
            )
        })
        .unwrap_or_default();
    format!(
        "state {state}, wchan {}, syscall {}{lock}",
        read("wchan"),
        read("syscall")
    )
}

/// LINE appended to `DRGNX_RATATOSKR_STALL_FILE` too, when set (with the hub's pid and the wall time): a run whose
/// hubs' logs go with their folders (conformance roots, perf sessions) keeps its stalls there.
fn also_to(b: &saman::Blocking, line: &str) {
    use std::io::Write;
    let Some(path) = stig::var_os("DRGNX_RATATOSKR_STALL_FILE") else {
        return;
    };
    let at = crate::clock::wall_secs();
    if let Ok(mut f) = eitri::fs::append(b, path, true) {
        annall::done(
            writeln!(f, "{at:.3} pid {} {line}", std::process::id()),
            "writeln",
        );
    }
}

/// The lateness (ms) that the watchdog judged to be the machine's, summed over this process's life: a late episode that
/// no task of the hub held (`late, held by the machine`). The virtual clock's settle reads it, so its limit counts the
/// hub's own time and not the machine's ([`machine_held`]).
static MACHINE_HELD_MS: AtomicU64 = AtomicU64::new(0);

/// How long the watchdog has found the hub held by the machine so far. It never goes back. Zero where no watchdog runs.
pub fn machine_held() -> Duration {
    Duration::from_millis(MACHINE_HELD_MS.load(Ordering::Relaxed))
}

/// The machine held the hub for MS more (what the watchdog does at each late look; for the tests of what reads it).
#[cfg(any(test, feature = "test-hooks"))]
pub fn add_machine_held(ms: u64) {
    MACHINE_HELD_MS.fetch_add(ms, Ordering::Relaxed);
}

/// The running watchdog, held by the server's run: dropped (or [`Watchdog::stop`]ped) as the run returns, it ends its
/// thread before the runtime ends, whose shutdown stops the canaries (the thread reported that as a stall that never
/// ended, the hub's exit).
pub struct Watchdog {
    /// The canaries' beats, one for each worker.
    beats: Vec<Arc<saman::beat::Beat>>,
    /// The checking thread (none when the system gave no thread): its end is [`Watchdog::stop`], a drop only reports.
    thread: Option<ThreadEnd>,
    /// The canary tasks: ended with the watchdog, never left to the runtime's shutdown.
    canaries: Vec<crate::clock::Spawned<()>>,
}

impl Watchdog {
    /// The canaries end and the checking thread ends; it has reported its last line when this returns (it looks every
    /// [`TICK`], so the wait is one tick and the look it is in). It blocks: not for an async worker.
    pub fn stop(mut self) {
        for c in &self.canaries {
            c.abort();
        }
        if let Some(t) = &mut self.thread {
            let end = t.end(saman::tree::WITHIN);
            if !end.is_clean() {
                tracing::warn!(%end, "the stall watchdog's thread did not end cleanly");
            }
        }
    }

    /// The canaries' beats (the control thread reads them through `saman::beat::listen`; tests read them here).
    pub fn beats(&self) -> &[Arc<saman::beat::Beat>] {
        &self.beats
    }
}

/// What the watchdog told, as it told it: the hub's stall ring (`ratatoskr::stalls`) takes each one, and the watchdog's
/// thread is the only one that sends them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Told {
    /// A stall was found (two failing looks in a row). OWNER: the task of the longest-held poll, or `unnamed`.
    Stall {
        late_ms: u64,
        unexplained: bool,
        owner: String,
        line: String,
    },
    /// The machine's lateness, told once for the episode.
    Late { late_ms: u64, line: String },
    /// The stall ended after LASTED_MS.
    Ended { lasted_ms: u64 },
}

/// Where the watchdog sends what it told ([`Told`]).
pub type Sink = Arc<dyn Fn(Told) + Send + Sync>;

/// The owner a stall names: the task of the longest-held poll of HELD (thread, tid, task, ms), or `unnamed`.
pub fn owner_of(held: &[(String, i64, String, u128)]) -> String {
    held.iter()
        .max_by_key(|h| h.3)
        .map_or_else(|| "unnamed".to_string(), |h| h.2.clone())
}

/// Start one canary for each of WORKERS workers on the current runtime (at most [`CANARY_NAMES`]'s length) and the
/// checking thread, with THRESHOLD.  Each stall is logged once, when it is found, and its end with how long it lasted;
/// each is also sent to SINK (the hub's stall ring).
pub fn start(threshold: Duration, workers: usize, sink: Option<Sink>) -> Watchdog {
    // the frames wake a thread once with a signal: only where a stall file was asked for (a test, a conformance row)
    let frames = stig::var_os("DRGNX_RATATOSKR_STALL_FILE").is_some();
    start_to(threshold, workers, None, frames, sink)
}

/// [`start`], each line also pushed to SEEN (tests); FRAMES: a stall's line names the top frames of each thread held
/// past THRESHOLD.
fn start_to(
    threshold: Duration,
    workers: usize,
    seen: Option<Arc<Mutex<Vec<String>>>>,
    frames: bool,
    sink: Option<Sink>,
) -> Watchdog {
    let send = move |t: Told| {
        if let Some(s) = &sink {
            s(t);
        }
    };
    // where this OS's evidence comes from (Linux reads the kernel's files itself)
    #[cfg(target_os = "macos")]
    saman::stall::evidence::install(Box::new(macos::Mac::new()));
    // the ask sets it; the checking thread reads it every TICK
    let stopped = Arc::new(AtomicBool::new(false));
    let stop = stopped.clone();
    // on the checking thread, with its token
    let tell = move |b: &saman::Blocking, line: String| {
        also_to(b, &line);
        if let Some(s) = &seen {
            lock(s).push(line);
        }
    };
    let beats: Vec<Arc<saman::beat::Beat>> = CANARY_NAMES
        .iter()
        .take(workers.clamp(1, CANARY_NAMES.len()))
        .map(|name| {
            let beat =
                saman::beat::Beat::new(name, &["tick"], threshold, saman::beat::Health::Process);
            // a canary is late while the hub's own work (a task dump) holds the runtime: that is not judged
            beat.set_runtime_bound(true);
            beat
        })
        .collect();
    let mut canaries = Vec::new();
    // the probe through the blocking pool, made by the first canary: a job it submitted that no pool thread has started is
    // waiting for one, so a blocking job holds every thread of the pool. The job clears the stamp when it starts; a
    // runtime that is blocked submits nothing, so its lateness is never read as the pool's. The canary polls the job once
    // a tick and never waits for it: its beat is the runtime's, not the pool's.
    let waiting_since: Arc<Mutex<Option<stund::real::Instant>>> = Arc::default();
    for (i, beat) in beats.iter().enumerate() {
        let beat = beat.clone();
        let stamp = (i == 0).then(|| waiting_since.clone());
        // a canary is always at work: a beat that stands still is a stall, never an owner waiting for a message
        beat.busy(0);
        // a plain tokio task (not named, not on the virtual clock): its lateness is the stall; the watchdog ends it
        // (its drop aborts the task), and a task that ends leaves its beat standing, which the hub's end no longer reads
        canaries.push(crate::clock::spawn_untracked(module_path!(), async move {
            // real time (the watchdog never runs on the virtual clock); a late tick is followed by one a period after it
            let mut tick = crate::clock::real_interval(CANARY);
            let mut probe = None;
            loop {
                // timer: peer-may-vanish — the canary is how a stalled runtime is seen: a stalled task sends no notice
                tick.tick().await;
                beat.tick();
                let Some(stamp) = &stamp else { continue };
                if probe.is_none() {
                    *lock(stamp) = Some(stund::real::instant());
                    let started = stamp.clone();
                    probe = Some(crate::clock::blocking(move |_| *lock(&started) = None));
                }
                if let Some(job) = probe.as_mut() {
                    let done = std::future::poll_fn(|cx| {
                        std::task::Poll::Ready(std::pin::Pin::new(&mut *job).poll(cx).is_ready())
                    })
                    .await;
                    if done {
                        probe = None;
                    }
                }
            }
        }));
    }
    let watched = beats.clone();
    let spawned = ThreadEnd::start(
        "ratatoskr-stall",
        move || stopped.store(true, Ordering::Relaxed),
        move |b| {
            // since when the stall being reported began
            let mut stalled: Option<stund::real::Instant> = None;
            // the episode of late: the one place that counts looks and tells each cause once
            let mut episode = Episode::default();
            // the lateness of the running late episode that [`machine_held`] already holds
            let mut counted: u64 = 0;
            loop {
                // timer: peer-may-vanish — a thread that stalls sends no notice; only a look on a clock can see it
                stund::real::sleep_blocking(TICK);
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                // the evidence at this look (the threads' time on the CPU and wait to run, the throttle): what a later
                // lateness is measured from
                saman::stall::evidence::note();
                // a canary that has not ticked since the hub's own work ended is still late from that work: its
                // lateness is not judged until its next tick (a live hold is judged below, as before)
                let late = watched
                    .iter()
                    .filter(|b| !b.in_own_work_tail())
                    .map(|b| b.now().age)
                    .max()
                    .unwrap_or(Duration::ZERO);
                // a poll held past the threshold is a held worker even while the other one keeps its canary ticking
                let mut held = holders(threshold);
                // a blocking job that holds the blocking pool: the canary that goes through it is late
                let pool_wait = (*lock(&waiting_since))
                    .map(|at| at.elapsed())
                    .filter(|age| *age > threshold);
                if let Some(age) = pool_wait {
                    held.push((
                        "blocking pool".into(),
                        0,
                        "spawn_blocking probe".into(),
                        age.as_millis(),
                    ));
                }
                let mut evidence = None;
                let detail = report(b, late, threshold, &held);
                let mut judged = match &detail {
                    None => Verdict::Quiet,
                    Some(_) => {
                        let polls: Vec<HeldPoll> = held
                            .iter()
                            .map(|(thread, tid, task, ms)| {
                                saman::stall::held_poll(thread.clone(), *tid, task.clone(), *ms)
                            })
                            .collect();
                        let ev = saman::stall::evidence::read(late);
                        let maps = saman::stall::maps_now();
                        let v = judge(&Look {
                            late,
                            threshold,
                            held: &polls,
                            evidence: ev.clone(),
                            maps: maps.as_deref(),
                        });
                        evidence = Some(ev);
                        v
                    }
                };
                // the hub's own work on the runtime (a task dump) holds the workers for a bounded time: a late canary is then
                // that work, named once, and no stall; past its bound the hold reads nothing and the stall is judged again
                if let (Some(line), Some(own)) =
                    (&detail, saman::stall::own_now(stund::real::instant()))
                {
                    judged = Verdict::Late(format!(
                        "own work: {} for {} ms; {line}",
                        own.cause,
                        own.age.as_millis()
                    ));
                }
                if late < threshold {
                    counted = 0;
                }
                match episode.step(&judged) {
                    Event::Late(line) => {
                        // the machine held the hub for this long: a wait of the virtual clock does not count it
                        let late_ms = late.as_millis() as u64;
                        MACHINE_HELD_MS.fetch_add(
                            late_ms.saturating_sub(counted.min(late_ms)),
                            Ordering::Relaxed,
                        );
                        counted = late_ms;
                        let mut line = line;
                        // a worker that ran on the CPU through the lateness: where it is, once for the episode
                        if let (true, Some(Evidence::Read { workers, .. })) = (frames, &evidence)
                            && let Some(w) = workers
                                .iter()
                                .filter(|w| w.on_cpu >= CANARY && w.tid > 0)
                                .max_by_key(|w| w.on_cpu)
                        {
                            line.push_str(&format!(
                                "; frames of {}: {}",
                                w.thread,
                                self::frames::top(b, w.tid)
                            ));
                        }
                        tracing::warn!(
                            late_ms = late.as_millis() as u64,
                            held = line,
                            "late, held by the machine"
                        );
                        send(Told::Late {
                            late_ms,
                            line: line.clone(),
                        });
                        tell(b, line);
                    }
                    Event::Stall { line, unexplained } => {
                        let owner = owner_of(&held);
                        // every poll in progress, however short: a task waiting on a lock names the one holding it
                        let now = report(b, Duration::MAX, threshold, &holders(Duration::ZERO))
                            .unwrap_or_default();
                        let mut line = stall_head(now, &line);
                        // the time each worker ran and waited to run, the throttle and the pressure: what tells a hold of the
                        // hub's code from a machine that did not run it
                        if let Some(ev) = &evidence {
                            line.push_str(&format!(
                                "; evidence: {}",
                                saman::stall::judge::evidence_line(ev)
                            ));
                        }
                        if frames {
                            // where each long-held thread is now: the code that holds it, not only its kernel wait
                            for (thread, tid, _, _) in holders(threshold) {
                                line.push_str(&format!(
                                    "; frames of {thread}: {}",
                                    self::frames::top(b, tid)
                                ));
                            }
                        }
                        stalled = Some(crate::clock::real_now());
                        let late_ms = late.as_millis();
                        tracing::warn!(
                            late_ms = late_ms as u64,
                            held = line,
                            "the runtime stalled"
                        );
                        send(Told::Stall {
                            late_ms: late_ms as u64,
                            unexplained,
                            owner,
                            line: line.clone(),
                        });
                        tell(b, format!("stalled: late {late_ms} ms; {line}"));
                    }
                    Event::Ended => {
                        if let Some(since) = stalled.take() {
                            let lasted = since.elapsed().as_millis();
                            tracing::warn!(lasted_ms = lasted as u64, "the runtime stall ended");
                            send(Told::Ended {
                                lasted_ms: lasted as u64,
                            });
                            tell(b, format!("ended after {lasted} ms"));
                        }
                    }
                    Event::Nothing => {}
                }
            }
        },
    );
    let thread = spawned
        .inspect_err(|e| tracing::warn!("the stall watchdog did not start: {e}"))
        .ok();
    Watchdog {
        beats,
        thread,
        canaries,
    }
}

#[cfg(test)]
mod tests;

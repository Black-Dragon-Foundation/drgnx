//! The stall watchdog: names what holds one of the runtime's workers in sync work.
//!
//! The hub runs on two async workers.  A task that does sync work on one (a blocking syscall, a contended std lock, a
//! long computation) stalls everything that worker would run; two such tasks stall the hub.  With the watchdog on, a
//! heartbeat task on the runtime ticks every [`TICK`], and a plain thread checks it: when the tick is more than the
//! threshold late, it logs a warning naming each worker's task ([`crate::clock::spawn`]'s origin, held through
//! [`Named`]), how long that task has been in its poll, and the thread's kernel state (`/proc/self/task/TID`: state,
//! wait channel, syscall), so a stall is named by the code that held the worker.
//!
//! On when `DRGNX_RATATOSKR_STALL_MS` is set (the threshold in ms, at least 2 ticks), and in a test-hooks build off the
//! virtual clock at [`DEFAULT_MS`] (conformance rows and the perf runs).  Off in a release build by default: its tick
//! wakes the runtime 20 times a second, which an idle hub must not do.

use std::borrow::Cow;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use stund::real::Instant;

// The task names live with the concurrency standard (`saman::stall`); the watchdog and the hub's spawn read them here.
use saman::stall::holders;
pub use saman::stall::{Named, enable, on, polling};

/// The heartbeat's period.
pub const TICK: Duration = Duration::from_millis(50);

/// The threshold a test-hooks build uses when the variable is not set.
pub const DEFAULT_MS: u64 = 250;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    saman::lock(m)
}

/// The threshold from the environment: `DRGNX_RATATOSKR_STALL_MS`, else [`DEFAULT_MS`] in a test-hooks build, else
/// none (off).  VIRTUAL: the virtual clock runs (its advances judge waits themselves; off).
pub fn threshold(var: Option<&str>, test_hooks: bool, virtual_clock: bool) -> Option<Duration> {
    if virtual_clock {
        return None;
    }
    let ms = match var.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) => v.parse::<u64>().ok()?,
        None if test_hooks => DEFAULT_MS,
        None => return None,
    };
    let min = 2 * TICK.as_millis() as u64;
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
    late: Duration,
    threshold: Duration,
    held: &[(String, i64, String, u128)],
) -> Option<String> {
    if late <= threshold && held.is_empty() {
        return None;
    }
    if held.is_empty() {
        return Some(
            "no named task held past the threshold (an unnamed task, or the runtime itself)".into(),
        );
    }
    Some(
        held.iter()
            .map(|(thread, tid, task, ms)| {
                format!("{thread} in {task} for {ms} ms ({})", kernel(*tid))
            })
            .collect::<Vec<_>>()
            .join("; "),
    )
}

/// The kernel's view of thread TID: its state, wait channel and syscall line (what a sync call waits in); Linux only.
/// `ratatoskr debug stacks` reads every thread of the hub's through it.
pub fn kernel(tid: i64) -> String {
    if !cfg!(target_os = "linux") {
        return "no kernel view off Linux".into();
    }
    let read = |f: &str| {
        eitri::fs::read_to_string(format!("/proc/self/task/{tid}/{f}"))
            .map(|s| s.trim().to_owned())
            .unwrap_or_default()
    };
    let state = read("status")
        .lines()
        .find_map(|l| l.strip_prefix("State:").map(|s| s.trim().to_owned()))
        .unwrap_or_default();
    format!(
        "state {state}, wchan {}, syscall {}",
        read("wchan"),
        read("syscall")
    )
}

/// LINE appended to `DRGNX_RATATOSKR_STALL_FILE` too, when set (with the hub's pid and the wall time): a run whose
/// hubs' logs go with their folders (conformance roots, perf sessions) keeps its stalls there.
fn also_to(line: &str) {
    use std::io::Write;
    let Some(path) = std::env::var_os("DRGNX_RATATOSKR_STALL_FILE") else {
        return;
    };
    let at = crate::clock::wall_secs();
    if let Ok(mut f) = eitri::fs::append(path, true) {
        annall::done(
            writeln!(f, "{at:.3} pid {} {line}", std::process::id()),
            "writeln",
        );
    }
}

/// The heartbeat's last tick, in ms since START.
struct Beat {
    start: Instant,
    last: AtomicU64,
}

impl Beat {
    fn ms(&self) -> u64 {
        u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}

/// The running watchdog, held by the server's run: dropped (or [`Watchdog::stop`]ped) as the run returns, it ends its
/// thread before the runtime ends, whose shutdown stops the heartbeat (the thread reported that as a stall that never
/// ended, the hub's exit).
pub struct Watchdog {
    #[cfg_attr(not(test), allow(dead_code))]
    beat: Arc<Beat>,
    stopped: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Watchdog {
    /// The checking thread ends; it has reported its last line when this returns.
    pub fn stop(self) {}
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            annall::done(t.join(), "stall");
        }
    }
}

/// Start the heartbeat on the current runtime and the checking thread, with THRESHOLD.  Each stall is logged once,
/// when it is found, and its end with how long it lasted.
pub fn start(threshold: Duration) -> Watchdog {
    start_to(threshold, None)
}

/// [`start`], each line also pushed to SEEN (tests).
fn start_to(threshold: Duration, seen: Option<Arc<Mutex<Vec<String>>>>) -> Watchdog {
    let beat = Arc::new(Beat {
        start: crate::clock::real_now(),
        last: AtomicU64::new(0),
    });
    let stopped = Arc::new(AtomicBool::new(false));
    let (dog_beat, stop) = (beat.clone(), stopped.clone());
    let tell = move |line: String| {
        also_to(&line);
        if let Some(s) = &seen {
            lock(s).push(line);
        }
    };
    let b = beat.clone();
    // a plain tokio task (not named, not on the virtual clock): its lateness is the stall
    crate::clock::spawn_untracked(module_path!(), async move {
        // real time (the watchdog never runs on the virtual clock); a late tick is followed by one a TICK after it
        let mut tick = crate::clock::real_interval(TICK);
        loop {
            tick.tick().await;
            b.last.store(b.ms(), Ordering::Relaxed);
        }
    });
    let spawned = saman::spawn_thread("ratatoskr-stall", move || {
        // since when the stall being reported began (ms on the beat's clock)
        let mut stalled: Option<u64> = None;
        loop {
            stund::real::sleep_blocking(TICK);
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let now = beat.ms();
            let late = now.saturating_sub(beat.last.load(Ordering::Relaxed));
            // a poll held past the threshold is a held worker even while the other one keeps the beat
            let held = holders(threshold);
            match (
                stalled,
                report(Duration::from_millis(late), threshold, &held),
            ) {
                (None, Some(_)) => {
                    // every poll in progress, however short: a task waiting on a lock names the one holding it
                    let line = report(Duration::MAX, threshold, &holders(Duration::ZERO))
                        .unwrap_or_default();
                    stalled = Some(now);
                    tracing::warn!(late_ms = late, held = line, "the runtime stalled");
                    tell(format!("stalled: late {late} ms; {line}"));
                }
                (Some(since), None) => {
                    let lasted = now.saturating_sub(since);
                    tracing::warn!(lasted_ms = lasted, "the runtime stall ended");
                    tell(format!("ended after {lasted} ms"));
                    stalled = None;
                }
                _ => {}
            }
        }
    });
    let thread = spawned
        .inspect_err(|e| tracing::warn!("the stall watchdog did not start: {e}"))
        .ok();
    Watchdog {
        beat: dog_beat,
        stopped,
        thread,
    }
}

#[cfg(test)]
mod tests;

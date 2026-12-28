//! Trace points: one log event each, with the time on the installed clock (`stund`), for `xtask measure` and the
//! tests to read from the log (`<state>/log/drgnx.log`).

use std::collections::{BTreeMap, VecDeque};

/// A point in the editor's start and its frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trace {
    /// The process started (`main`'s first line).
    ProcessStart,
    /// The first frame was committed to the compositor.
    FirstCommit,
    /// The compositor showed the first frame (its frame callback).
    FirstPresented,
    /// Nothing is left to do: the UI thread waits for an event.
    Idle,
    /// A window's scale changed (its display, a zoom): one layout.
    Scaled,
}

impl Trace {
    /// The name the log carries in its `point` field.
    pub const fn name(self) -> &'static str {
        match self {
            Trace::ProcessStart => "process-start",
            Trace::FirstCommit => "first-commit",
            Trace::FirstPresented => "first-presented",
            Trace::Idle => "idle",
            Trace::Scaled => "scaled",
        }
    }
}

/// The log's target for trace points.
pub const TARGET: &str = "drgnx::trace";

/// Record trace point T.
pub fn trace(t: Trace) {
    let ns = u64::try_from(stund::now().as_nanos()).unwrap_or(u64::MAX);
    tracing::info!(target: TARGET, point = t.name(), t_ns = ns);
}

/// Do F, the step STEP of the editor's start, between two lines of the log. No step has a deadline: when a start stops, the
/// last line names the step that it stopped in.
pub fn start_step<T>(step: &'static str, f: impl FnOnce() -> villa::Result<T>) -> villa::Result<T> {
    tracing::info!(target: TARGET, step, "the start: begins");
    let done = f();
    tracing::info!(target: TARGET, step, ok = done.is_ok(), "the start: ended");
    done
}

/// A handler or a frame that takes this long or longer is a stall (ms): the control-plane bound.
pub const STALL_MS: u32 = 100;

/// Who made a stall.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Owner {
    /// A registry command (its id).
    Command(String),
    /// The frame itself.
    Frame,
    /// An extension (its name).
    Extension(String),
}

/// One stall.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stall {
    pub at_ns: u64,
    pub took_us: u64,
    pub owner: Owner,
}

/// The stalls of one owner in the ring.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ranked {
    pub owner: Owner,
    pub count: u32,
    pub worst_us: u64,
    pub total_us: u64,
}

/// A ring of the newest stalls. Its one writer is the UI thread.
#[derive(Clone, Debug)]
pub struct Stalls {
    cap: usize,
    ring: VecDeque<Stall>,
    dropped: u64,
    version: u64,
}

impl Stalls {
    pub fn new(cap: usize) -> Stalls {
        Stalls {
            cap,
            ring: VecDeque::new(),
            dropped: 0,
            version: 0,
        }
    }

    /// Record a handler or a frame that took TOOK_US: the new version, or `None` under [`STALL_MS`].
    pub fn record(&mut self, owner: Owner, took_us: u64, at_ns: u64) -> Option<u64> {
        if took_us < u64::from(STALL_MS) * 1000 {
            return None;
        }
        self.version += 1;
        if self.ring.len() >= self.cap {
            self.ring.pop_front();
            self.dropped += 1;
        }
        if self.cap > 0 {
            self.ring.push_back(Stall {
                at_ns,
                took_us,
                owner,
            });
        }
        Some(self.version)
    }

    /// The owners in the ring, the one with the most total time first, then the most stalls, then by name.
    pub fn ranked(&self) -> Vec<Ranked> {
        let mut by: BTreeMap<&Owner, (u32, u64, u64)> = BTreeMap::new();
        for s in &self.ring {
            let e = by.entry(&s.owner).or_default();
            e.0 += 1;
            e.1 = e.1.max(s.took_us);
            e.2 += s.took_us;
        }
        let mut out: Vec<Ranked> = by
            .into_iter()
            .map(|(owner, (count, worst_us, total_us))| Ranked {
                owner: owner.clone(),
                count,
                worst_us,
                total_us,
            })
            .collect();
        out.sort_by(|a, b| (b.total_us, b.count, &a.owner).cmp(&(a.total_us, a.count, &b.owner)));
        out
    }

    /// How many stalls the ring dropped for its cap.
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// The count of stalls recorded since the start: one version for each stall.
    pub fn version(&self) -> u64 {
        self.version
    }
}

#[cfg(test)]
mod tests;

//! What `ratatoskr debug stacks` reads of the queue while the queue's own lock may never come free: who took the lock last
//! and when, and the last frames the queue was given. Neither is behind that lock: the holder is two atomics, the frames
//! a ring under a lock of their own that is held for one push or one copy and never across any other call.
//!
//! The holder is exact while the lock is held: the lock is exclusive and its holder writes the note right after taking it,
//! so the last note is the holder's. When the lock is free the note is only the last holder.

use saman::lock;
use sleipnir::proto::Frame;
use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

/// How many frames the ring keeps.
pub const RECENT_FRAMES: usize = 64;

/// How much of one frame's text the ring keeps.
const FRAME_CHARS: usize = 300;

/// The queue's lock, as `debug stacks` found it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LockReport {
    /// The lock was taken within the wait asked for: nothing holds it for long.
    pub free: bool,
    /// The thread (kernel id) that took the lock last: while it is held, the thread holding it. 0: not known here.
    pub holder_tid: u32,
    /// How long ago that thread took it, in milliseconds.
    pub held_ms: u64,
    /// How long the report waited, in milliseconds.
    pub waited_ms: u64,
}

/// The holder's note and the frames' ring ([`Queue::watch`](super::Queue)).
#[derive(Default)]
pub struct Watch {
    holder_tid: AtomicU32,
    held_since_ms: AtomicU64,
    frames: Mutex<VecDeque<String>>,
    /// The test seam that counts ticks and holds one at its start.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) gate: TickGate,
    /// The test seam that counts the link events the owner applied (one that a batch coalesced away is not counted).
    #[cfg(test)]
    links: AtomicU64,
}

/// A test seam: it counts the queue's ticks, and holds the next tick at its start (the tick has the queue's state by
/// then) until [`TickGate::release`]: a long tick that a test can fill the queue's inbox behind. It changes nothing
/// while it is not held.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Default)]
pub struct TickGate(std::sync::Arc<GateState>);

#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
struct GateState {
    ticks: AtomicU64,
    held: Mutex<bool>,
    freed: std::sync::Condvar,
}

#[cfg(any(test, feature = "test-support"))]
impl TickGate {
    /// The next tick waits at its start until [`TickGate::release`].
    pub fn hold(&self) {
        *lock(&self.0.held) = true;
    }

    /// The held tick goes on, and no tick is held from now.
    pub fn release(&self) {
        *lock(&self.0.held) = false;
        self.0.freed.notify_all();
    }

    /// How many ticks have started, held ones too.
    pub fn ticks(&self) -> u64 {
        self.0.ticks.load(Ordering::SeqCst)
    }

    /// A tick starts: counted, and held while the gate is.
    pub(super) fn enter(&self) {
        self.0.ticks.fetch_add(1, Ordering::SeqCst);
        let mut held = lock(&self.0.held);
        while *held {
            held = self
                .0
                .freed
                .wait(held)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

/// The system's time of day in milliseconds, whatever clock is installed: the dump reads how long ago a thread took the
/// lock in real time, which a virtual clock must not change (nor stop, or the wait of [`Watch::report`] would not end).
fn now_ms() -> u64 {
    stund::real::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// This thread's kernel id (Linux), 0 elsewhere.
fn tid() -> u32 {
    #[cfg(target_os = "linux")]
    {
        thread_local! {
            // SAFETY: gettid(2) takes no argument and cannot fail.
            static TID: u32 = u32::try_from(unsafe { libc::gettid() }).unwrap_or(0);
        }
        TID.with(|t| *t)
    }
    #[cfg(not(target_os = "linux"))]
    {
        0
    }
}

impl Watch {
    /// The calling thread took the queue's lock now.
    pub(super) fn took(&self) {
        self.holder_tid.store(tid(), Ordering::Relaxed);
        self.held_since_ms.store(now_ms(), Ordering::Relaxed);
    }

    /// The report, with the lock probed for up to WAIT by TRY (it says whether the lock was taken and let go again).
    pub(super) fn report(&self, try_take: impl Fn() -> bool, wait: Duration) -> LockReport {
        let start = crate::clock::real_now();
        let mut free = try_take();
        // nothing announces that a lock is let go: a stated schedule, for at most WAIT
        while !free && start.elapsed() < wait {
            stund::real::sleep_blocking(Duration::from_millis(10));
            free = try_take();
        }
        let since = self.held_since_ms.load(Ordering::Relaxed);
        LockReport {
            free,
            holder_tid: self.holder_tid.load(Ordering::Relaxed),
            held_ms: now_ms().saturating_sub(since),
            waited_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
        }
    }

    /// Frame F from RUNNER at NOW (the queue's seconds) joins the ring: its text without the bytes it carries, a key
    /// never (a `key` frame is named, not shown), the oldest leaving when the ring is full.
    pub(super) fn frame(&self, runner: &str, f: &Frame, now: u64) {
        let text = match f {
            Frame::Key(_) => "key (not shown)".to_string(),
            Frame::Log { r, .. } => format!("log {}#{}", r.job, r.attempt),
            other => other
                .loggable()
                .unwrap_or_default()
                .chars()
                .take(FRAME_CHARS)
                .collect(),
        };
        let mut ring = lock(&self.frames);
        if ring.len() >= RECENT_FRAMES {
            ring.pop_front();
        }
        ring.push_back(format!("{now} {runner} {text}"));
    }

    /// The ring, oldest first.
    pub fn recent(&self) -> Vec<String> {
        lock(&self.frames).iter().cloned().collect()
    }

    /// The owner applied one link event.
    #[cfg(test)]
    pub(super) fn linked(&self) {
        self.links.fetch_add(1, Ordering::SeqCst);
    }

    /// How many link events the owner applied.
    #[cfg(test)]
    pub(super) fn links_applied(&self) -> u64 {
        self.links.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ring_keeps_the_last_frames_and_never_a_key() {
        let w = Watch::default();
        for n in 0..(RECENT_FRAMES as u64 + 5) {
            w.frame("r1", &Frame::Unknown, n);
        }
        let kept = w.recent();
        assert_eq!(kept.len(), RECENT_FRAMES);
        assert!(kept[0].starts_with("5 r1"), "{:?}", kept[0]);
        assert!(
            kept.last()
                .is_some_and(|l| l.starts_with(&format!("{} r1", RECENT_FRAMES as u64 + 4)))
        );
    }

    // [D] no secret in a dump: a job's key travels in a `key` frame, and the ring names the frame and never shows it
    #[test]
    fn a_key_frame_is_named_in_the_ring_and_its_value_is_never_in_it() {
        use sleipnir::proto::{JobRef, Key, Nonce};
        let w = Watch::default();
        let key = Frame::Key(Key {
            r: JobRef {
                job: "j1".into(),
                attempt: 1,
                nonce: Nonce([7; 16]),
            },
            name: "API_KEY".into(),
            value: serde_json::from_value(serde_json::json!("sk-the-secret-value")).unwrap(),
        });
        w.frame("r1", &key, 5);
        let ring = w.recent().join("\n");
        assert!(ring.contains("key (not shown)"), "{ring}");
        assert!(!ring.contains("sk-the-secret-value"), "{ring}");
        assert!(!ring.contains("API_KEY"), "{ring}");
    }

    #[test]
    fn the_report_names_the_last_taker_and_waits_only_as_long_as_asked() {
        let w = Watch::default();
        w.took();
        let held = w.report(|| false, Duration::from_millis(30));
        assert!(!held.free);
        assert_eq!(held.holder_tid, tid());
        assert!(held.waited_ms >= 30, "{held:?}");
        let free = w.report(|| true, Duration::from_millis(30));
        assert!(free.free);
        assert!(free.waited_ms < 30, "{free:?}");
    }
}

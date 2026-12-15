//! What `ratatoskr debug stacks` reads of the queue while its owner thread is busy: the last frames the queue was given,
//! a ring under a lock of its own that is held for one push or one copy and never across any other call. (What the owner
//! does now is its report, `Queue::owner_report`.)

use saman::lock;
use sleipnir::proto::Frame;
use std::collections::VecDeque;
use std::sync::Mutex;
#[cfg(any(test, feature = "test-support"))]
use std::sync::atomic::{AtomicU64, Ordering};

/// How many frames the ring keeps.
pub const RECENT_FRAMES: usize = 64;

/// How much of one frame's text the ring keeps.
const FRAME_CHARS: usize = 300;

/// The frames' ring ([`Queue::watch`](super::Queue)).
#[derive(Default)]
pub struct Watch {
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
    /// The ticks that found the gate held and waited.
    parked: AtomicU64,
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

    /// How many ticks have waited at their start for [`TickGate::release`]. A tick that started before the hold is not
    /// one of them, so a test that waits for this count knows the owner is held, whichever tick it is.
    pub fn parked(&self) -> u64 {
        self.0.parked.load(Ordering::SeqCst)
    }

    /// A tick starts: counted, and held while the gate is.
    pub(super) fn enter(&self) {
        self.0.ticks.fetch_add(1, Ordering::SeqCst);
        let mut held = lock(&self.0.held);
        if *held {
            self.0.parked.fetch_add(1, Ordering::SeqCst);
        }
        while *held {
            held = self
                .0
                .freed
                .wait(held)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

impl Watch {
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
}

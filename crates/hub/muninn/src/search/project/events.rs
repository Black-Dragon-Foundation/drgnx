//! The project's queue of the watcher's events: bounded, so a burst (a build in a worktree) cannot grow it without limit.

use hrafn::WatchEvent;

/// The most events the queue holds. Past it the queue is one [`WatchEvent::Overflow`]: every tree is stale, and the next
/// pass reads everything, as after the kernel's own overflow.
pub(super) const EVENT_CAP: usize = 4096;

/// EV queued behind HELD. A queue that is one overflow stays one; a queue that is full becomes one.
pub(super) fn push_event(held: &mut Vec<WatchEvent>, ev: WatchEvent) {
    if held.first() == Some(&WatchEvent::Overflow) {
        return;
    }
    if held.len() >= EVENT_CAP {
        held.clear();
        held.push(WatchEvent::Overflow);
        return;
    }
    held.push(ev);
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (memory only).
    use super::*;

    fn file(n: usize) -> WatchEvent {
        WatchEvent::File {
            tree: hrafn::MAIN_TREE.into(),
            rel: format!("f{n}"),
        }
    }

    /// Up to the cap every event is kept, in order. Past it the queue is one overflow, which stays one, whatever comes.
    #[test]
    fn a_burst_past_the_cap_is_one_overflow() {
        let mut q = Vec::new();
        for n in 0..EVENT_CAP {
            push_event(&mut q, file(n));
        }
        assert_eq!(q.len(), EVENT_CAP, "kept up to the cap");
        assert_eq!(q[1], file(1));
        push_event(&mut q, file(EVENT_CAP));
        assert_eq!(q, [WatchEvent::Overflow], "past the cap: one rescan");
        for n in 0..10 {
            push_event(&mut q, file(n));
        }
        assert_eq!(q, [WatchEvent::Overflow], "it stays one");
    }
}

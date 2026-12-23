//! The project's queue of the watcher's events: bounded, so a burst (a build in a worktree) cannot grow it without limit.
//! And what one step took from it ([`Taken`]), which the step writes to the store or gives back.

use super::track::Batch;
use hrafn::WatchEvent;
use std::collections::{BTreeSet, HashMap, HashSet};

/// The most events the queue holds. Past it the queue is one [`WatchEvent::Overflow`]: every tree is stale, and the next
/// pass reads everything, as after the kernel's own overflow.
pub(super) const EVENT_CAP: usize = 4096;

/// EV queued behind HELD. A queue that is one overflow stays one; a queue that is full becomes one. Whether an event is not
/// in the queue after this.
pub(super) fn push_event(held: &mut Vec<WatchEvent>, ev: WatchEvent) -> bool {
    if held.first() == Some(&WatchEvent::Overflow) {
        return true;
    }
    if held.len() >= EVENT_CAP {
        held.clear();
        held.push(WatchEvent::Overflow);
        return true;
    }
    held.push(ev);
    false
}

/// What a step took from the queue and the store does not have yet. It is kept whole until the store has all of it: a
/// second write of one of its parts changes no answer (a save reads its file again, a mark is a mark, a tree is checked
/// again).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Taken {
    /// The main checkout's saved files.
    pub saves: BTreeSet<String>,
    /// The folders that went away, by tree key: the write names the files that the rows have below them.
    pub folders: BTreeSet<(String, String)>,
    /// Git moved in the main checkout.
    pub git: bool,
    /// The worktrees' saved files, by tree key.
    pub hints: HashMap<String, BTreeSet<String>>,
    /// The worktrees git moved in.
    pub gits: HashSet<String>,
    /// Events were lost: every tree is stale and a pass is due.
    pub overflow: bool,
    /// The trees the watcher lost.
    pub lost: BTreeSet<String>,
    /// The trees whose rules moved (the main checkout too).
    pub rules: BTreeSet<String>,
    /// The main checkout joined the watch: what happened before is in no event, so a pass is due.
    pub joined: bool,
}

impl Taken {
    /// What a step took from the queue, behind what is here already.
    pub fn take(&mut self, batch: Batch) {
        batch.lost.into_iter().for_each(|key| self.lose(key));
        self.rules.extend(batch.rules);
        self.joined |= batch.joined;
        batch.events.into_iter().for_each(|ev| self.add(ev));
        self.bound();
    }

    /// Whether nothing waits for the store.
    pub fn is_empty(&self) -> bool {
        *self == Taken::default()
    }

    /// EV, of the queue.
    pub fn add(&mut self, ev: WatchEvent) {
        match ev {
            WatchEvent::File { tree, rel } => self.file(tree, rel),
            WatchEvent::FolderGone { tree, rel } => {
                self.folders.insert((tree, rel));
            }
            WatchEvent::Git { tree } if tree == hrafn::MAIN_TREE => self.git = true,
            WatchEvent::Git { tree } => {
                self.gits.insert(tree);
            }
            WatchEvent::Overflow => self.overflow = true,
            // the lock is read at need, by the due query's caller; the lost trees and the moved rules come beside the queue
            // ([`Batch`])
            WatchEvent::Lock { .. }
            | WatchEvent::Ref { .. }
            | WatchEvent::Rules { .. }
            | WatchEvent::Lost { .. }
            | WatchEvent::Cookie { .. } => {}
        }
    }

    /// The file REL of the tree KEY changed. A save in a worktree wakes nothing here: it is its overlay's.
    pub fn file(&mut self, key: String, rel: String) {
        if key == hrafn::MAIN_TREE {
            self.saves.insert(rel);
        } else {
            self.hints.entry(key).or_default().insert(rel);
        }
    }

    /// The tree KEY, lost by the watcher. The main checkout's loss is a loss of events.
    pub fn lose(&mut self, key: String) {
        if key == hrafn::MAIN_TREE {
            self.overflow = true;
        } else {
            self.lost.insert(key);
        }
    }

    /// Past the queue's cap (steps that fail keep what they took) the files are one overflow, as in the queue.
    pub fn bound(&mut self) {
        let files = self.saves.len()
            + self.folders.len()
            + self.hints.values().map(BTreeSet::len).sum::<usize>();
        if files > EVENT_CAP {
            self.saves.clear();
            self.folders.clear();
            self.hints.clear();
            self.overflow = true;
        }
    }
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
            assert!(!push_event(&mut q, file(n)));
        }
        assert_eq!(q.len(), EVENT_CAP, "kept up to the cap");
        assert_eq!(q[1], file(1));
        assert!(push_event(&mut q, file(EVENT_CAP)), "events are gone");
        assert_eq!(q, [WatchEvent::Overflow], "past the cap: one rescan");
        for n in 0..10 {
            assert!(push_event(&mut q, file(n)), "and this one too");
        }
        assert_eq!(q, [WatchEvent::Overflow], "it stays one");
    }

    /// What failed steps keep does not grow past the queue's cap: it is an overflow then, and the lost trees and the trees
    /// with new rules stay named.
    #[test]
    fn what_failed_steps_keep_is_bounded() {
        let mut t = Taken::default();
        assert!(t.is_empty());
        t.take(Batch {
            events: (0..EVENT_CAP).map(file).collect(),
            lost: ["w1".to_string()].into(),
            rules: ["w2".to_string()].into(),
            joined: true,
            at: 1,
        });
        assert_eq!((t.saves.len(), t.overflow), (EVENT_CAP, false));
        t.take(Batch {
            events: vec![file(EVENT_CAP)],
            ..Batch::default()
        });
        assert_eq!((t.saves.len(), t.overflow), (0, true));
        assert!(t.lost.contains("w1") && t.rules.contains("w2") && t.joined);
        assert!(!t.is_empty());
    }
}

//! The reclaims of frozen jobs (the allocator design, 5.3.5): how far the push of each one's memory to swap is, for the
//! controller's [`Push`]. The books are in memory only and their owner is the controller's link: a `serve` that starts
//! again has none, finds the job frozen by its record, and asks for a step anew while the memory is short.
//!
//! One ask goes in steps of at most [`STEP_MIB`]. A step's effect is judged only by a look at the machine that began after
//! the ask's last step landed: an earlier look can have read the memory before it.

use std::collections::BTreeMap;

use forseti::control::Push;

use crate::linux::probe::JobRead;

/// The most that one write asks the kernel for, MiB: a thaw or a stop never waits behind a longer one.
// fixed: unit — 1 GiB, a few seconds of a slow disk
const STEP_MIB: u64 = 1024;

/// An ask moved something when at least this share of it left the memory.
// fixed: floor — less is what a cgroup's counters drift by
const MOVED_PART: u64 = 16;

/// How far an ask is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// Its steps run.
    Runs,
    /// Its last step landed; no look began since.
    Landed,
    /// A look that began after that is under way.
    Looking,
    /// A look read what it moved; true: something, so another ask can help.
    Judged(bool),
}

/// The push of one frozen attempt's memory.
#[derive(Clone, Debug)]
struct One {
    /// The number of this ask, so a step of an earlier one does not end it.
    turn: u64,
    /// What it asks for, and what of that no step asked for yet, MiB.
    ask_mib: u64,
    left_mib: u64,
    /// What the job held when it was asked for, MiB.
    held_mib: u64,
    state: State,
}

/// The pushes, by run id.
#[derive(Clone, Debug, Default)]
pub(super) struct Pushes {
    turn: u64,
    by_id: BTreeMap<String, One>,
}

impl Pushes {
    /// ASK_MIB are to leave the memory of attempt ID, which holds HELD_MIB now.
    pub(super) fn ask(&mut self, id: &str, ask_mib: u64, held_mib: u64) {
        self.turn += 1;
        self.by_id.insert(
            id.to_string(),
            One {
                turn: self.turn,
                ask_mib,
                left_mib: ask_mib,
                held_mib,
                state: State::Runs,
            },
        );
    }

    /// The next step of ID's ask: the ask's number and the step's MiB; none when nothing is left of it.
    pub(super) fn step(&mut self, id: &str) -> Option<(u64, u64)> {
        let one = self.by_id.get_mut(id).filter(|o| o.state == State::Runs)?;
        let mib = one.left_mib.min(STEP_MIB);
        one.left_mib -= mib;
        (mib > 0).then_some((one.turn, mib))
    }

    /// A step of ask TURN of ID landed, OK when the kernel reclaimed all of it. True: the ask has a next step.
    pub(super) fn landed(&mut self, id: &str, turn: u64, ok: bool) -> bool {
        let Some(one) = self.by_id.get_mut(id).filter(|o| o.turn == turn) else {
            return false;
        };
        if ok && one.left_mib > 0 {
            return true;
        }
        one.state = State::Landed;
        false
    }

    /// A look at the machine begins.
    pub(super) fn look_begins(&mut self) {
        for one in self.by_id.values_mut() {
            if one.state == State::Landed {
                one.state = State::Looking;
            }
        }
    }

    /// A look read JOBS (by run id): it judges the asks that landed before it began.
    pub(super) fn looked(&mut self, jobs: &BTreeMap<String, JobRead>) {
        for (id, one) in &mut self.by_id {
            if one.state == State::Looking {
                let holds = jobs.get(id).map_or(0, |j| j.current_mib);
                let moved = one.held_mib.saturating_sub(holds);
                one.state = State::Judged(moved > 0 && moved >= one.ask_mib / MOVED_PART);
            }
        }
    }

    /// The push of ID ended with its freeze.
    pub(super) fn end(&mut self, id: &str) {
        self.by_id.remove(id);
    }

    /// Keeps only the pushes of the attempts that HERE says are here.
    pub(super) fn keep(&mut self, here: impl Fn(&str) -> bool) {
        self.by_id.retain(|id, _| here(id));
    }

    /// What the controller may ask of ID.
    pub(super) fn of(&self, id: &str) -> Push {
        match self.by_id.get(id).map(|o| o.state) {
            None | Some(State::Judged(true)) => Push::Can,
            Some(State::Judged(false)) => Push::Dry,
            Some(State::Runs | State::Landed | State::Looking) => Push::Runs,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn holds(mib: u64) -> BTreeMap<String, JobRead> {
        BTreeMap::from([(
            "j_1".to_string(),
            JobRead {
                current_mib: mib,
                ..JobRead::default()
            },
        )])
    }

    // [D] a look that began before the step landed does not judge it; the next one does
    #[test]
    fn only_a_look_after_the_step_judges_it() {
        let mut p = Pushes::default();
        p.ask("j_1", 500, 8000);
        let (turn, mib) = p.step("j_1").unwrap();
        assert_eq!(mib, 500);
        p.look_begins();
        assert!(!p.landed("j_1", turn, true));
        p.looked(&holds(8000));
        assert_eq!(p.of("j_1"), Push::Runs, "that look read the memory before");
        p.look_begins();
        p.looked(&holds(7500));
        assert_eq!(p.of("j_1"), Push::Can);
    }

    // [D] a long ask goes in steps; a step that fails ends it, and one that moved nothing is dry
    #[test]
    fn an_ask_goes_in_steps_until_one_fails() {
        let mut p = Pushes::default();
        p.ask("j_1", 2500, 8000);
        let (turn, first) = p.step("j_1").unwrap();
        assert_eq!(first, 1024);
        assert!(p.landed("j_1", turn, true));
        assert_eq!(p.step("j_1"), Some((turn, 1024)));
        assert!(!p.landed("j_1", turn, false));
        p.look_begins();
        p.looked(&holds(8000));
        assert_eq!(p.of("j_1"), Push::Dry);
    }

    // [D] a step of an ask that ended with its freeze says nothing of the next freeze's
    #[test]
    fn a_late_step_does_not_end_the_next_ask() {
        let mut p = Pushes::default();
        p.ask("j_1", 100, 8000);
        let (old, _) = p.step("j_1").unwrap();
        p.end("j_1");
        p.ask("j_1", 100, 8000);
        p.step("j_1").unwrap();
        assert!(!p.landed("j_1", old, true));
        p.look_begins();
        p.looked(&holds(7000));
        assert_eq!(p.of("j_1"), Push::Runs);
    }
}

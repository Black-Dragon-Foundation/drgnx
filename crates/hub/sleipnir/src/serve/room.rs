//! The runner's word that room came back (`room` frame). An offer the runner refuses for want of memory
//! ([`forseti::WaitReason::NoRoom`]) is held off it by the hub until memory is freed there. A job of ours that ends says
//! so (`finished`); a machine that is short only because of other processes says nothing, so the runner says it: it
//! keeps how much its headroom must grow for the refused offer to fit, and the machine read it makes anyway for `ready`
//! tells when the headroom first reaches that. Once per crossing: no repeat while the headroom stays above, and a new
//! refusal arms it again. No timer: the read is the existing one.

/// What the runner waits for after its refusals.
#[derive(Debug, Default)]
pub(super) struct Room {
    /// The headroom, MiB, at which the largest refused offer fits (none: nothing is waiting for room).
    target: Option<i64>,
    /// An offer was refused for the memory ladder's stop ([`forseti::WaitReason::LadderStop`]) and its end is not told yet.
    stopped: bool,
}

impl Room {
    /// An offer needing NEED_MIB was refused while the runner's headroom was REFUSED_FREE_MIB by the admission's own
    /// count, and FREE_NOW_MIB by the last machine read: the offer fits once the read's headroom has grown by the
    /// shortfall. The largest target of the refusals is kept.
    pub(super) fn refused(&mut self, free_now_mib: i64, refused_free_mib: i64, need_mib: u64) {
        let shortfall = i64::try_from(need_mib)
            .unwrap_or(i64::MAX)
            .saturating_sub(refused_free_mib);
        let target = free_now_mib.saturating_add(shortfall);
        self.target = Some(self.target.map_or(target, |t| t.max(target)));
    }

    /// An offer was refused for the ladder's stop: the end of the stop is told once.
    pub(super) fn stop_refused(&mut self) {
        self.stopped = true;
    }

    /// The ladder's stop is STOPPED now: whether it has just ended with a refusal waiting for it (told once).
    pub(super) fn stop_lifted(&mut self, stopped: bool) -> bool {
        if self.stopped && !stopped {
            self.stopped = false;
            return true;
        }
        false
    }

    /// The machine read says the headroom is FREE_MIB: the headroom to tell when it has reached what the refusals wait
    /// for (and nothing is waited for after), else none.
    pub(super) fn crossed(&mut self, free_mib: i64) -> Option<i64> {
        match self.target {
            Some(t) if free_mib >= t => {
                self.target = None;
                Some(free_mib)
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] pure (proof run 10i: a job held for room, the machine short for another reason, no `finished` to come) The
    // crossing is told once: not before the headroom reaches the need, not again while it stays above, and a new refusal
    // arms it again.
    #[test]
    fn the_crossing_sends_one_room_and_a_new_refusal_arms_it_again() {
        let mut room = Room::default();
        // nothing waits: a high headroom says nothing
        assert_eq!(room.crossed(100_000), None);
        // refused: needs 22528, the admission had 22468: 60 MiB more than the read's 22000 now
        room.refused(22_000, 22_468, 22_528);
        assert_eq!(room.crossed(22_000), None, "no growth yet");
        assert_eq!(room.crossed(22_059), None, "59 MiB is not enough");
        assert_eq!(room.crossed(22_060), Some(22_060), "the crossing");
        assert_eq!(room.crossed(30_000), None, "once per crossing");
        assert_eq!(room.crossed(22_060), None, "and not on a later read");
        // a new refusal arms it
        room.refused(30_000, 30_000, 31_000);
        assert_eq!(room.crossed(30_500), None);
        assert_eq!(room.crossed(31_000), Some(31_000));
    }

    // [D] pure (proof run 10j2: every offer refused for the ladder's stop, many a second) The end of the ladder's stop is
    // told once after a refusal for it: not while it lasts, not without a refusal, and a new refusal arms it again.
    #[test]
    fn the_end_of_the_ladders_stop_is_told_once_after_a_refusal() {
        let mut room = Room::default();
        // no refusal: nothing to tell
        assert!(!room.stop_lifted(true));
        assert!(!room.stop_lifted(false));
        room.stop_refused();
        assert!(!room.stop_lifted(true), "the stop lasts");
        assert!(room.stop_lifted(false), "the stop ended");
        assert!(!room.stop_lifted(false), "once");
        room.stop_refused();
        assert!(room.stop_lifted(false), "a new refusal arms it again");
    }

    // [D] pure: the largest refusal sets the headroom that is waited for
    #[test]
    fn the_largest_refused_need_is_the_one_waited_for() {
        let mut room = Room::default();
        room.refused(1000, 1000, 1500);
        room.refused(1000, 1000, 3000);
        room.refused(1000, 1000, 2000);
        assert_eq!(room.crossed(2999), None);
        assert_eq!(room.crossed(3000), Some(3000));
    }
}

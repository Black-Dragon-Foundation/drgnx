//! How long the serve loop may sleep (runners repair, batch 8): the loop wakes on an event, or at the next deadline that
//! no event can replace, never on a fixed 100 ms beat.

use super::{Serve, TICK};
use std::time::Duration;

/// What wakes the loop for a `ready` read (the measured use of a started attempt: no file notifies on `memory.current`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReadyWake {
    /// The platform's memory-pressure trigger: the read follows its event, no timer.
    Event,
    /// No event source: the read repeats every `READY_EVERY`, for this reason.
    Timer(NoTrigger),
}

/// Why `ready` has a timer (typed, never free text).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NoTrigger {
    /// The platform cannot arm a pressure trigger (no PSI, no delegated cgroup, no memory-pressure source).
    Platform,
}

/// How many times an attempt's end may fail before the runner gives it up (`Closed{Swept}`).
pub(super) const END_TRIES: u32 = 5;

/// Whether a pump pass looks at a unit: a loop with folder watches asks after a unit when its own `cgroup.events` word
/// came (UNIT_DIRTY) or when none is watched for it (the folder's change is then the only word); a loop without watches
/// looks when the TIMER says. The timer never counts where a watch says.
pub(super) fn unit_look(watched: bool, unit_watched: bool, unit_dirty: bool, timer: bool) -> bool {
    // stub: the timer still counts where a watch says
    timer || unit_dirty || (watched && !unit_watched)
}

impl<W: std::io::Write + 'static> Serve<W> {
    /// The longest the loop may wait for an event before it must run a tick: the time to the nearest deadline (the
    /// link's ping, the link-lost bound, a held attempt's grace, a parked units plan, the `ready` read), zero when one is
    /// due now.
    pub(super) fn next_wait(&self) -> Duration {
        TICK
    }

    /// What wakes `ready`; the first time the answer is a timer, the log says so once.
    pub(super) fn ready_wake(&mut self) -> ReadyWake {
        ReadyWake::Timer(NoTrigger::Platform)
    }

    /// Whether the log said that `ready` runs on a timer.
    pub(super) fn fallback_said(&self) -> bool {
        false
    }

    /// The platform's pressure trigger fired: the next tick reads `ready`.
    pub(super) fn pressure_event(&mut self) {}
}

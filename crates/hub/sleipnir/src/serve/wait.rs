//! How long the serve loop may sleep (runners repair, batch 8): the loop wakes on an event, or at the next deadline that
//! no event can replace, never on a fixed 100 ms beat.

use super::{LINK_LOST_AFTER, PING_EVERY, READY_EVERY, Serve, TICK, UNITS_WAIT_S};
use forseti::attempt::Phase;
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

/// The pressures that offers were refused for, each with its limit: the runner reads `ready` on the beat while any is
/// still over its limit, and the hub offers a refused job again when its own figure has fallen (a refusal for CPU and one
/// for IO are two holds, each ended by its own figure: the concurrency audit, C15).
#[derive(Debug, Default)]
pub(super) struct PressureHolds(std::collections::BTreeMap<&'static str, f64>);

impl PressureHolds {
    /// An offer was refused because figure WHAT was over LIMIT.
    pub(super) fn refused(&mut self, what: &'static str, limit: f64) {
        self.0.insert(what, limit);
    }

    /// The machine was read as PSI: each figure that is under its limit now, or that is not given, is let go
    /// ([`forseti::Psi::holds`]).
    pub(super) fn read(&mut self, psi: &forseti::Psi) {
        self.0.retain(|what, limit| psi.holds(what, *limit));
    }

    /// Whether a figure is still over its limit: `ready` is read on the beat.
    pub(super) fn any(&self) -> bool {
        !self.0.is_empty()
    }
}

/// The stall that wakes the memory-pressure trigger, µs: `some` tasks stalled 150 ms in one window.
pub(super) const PRESSURE_STALL_US: u64 = 150_000;

/// How many times an attempt's end may fail before the runner gives it up (`Closed{Swept}`).
pub(super) const END_TRIES: u32 = 5;

/// How long to the end of a held attempt's grace (UNTIL, wall seconds; NOW the same). A grace that is over but not yet
/// reaped (its attempt is busy) is retried at the next beat.
pub(super) fn grace_wait(until: u64, now: u64) -> Duration {
    match until.saturating_sub(now) {
        0 => TICK,
        s => Duration::from_secs(s),
    }
}

/// Whether a pump pass looks at a unit: a loop with folder watches asks after a unit when its own `cgroup.events` word
/// came (UNIT_DIRTY) or when none is watched for it (the folder's change is then the only word); a loop without watches
/// looks when the TIMER says. The timer never counts where a watch says.
pub(super) fn unit_look(watched: bool, unit_watched: bool, unit_dirty: bool, timer: bool) -> bool {
    if watched {
        unit_dirty || !unit_watched
    } else {
        timer
    }
}

impl<W: std::io::Write + 'static> Serve<W> {
    /// The longest the loop may wait for an event before it must run a tick: the time to the nearest deadline (the
    /// link's ping, the link-lost bound, a held attempt's grace, a parked units plan, the `ready` read), zero when one is
    /// due now.
    pub(super) fn next_wait(&self) -> Duration {
        // (a read still running ends as an event: no spin until then)
        if self.ready_due && !self.running("ready") {
            return Duration::ZERO;
        }
        let now = super::now_s();
        let left = |every: Duration, since: super::Instant| every.saturating_sub(since.elapsed());
        // the deadlines a protocol sets: the link's bounds (the cleanup has no timer: it runs on events)
        let mut wait = left(LINK_LOST_AFTER, self.last_frame).min(left(PING_EVERY, self.last_ping));
        for l in self.live.values() {
            if let Phase::Held { until, .. } = l.meta.record.phase {
                wait = wait.min(grace_wait(until, now));
            }
        }
        for (_, since) in self.parked.values() {
            let s = (since + UNITS_WAIT_S + 1).saturating_sub(now);
            wait = wait.min(Duration::from_secs(s).max(TICK));
        }
        // Each beat below is a DEBT row of `platform_tests/idle.rs` (its owner plan, and a test that it still beats).
        // timer: no-event-yet: a failed end is tried again after `testfeed::EVERY`; no event says that the failure passed
        if !self.retest.is_empty() {
            wait = wait.min(TICK);
        }
        // timer: no-event-yet: an attach the hub did not answer is asked again at the next beat
        if !self.owed_attach.is_empty() {
            wait = wait.min(TICK);
        }
        // timer: no-event-yet: the telemetry sampler is pushed its targets every `PUSH_EVERY`
        if self.telemetry.is_some() {
            wait = wait.min(TICK);
        }
        if self.disk_check_due() {
            wait = wait.min(TICK);
        }
        if let Some(every) = self.disk.next_check
            && self.room.disk_waiting()
        {
            wait = wait.min(left(every, self.disk.last_pass));
        }
        // timer: peer-may-vanish: a process outside drgnx's jobs frees memory with no event (a pressure trigger fires when
        // pressure rises, never when it falls), and only a job refused for room has a reason to look; with none waiting
        // there is no timer, and the read that finds the room grown ends the wait (proof run ipf8b)
        if self.room.room_waiting() {
            wait = wait.min(left(READY_EVERY, self.last_ready));
        }
        // timer: no-event-source: a job refused for a pressure over its limit waits for that figure to fall, and no event says
        // that it fell (a pressure trigger fires when pressure rises, never when it falls); the read that finds it under the
        // limit ends the wait, with no job running or room waiting (the install proof of 2026-12-16)
        if self.pressure_over.any() {
            wait = wait.min(left(READY_EVERY, self.last_ready));
        }
        // timer: no-event-source: a job frozen for other programs' load goes on when the hub sees the memory calm again, in a
        // `ready` read after the settle; the calm is no event (a pressure trigger fires when pressure rises, never when it
        // falls), so while the runner holds such a freeze it reads the host on the beat. Without it the hub waited for a read that
        // never came (audit fault 4)
        if !self.load_frozen.is_empty() {
            wait = wait.min(left(READY_EVERY, self.last_ready));
        }
        // the measured use of a started attempt: a timer only where no pressure trigger exists
        if !self.started().is_empty() && !self.platform.pressure_trigger() {
            wait = wait.min(left(READY_EVERY, self.last_ready));
        }
        // timer: no-event-source: no folder watch could be made (no inotify), so no event says that a log grew or a unit
        // ended; the units and the logs are looked at on the beat (the file-watch owner plan moves this)
        if self.watch.is_none() && !self.live.is_empty() {
            wait = wait.min(left(READY_EVERY, self.last_units)).min(TICK);
        }
        // timer: no-event-yet: the watchdog's files are read every `READY_EVERY`
        if self.cfg.watchdog.is_some() {
            wait = wait.min(left(READY_EVERY, self.last_units));
        }
        wait
    }

    /// What wakes `ready`; the first time the answer is a timer, the log says so once.
    pub(super) fn ready_wake(&mut self) -> ReadyWake {
        if self.platform.pressure_trigger() {
            return ReadyWake::Event;
        }
        if !self.fallback_said {
            self.fallback_said = true;
            annall::eline!(
                "sleipnir serve: no memory-pressure trigger on this platform: `ready` is read every {} s",
                READY_EVERY.as_secs()
            );
        }
        // timer: no event source exists on this platform (no PSI, no delegated cgroup, no memory-pressure source)
        ReadyWake::Timer(NoTrigger::Platform)
    }

    /// Whether the log said that `ready` runs on a timer.
    #[cfg(test)]
    pub(super) fn fallback_said(&self) -> bool {
        self.fallback_said
    }

    /// Arms the platform's pressure trigger: WAKE is called at each event; where none arms, `ready` keeps its timer.
    pub(super) fn arm_pressure(
        &self,
        b: &saman::Blocking,
        wake: impl Fn() -> bool + Send + 'static,
    ) {
        // `some` tasks stalled 150 ms in a window; the window is the probe's (2 s)
        self.platform.arm_pressure(
            b,
            crate::linux::probe::Stall::Some,
            PRESSURE_STALL_US,
            Box::new(wake),
        );
    }

    /// Arms the platform's source of presence: each change of the machine's sessions is an [`super::Event::Presence`].
    pub(super) fn arm_presence(
        &self,
        b: &saman::Blocking,
        wake: impl Fn(super::presence::Seen) -> bool + Send + 'static,
    ) {
        self.platform.arm_presence(b, Box::new(wake));
    }

    /// The machine's sessions changed: the mode follows, and a change of it is sent as a `ready` at once.
    pub(super) fn presence_event(&mut self, seen: &super::presence::Seen) {
        if self.presence.apply(seen) {
            self.ready_due = true;
        }
    }

    /// The platform's pressure trigger fired: the next tick reads `ready`.
    pub(super) fn pressure_event(&mut self) {
        self.ready_due = true;
    }
}

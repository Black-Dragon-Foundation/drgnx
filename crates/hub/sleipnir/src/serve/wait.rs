//! How long the serve loop may sleep (runners repair, batch 8): the loop wakes on an event, or at the next deadline that
//! no event can replace, never on a fixed 100 ms beat.

use super::{READY_EVERY, Serve, TICK, UNITS_WAIT_S};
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

/// How many seconds of the job's time are left at NOW for the build that attempt phase P runs, with the listing of its
/// programs; none while it runs neither. The run that follows has its own time box (job-exec's).
pub(super) fn build_left(p: &super::phase::Phase<Box<super::Prepared>>, now: u64) -> Option<u64> {
    let begun = p.begun()?;
    let limit = p.prep().meta.spec.timeout_s.max(1);
    Some((begun + limit).saturating_sub(now))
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
        // an owed settle of the pool folders starts when the one in flight ends (an event); one its class refused waits for
        // a call's end
        if self.settle_due && !self.settle_refused && !self.running("settle") {
            return Duration::ZERO;
        }
        let now = super::now_s();
        let left = |every: Duration, since: super::Instant| every.saturating_sub(since.elapsed());
        // the deadlines a protocol sets: the link's bounds (the cleanup has no timer: it runs on events)
        let link = self.sizing.link.sane();
        let mut wait = left(link.lost(), self.last_heard()).min(left(link.ping(), self.last_ping));
        for l in self.live.values() {
            if let Phase::Held { until, .. } = l.meta.record.phase {
                wait = wait.min(grace_wait(until, now));
            }
        }
        for since in self.parked.values().filter_map(|p| p.since()) {
            let s = (since + UNITS_WAIT_S + 1).saturating_sub(now);
            wait = wait.min(Duration::from_secs(s).max(TICK));
        }
        // timer: a deadline that the job sets (its time box, `timeout`): a one-shot, set only while its build runs. The
        // build's end is an event; its use of the job's time is none
        for s in self.parked.values().filter_map(|p| build_left(p, now)) {
            wait = wait.min(Duration::from_secs(s).max(TICK));
        }
        // timer: no-event-source: no event says that a disk works again after a file error in the pool folders, or that the
        // system gives a thread again; one one-shot deadline, set only while such an error is open ([`Serve::look_later`])
        if let Some(d) = self.look_again {
            wait = wait.min(d.remaining(super::Instant::now()));
        }
        // timer: no-event-source: a deadline the design sets (the longest time that a power loss may take a folder's files);
        // one one-shot deadline, set only while a pool folder keeps what no sync covered
        if let Some(d) = self.sync_look() {
            wait = wait.min(d.remaining(super::Instant::now()));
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
            && self.link.disk_waiting()
        {
            wait = wait.min(left(every, self.disk.last_pass));
        }
        // timer: deadlines the design sets: the settle after a start of a job with no history rows ends at a time (5.3.3),
        // and the controller's bounded re-read (5.3.8), armed once per window only while it is not in `fill` and a job
        // waits: no kernel event exists for falling pressure (psi.rst: a trigger fires when a stall rises over its
        // threshold, never when it falls), and memory freed outside drgnx says nothing
        for at in [
            self.link.settle_at(),
            self.link.window_at,
            self.link.reread_at(),
        ]
        .into_iter()
        .flatten()
        {
            wait = wait.min(Duration::from_millis(
                at.saturating_sub(super::control_link::ctl_ms()),
            ));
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
        // one trigger for each signal of the controller's targets, as early as the smallest hold target; the window is the
        // probe's (2 s)
        if let Err(e) = self
            .platform
            .arm_pressure(b, &self.control_watches(), Box::new(wake))
        {
            annall::eline!("sleipnir serve: no memory-pressure trigger: {e}");
        }
    }

    /// Arms the platform's source of presence: each change of the machine's sessions is an [`super::Event::Presence`].
    pub(super) fn arm_presence(
        &self,
        b: &saman::Blocking,
        wake: impl Fn(super::presence::Seen) -> bool + Send + 'static,
    ) {
        if let Err(e) = self.platform.arm_presence(b, Box::new(wake)) {
            annall::eline!("sleipnir serve: no source of presence: {e}");
        }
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

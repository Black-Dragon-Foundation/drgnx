//! The watchdog's rules, pure: [`Watch::look`] is given the time and the beats as read, and says what to do. It holds no
//! thread, no clock and no I/O, so every rule is tested by feeding it looks.
//!
//! - **A stall** is a beat that is `Busy` with no progress for its budget, or `Dead`. What it means depends on the beat's
//!   [`Health`]: a `Process` stall is the process episode below; a `Service` stall is an episode of its own per name
//!   (a dump, a warning, a notice, [`Act::Degraded`], and [`Act::Recovered`] when it moves again), holds no ping, counts no
//!   hang and never forces an end; a `Shown` beat is shown in `status` and changes nothing here. When both kinds stall,
//!   the process episode owns the one dump.
//! - **One process stall, one dump, one warning, one notice.** The first look that finds a `Process` beat stalled starts an
//!   *episode*; it ends at the first look that finds none. Another beat that stalls inside the episode adds nothing.
//! - **The systemd ping** goes every `ping_every` while no `Process` beat is stalled. In an episode it is held
//!   ([`Act::HoldPing`], once), and the hang is counted ([`Act::CountHang`]); when the episode ends the count is taken back
//!   ([`Act::UncountHang`]) and the ping goes at once. At the hang limit the ping goes on in a stall: the hub only dumps
//!   and reports, so a hub that hangs at each start does not loop under its service manager.
//! - **A pause of the whole process** (a suspended laptop, a stopped container) shows as a long gap between two looks.
//!   Every beat is then judged from this look on: nothing is a stall because of time the process did not run.
//!
//! Each beat's time without progress is counted here, from the looks, never from the beat's own clock: the age a beat
//! reports is only used the first time it is seen.

use saman::beat::{BeatNow, Health, State};
use serde_json::{Value, json};
use std::time::Duration;
use stofn::exit::Exit;
use stund::real::Instant;

/// A gap between two looks that is longer than this is a pause of the process, not of a beat.
pub(crate) const PAUSE: Duration = Duration::from_secs(5);

/// How long a stall lasts before a hub under launchd ends itself (systemd's own watchdog is 60 s too).
pub(crate) const HANG_LIMIT: Duration = Duration::from_secs(60);

/// The notice's key: one at a time, a condition.
pub(crate) const NOTICE_KEY: &str = "hub-stall";

/// What the control thread does after a look.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Act {
    /// Write a stacks dump.
    Dump,
    /// Log this warning.
    Warn(String),
    /// Tell the user (`front.broadcast("notice", …)`).
    Notice(Value),
    /// Send `WATCHDOG=1`.
    Ping,
    /// The pings stop: systemd restarts the hub when they do not come back.
    HoldPing,
    /// Add a line to the hang count.
    CountHang,
    /// Take the last line of the hang count back.
    UncountHang,
    /// End the process with EXIT now (the forced end): launchd has no watchdog, so a hub that stays stalled ends itself.
    ForcedEnd(Exit),
    /// The `Service` beat of this name stalled: it is `degraded` in `status` until it moves ([`Act::Recovered`]).
    Degraded(&'static str),
    /// The `Service` beat of this name moves again.
    Recovered(&'static str),
}

/// What the watch saw of one beat at its last look.
struct Track {
    name: &'static str,
    state: State,
    progress: u64,
    /// How long the beat has stood still, by the looks.
    still: Duration,
}

pub(crate) struct Watch {
    ping_every: Duration,
    at_limit: bool,
    /// launchd supervises the hub: it has no watchdog, so a stall that lasts [`HANG_LIMIT`] ends the hub.
    launchd: bool,
    /// The time of this episode's looks, from its first.
    episode_for: Duration,
    last_look: Option<Instant>,
    last_ping: Option<Instant>,
    tracks: Vec<Track>,
    episode: bool,
    held: bool,
    /// The `Service` names that stand still now: each has its own episode, apart from the process episode.
    services: Vec<&'static str>,
    /// `Service` beats whose owner ended while they stood still: `Recovered` at the next look.
    gone: Vec<&'static str>,
}

impl Watch {
    /// A watch that pings every PING_EVERY. AT_LIMIT: the hang count is full (see the module).
    pub(crate) fn new(ping_every: Duration, at_limit: bool) -> Watch {
        Watch {
            ping_every,
            at_limit,
            launchd: false,
            episode_for: Duration::ZERO,
            last_look: None,
            last_ping: None,
            tracks: Vec::new(),
            episode: false,
            held: false,
            services: Vec::new(),
            gone: Vec::new(),
        }
    }

    /// This watch for a hub under launchd: a stall that lasts [`HANG_LIMIT`] says [`Act::ForcedEnd`] with a restart (once
    /// per episode, and never at the hang limit).
    pub(crate) fn launchd(mut self) -> Watch {
        self.launchd = true;
        self
    }

    /// The beat at index I ended (its owner is gone): the later beats move up, as in the caller's list.
    pub(crate) fn forget(&mut self, i: usize) {
        if i < self.tracks.len() {
            let t = self.tracks.remove(i);
            if self.services.contains(&t.name) && !self.tracks.iter().any(|o| o.name == t.name) {
                self.gone.push(t.name);
            }
        }
    }

    /// Whether a stall is going on now.
    pub(crate) fn stalled(&self) -> bool {
        self.episode
    }

    /// The beats as the last look judged them, by index: whether each is stalled now.
    pub(crate) fn is_stalled(&self, i: usize, b: &BeatNow) -> bool {
        match b.state {
            State::Dead => true,
            // a commit that takes as long as the disk takes: its age is reported, never judged (see `State::Slow`)
            State::Idle | State::Slow => false,
            State::Busy => self.tracks.get(i).is_some_and(|t| t.still > b.budget),
        }
    }

    /// The look at NOW of BEATS (in the order they were first seen: a beat is only ever added at the end).
    pub(crate) fn look(&mut self, now: Instant, beats: &[BeatNow]) -> Vec<Act> {
        let gap = self
            .last_look
            .is_some_and(|l| now.saturating_duration_since(l) > PAUSE);
        let step = self
            .last_look
            .map_or(Duration::ZERO, |l| now.saturating_duration_since(l));
        self.last_look = Some(now);
        for (i, b) in beats.iter().enumerate() {
            match self.tracks.get_mut(i) {
                None => self.tracks.push(Track {
                    name: b.name,
                    state: b.state,
                    progress: b.progress,
                    still: if b.state == State::Busy {
                        b.age
                    } else {
                        Duration::ZERO
                    },
                }),
                Some(t) => {
                    if gap || t.progress != b.progress || t.state != b.state {
                        t.still = Duration::ZERO;
                    } else if b.state == State::Busy {
                        t.still += step;
                    }
                    t.state = b.state;
                    t.progress = b.progress;
                }
            }
        }
        if gap {
            // the process was not running: nothing is judged on this look, and the ping starts again
            self.last_ping = None;
            return Vec::new();
        }
        let stalled: Vec<&BeatNow> = beats
            .iter()
            .enumerate()
            .filter(|(i, b)| b.health == Health::Process && self.is_stalled(*i, b))
            .map(|(_, b)| b)
            .collect();
        let mut acts = Vec::new();
        if !stalled.is_empty() {
            if !self.episode {
                self.episode = true;
                acts.push(Act::Dump);
                let what = describe(&stalled);
                acts.push(Act::Warn(format!("the hub stalled: {what}")));
                acts.push(Act::Notice(notice(&what)));
                if !self.at_limit {
                    acts.push(Act::HoldPing);
                    acts.push(Act::CountHang);
                    self.held = true;
                }
                self.episode_for = Duration::ZERO;
            } else {
                let before = self.episode_for;
                self.episode_for += step;
                // once, at the look that crosses the limit
                if self.launchd
                    && !self.at_limit
                    && before < HANG_LIMIT
                    && self.episode_for >= HANG_LIMIT
                {
                    acts.push(Act::ForcedEnd(Exit::Restart));
                }
            }
        } else if self.episode {
            self.episode = false;
            self.episode_for = Duration::ZERO;
            if self.held {
                self.held = false;
                acts.push(Act::UncountHang);
            }
            // the ping goes on at once
            self.last_ping = None;
        }
        self.look_services(beats, &mut acts);
        if !self.held && self.ping_due(now) {
            self.last_ping = Some(now);
            acts.push(Act::Ping);
        }
        acts
    }

    /// The `Service` episodes, one per name: a service that starts to stand still gets a warning, a notice and `Degraded`
    /// (and the one dump, unless a dump was made at this look or the process episode already has it); one that moves again,
    /// or whose owner ended, gets `Recovered`. They hold no ping, count no hang and never force an end.
    fn look_services(&mut self, beats: &[BeatNow], acts: &mut Vec<Act>) {
        let mut dumped = self.episode || acts.contains(&Act::Dump);
        let mut stalled: Vec<&BeatNow> = Vec::new();
        for (i, b) in beats.iter().enumerate() {
            if b.health == Health::Service
                && self.is_stalled(i, b)
                && !stalled.iter().any(|s| s.name == b.name)
            {
                stalled.push(b);
            }
        }
        for b in &stalled {
            if self.services.contains(&b.name) {
                continue;
            }
            self.services.push(b.name);
            if !dumped {
                dumped = true;
                acts.push(Act::Dump);
            }
            let what = describe(&[*b]);
            acts.push(Act::Warn(format!(
                "{} is degraded: {what}; the hub goes on",
                b.name
            )));
            acts.push(Act::Notice(service_notice(b.name, &what)));
            acts.push(Act::Degraded(b.name));
        }
        let gone = std::mem::take(&mut self.gone);
        let mut recovered: Vec<&'static str> = self
            .services
            .iter()
            .copied()
            .filter(|n| gone.contains(n) || !stalled.iter().any(|s| s.name == *n))
            .collect();
        recovered.dedup();
        self.services.retain(|n| !recovered.contains(n));
        acts.extend(recovered.into_iter().map(Act::Recovered));
    }

    fn ping_due(&self, now: Instant) -> bool {
        self.last_ping
            .is_none_or(|p| now.saturating_duration_since(p) >= self.ping_every)
    }
}

/// The stalled beats, one phrase for the log and the notice.
fn describe(stalled: &[&BeatNow]) -> String {
    stalled
        .iter()
        .map(|b| match b.state {
            State::Dead => format!("{} is dead (its thread panicked)", b.name),
            _ => format!(
                "{} stands still in `{}` past its {} ms",
                b.name,
                b.label,
                b.budget.as_millis()
            ),
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// The notice of a `Service` stall: its own key per name, so each service has one notice.
fn service_notice(name: &str, what: &str) -> Value {
    json!({
        "source": "hub",
        "level": "warning",
        "key": format!("{NOTICE_KEY}:{name}"),
        "life": "condition",
        "text": format!("{name} is degraded ({what}); the hub goes on, and a stacks dump was written to the hub's log folder"),
    })
}

fn notice(what: &str) -> Value {
    json!({
        "source": "hub",
        "level": "error",
        "key": NOTICE_KEY,
        "life": "condition",
        "text": format!("the hub stalled ({what}); a stacks dump was written to the hub's log folder"),
    })
}

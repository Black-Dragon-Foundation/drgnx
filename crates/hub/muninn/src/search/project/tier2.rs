//! Tier 2's one input type and its pure function (Hrafn B3, design `2026-12-16-hrafn-project-split.md` sections 3 and 4).
//!
//! [`Facts`] is every input of tier 2's state, each with its one owner; [`decide`] is the pure function that says what
//! stops tier 2 now, what holds its local sources, and the earliest deadline that a fact itself carries. [`Core`] is the
//! little state that is not a fact (how many passes failed, how long a hold has lasted): the one place where a clock for
//! a wait that has no event is chosen, and the only place that says how long it is. A wait ends on the events that can
//! change its result; a clock stays only where no such event exists, as one one-shot with its reason.

use super::pressure;
use super::{Fault, Tier2, Wait};
use crate::search::manage::{UserSet, UserState};
use std::time::Duration;
use stund::Instant;

/// The backoff of a wait that has no event: the first wait, doubling for each failure, up to the cap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Backoff {
    pub first: Duration,
    pub cap: Duration,
}

impl Backoff {
    /// The wait after the FAILURES-th failure in a row (1 is the first).
    pub fn after(&self, failures: u32) -> Duration {
        let doublings = failures.saturating_sub(1).min(31);
        self.first
            .checked_mul(1 << doublings)
            .map_or(self.cap, |d| d.min(self.cap))
    }
}

/// A remote source whose probe failed: a server that starts sends no event.
pub const PROBE_BACKOFF: Backoff = Backoff {
    first: Duration::from_secs(30),
    cap: Duration::from_secs(600),
};
/// A transient IO error of a store or a cache: nothing says that it has passed.
pub const RETRY_BACKOFF: Backoff = Backoff {
    first: Duration::from_secs(30),
    cap: Duration::from_secs(600),
};
/// Free space that another program frees: the kernel sends no event for free blocks.
pub const FLOOR_BACKOFF: Backoff = Backoff {
    first: Duration::from_secs(10),
    cap: Duration::from_secs(300),
};
/// The battery of a host that has no power event.
pub const UNWATCHED_POWER: Duration = Duration::from_secs(60);
/// The load average has no event, and a PSI trigger is none for its end: the kernel tells a poller when the stall went
/// above the trigger's threshold (with 20 ms in a 2 s window, three wakes in 6 s of load), never when it fell below.
pub const LOAD_RECHECK: Duration = Duration::from_secs(30);

/// The host's three facts, read when a host event or a wake asks for them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Host {
    pub on_battery: bool,
    pub busy: bool,
    pub below_floor: bool,
}

/// Every input of tier 2's state.
#[derive(Clone, Debug)]
pub struct Facts {
    pub user: UserSet,
    /// The user bypasses a problem of the deny-list: no new vectors until the file is right.
    pub deny_bypassed: bool,
    /// The typing hold's end, while one runs.
    pub typing_until: Option<Instant>,
    /// An edit's dirty set waits: tier 2 goes on past typing and the hold of the local sources.
    pub fresh: bool,
    pub host: Host,
    /// `search.battery-engine`: the local sources run on battery.
    pub battery_engine: bool,
    /// The disks of the stores the pass writes to, each once.
    pub disks: Vec<pressure::Disk>,
}

/// What the facts say at one instant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    /// What stops every source: a pass does not run while it is some.
    pub block: Option<Wait>,
    /// What holds the local sources only (the battery, then the load): remote sources go on.
    pub hold: Option<Wait>,
    /// The earliest deadline that the facts themselves carry (the typing hold's end, a reading's going stale).
    pub wake_at: Option<Instant>,
}

/// The state the facts ask for at NOW. The order of the blocks is the order of the reasons: the user's pause or stop,
/// typing (unless there is a dirty set), the disk floor, a store whose disk is slow. The battery and then the load hold
/// the local sources, and not for `index now`.
pub fn decide(f: &Facts, now: Instant) -> Decision {
    let overriding = f.user.now;
    let block = |wait: Wait, wake_at: Option<Instant>| Decision {
        block: Some(wait),
        hold: None,
        wake_at,
    };
    // the user's pause first: no automatic reason lifts it, only `resume`
    if f.user.state != UserState::On {
        return block(Wait::User, None);
    }
    // even for `index now`; the project is opened again when the bypass ends, so the wait needs no event of its own
    if f.deny_bypassed {
        return block(Wait::DenyList, None);
    }
    // typing holds the backlog only: an edit's dirty set goes on
    if let Some(until) = f.typing_until
        && until > now
        && !f.fresh
    {
        return block(Wait::Typing, Some(until));
    }
    // the disk floor holds every source, even for `index now`: tier 2 writes vectors
    if f.host.below_floor {
        return block(Wait::DiskFloor, None);
    }
    // a slow disk holds every source; the reading goes stale at the time urdr names
    if let Some((slow, stale)) = pressure::held(&f.disks, overriding, now) {
        return block(Wait::StoreSlow(slow), stale);
    }
    // the battery, then the load: they hold the local sources only, and not for `index now`
    let hold = if overriding {
        None
    } else if !f.battery_engine && f.host.on_battery {
        Some(Wait::Battery)
    } else if f.host.busy {
        Some(Wait::Load)
    } else {
        None
    };
    Decision {
        block: None,
        hold,
        wake_at: None,
    }
}

/// What the end of a pass is judged by, besides the pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SettleIn {
    /// No chain formed: no source answered its probe.
    pub slots_empty: bool,
    /// When a down source is asked again (an `embed` failure's own backoff).
    pub chain_due: Option<Duration>,
    /// When a remote source whose probe failed is asked again ([`PROBE_BACKOFF`]).
    pub probe_due: Option<Duration>,
}

/// The state tier 2 rests in after a pass, and the one clock it arms (none: it waits on events only).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settled {
    pub state: Tier2,
    pub due: Option<Duration>,
}

/// What is not a fact: the counts that the backoffs of the waits without an event run on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Core {
    /// Passes that failed in a row.
    failures: u32,
    /// Looks at the disk floor that found it still below.
    floor_waits: u32,
}

impl Core {
    pub fn new() -> Core {
        Core::default()
    }

    /// A restart keeps nothing of this: a failure is tried again at once.
    pub fn restart(&mut self) {
        *self = Core::default();
    }

    /// Passes that failed in a row.
    pub fn failures(&self) -> u32 {
        self.failures
    }

    /// The instant a wait must look again by, for the decision D at NOW: the facts' own deadline, and the clock of
    /// each hold that has no event. WATCHED: the host sends power events. None: the wait ends on events only.
    pub fn wake_at(&mut self, now: Instant, d: &Decision, watched: bool) -> Option<Instant> {
        let mut clock = d.wake_at;
        let mut arm = |after: Duration| {
            let at = now + after;
            clock = Some(clock.map_or(at, |c| c.min(at)));
        };
        if d.block == Some(Wait::DiskFloor) {
            self.floor_waits = self.floor_waits.saturating_add(1);
            // timer: the kernel sends no event when another program frees disk space
            arm(FLOOR_BACKOFF.after(self.floor_waits));
        } else {
            self.floor_waits = 0;
        }
        match d.hold {
            // timer: a host with no power event cannot say that the charger came
            Some(Wait::Battery) if !watched => arm(UNWATCHED_POWER),
            // timer: the load average has no event, and a PSI trigger tells of a rise only, never of the fall
            Some(Wait::Load) => arm(LOAD_RECHECK),
            _ => {}
        }
        clock
    }

    /// The state after a pass that ended as PASS (the state the loop left), and the one clock it arms.
    pub fn settle(&mut self, now: Instant, pass: &Tier2, input: &SettleIn) -> Settled {
        if let Tier2::Failed { reason, .. } = pass {
            self.failures = self.failures.saturating_add(1);
            let due = match reason {
                // every source is down: a remote one has its own backoff, a local one is woken by its events
                Fault::Down(_) => input.chain_due,
                // the holder's release wakes tier 2 (`Inner::watch_writer`): no clock
                Fault::CacheHeld(_) => None,
                // timer: a transient IO error of a store or a cache sends no event that says it has passed
                Fault::Store(_) | Fault::Cache(_) => Some(RETRY_BACKOFF.after(self.failures)),
            };
            return Settled {
                state: Tier2::Failed {
                    reason: reason.clone(),
                    retry_at: due.map(|d| now + d),
                },
                due,
            };
        }
        self.failures = 0;
        if input.slots_empty {
            Settled {
                state: Tier2::Waiting(Wait::NoSource(None)),
                due: input.probe_due,
            }
        } else {
            Settled {
                state: Tier2::Idle,
                due: input.chain_due,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (D). Facts in, decisions out; the model test feeds random events with the clock moved by the
    //! test, and checks the four properties of `AGENTS.md` ("State: one owner, one writer").
    use super::*;
    use crate::search::manage::UserState;
    use urdr::pressure::{Pressure, PressureWhy, Reading};

    fn at(s: u64) -> Instant {
        Instant::ORIGIN + Duration::from_secs(s)
    }

    fn on() -> UserSet {
        UserSet {
            state: UserState::On,
            now: false,
        }
    }

    fn clear() -> Facts {
        Facts {
            user: on(),
            deny_bypassed: false,
            typing_until: None,
            fresh: false,
            host: Host::default(),
            battery_engine: false,
            disks: Vec::new(),
        }
    }

    /// The disk of the vectors, which a store of it holds at P.
    fn disk(p: Pressure, seen: Instant) -> pressure::Disk {
        pressure::Disk {
            reading: Reading {
                pressure: p,
                seen_at: Some(seen),
                settle_at: None,
            },
            held_by: Some("vectors/x.db".into()),
        }
    }

    fn why() -> PressureWhy {
        PressureWhy::CommitSlow { ms: 400 }
    }

    /// What [`disk`] holds tier 2 with.
    fn slow() -> Wait {
        Wait::StoreSlow(pressure::Slow {
            why: why(),
            held_by: Some("vectors/x.db".into()),
        })
    }

    fn elevated(seen: Instant) -> pressure::Disk {
        disk(
            Pressure::Elevated {
                since: seen,
                why: why(),
            },
            seen,
        )
    }

    fn saturated(seen: Instant) -> pressure::Disk {
        disk(
            Pressure::Saturated {
                since: seen,
                why: why(),
            },
            seen,
        )
    }

    #[test]
    fn the_user_blocks_first_and_a_stop_arms_no_clock() {
        let _clock = stund::Manual::default();
        let mut f = clear();
        f.typing_until = Some(at(3));
        f.host.below_floor = true;
        f.disks = vec![saturated(at(0))];
        for state in [UserState::Paused, UserState::Stopped] {
            f.user = UserSet { state, now: true };
            let d = decide(&f, at(0));
            assert_eq!(d.block, Some(Wait::User), "{state:?}");
            assert_eq!(d.wake_at, None, "the user's wait has no clock: {state:?}");
        }
    }

    #[test]
    fn typing_blocks_unless_an_edit_waits_and_names_its_deadline() {
        let _clock = stund::Manual::default();
        let mut f = clear();
        f.typing_until = Some(at(3));
        let d = decide(&f, at(1));
        assert_eq!(d.block, Some(Wait::Typing));
        assert_eq!(d.wake_at, Some(at(3)));
        f.fresh = true;
        assert_eq!(decide(&f, at(1)).block, None, "an edit goes on past typing");
        f.fresh = false;
        assert_eq!(decide(&f, at(3)).block, None, "the deadline ended the hold");
    }

    #[test]
    fn a_bypass_of_the_deny_list_blocks_even_index_now_and_fresh_edits() {
        let mut f = clear();
        f.user.now = true;
        f.fresh = true;
        f.deny_bypassed = true;
        let d = decide(&f, at(0));
        assert_eq!((d.block, d.wake_at), (Some(Wait::DenyList), None));
        f.user.state = UserState::Paused;
        assert_eq!(
            decide(&f, at(0)).block,
            Some(Wait::User),
            "the user's own word is first"
        );
    }

    #[test]
    fn the_floor_blocks_even_index_now_and_the_pressure_by_its_rule() {
        let _clock = stund::Manual::default();
        let mut f = clear();
        f.user = UserSet {
            state: UserState::On,
            now: true,
        };
        f.host.below_floor = true;
        assert_eq!(decide(&f, at(0)).block, Some(Wait::DiskFloor));
        f.host.below_floor = false;
        f.disks = vec![elevated(at(0))];
        assert_eq!(
            decide(&f, at(1)).block,
            None,
            "index now goes through elevated"
        );
        f.disks = vec![saturated(at(0))];
        let d = decide(&f, at(1));
        assert_eq!(d.block, Some(slow()));
        assert_eq!(
            d.wake_at,
            Some(at(0) + urdr::pressure::STALE),
            "the reading goes stale: urdr's one named deadline"
        );
        f.user.now = false;
        f.disks = vec![elevated(at(0))];
        assert_eq!(decide(&f, at(1)).block, Some(slow()));
        assert_eq!(
            decide(&f, at(0) + urdr::pressure::STALE).block,
            None,
            "a stale reading holds nothing"
        );
    }

    #[test]
    fn the_battery_then_the_load_hold_the_local_sources_and_not_index_now() {
        let _clock = stund::Manual::default();
        let mut f = clear();
        f.host.on_battery = true;
        f.host.busy = true;
        let d = decide(&f, at(0));
        assert_eq!((d.block, d.hold), (None, Some(Wait::Battery)));
        f.battery_engine = true;
        assert_eq!(decide(&f, at(0)).hold, Some(Wait::Load));
        f.host.busy = false;
        assert_eq!(decide(&f, at(0)).hold, None);
        f.battery_engine = false;
        f.host.busy = true;
        f.user.now = true;
        assert_eq!(decide(&f, at(0)).hold, None, "index now overrides both");
    }

    #[test]
    fn a_backoff_doubles_to_its_cap_and_never_waits_less_than_its_first() {
        let b = Backoff {
            first: Duration::from_secs(30),
            cap: Duration::from_secs(600),
        };
        let waits: Vec<u64> = (1..=7).map(|n| b.after(n).as_secs()).collect();
        assert_eq!(waits, [30, 60, 120, 240, 480, 600, 600]);
        assert_eq!(b.after(0), Duration::from_secs(30), "no failure: the first");
        assert_eq!(b.after(u32::MAX), Duration::from_secs(600), "no overflow");
    }

    #[test]
    fn an_io_failure_arms_one_doubling_clock_and_a_pass_that_ends_well_resets_it() {
        let _clock = stund::Manual::default();
        let mut c = Core::new();
        let io = Tier2::failed(Fault::Store("disk".into()));
        let none = SettleIn::default();
        let first = c.settle(at(0), &io, &none);
        assert_eq!(first.due, Some(Duration::from_secs(30)));
        assert_eq!(
            first.state,
            Tier2::Failed {
                reason: Fault::Store("disk".into()),
                retry_at: Some(at(30))
            }
        );
        let second = c.settle(at(30), &io, &none);
        assert_eq!(second.due, Some(Duration::from_secs(60)));
        assert_eq!(c.failures(), 2);
        let ok = c.settle(at(90), &Tier2::Running, &none);
        assert_eq!((ok.state, ok.due), (Tier2::Idle, None));
        assert_eq!(c.failures(), 0);
        assert_eq!(
            c.settle(at(91), &io, &none).due,
            Some(Duration::from_secs(30)),
            "the count began again"
        );
    }

    #[test]
    fn a_down_failure_waits_for_the_sources_due_and_with_none_for_events() {
        let _clock = stund::Manual::default();
        let mut c = Core::new();
        let down = Tier2::failed(Fault::Down("refused".into()));
        let due = SettleIn {
            chain_due: Some(Duration::from_secs(45)),
            ..SettleIn::default()
        };
        let s = c.settle(at(0), &down, &due);
        assert_eq!(s.due, Some(Duration::from_secs(45)));
        let s = c.settle(at(0), &down, &SettleIn::default());
        assert_eq!(s.due, None, "no source has a clock: events end it");
        assert_eq!(
            s.state,
            Tier2::Failed {
                reason: Fault::Down("refused".into()),
                retry_at: None
            }
        );
    }

    #[test]
    fn no_chain_waits_on_events_unless_a_remote_probe_has_a_backoff() {
        let _clock = stund::Manual::default();
        let mut c = Core::new();
        let empty = SettleIn {
            slots_empty: true,
            ..SettleIn::default()
        };
        let s = c.settle(at(0), &Tier2::Running, &empty);
        assert_eq!(s.state, Tier2::Waiting(Wait::NoSource(None)));
        assert_eq!(s.due, None, "the engine and the installs send events");
        let remote = SettleIn {
            probe_due: Some(Duration::from_secs(30)),
            ..empty
        };
        assert_eq!(
            c.settle(at(0), &Tier2::Running, &remote).due,
            Some(Duration::from_secs(30))
        );
    }

    #[test]
    fn the_holds_without_an_event_arm_one_clock_and_the_ones_with_an_event_none() {
        let _clock = stund::Manual::default();
        let mut c = Core::new();
        let mut f = clear();
        let idle = decide(&f, at(0));
        assert_eq!(c.wake_at(at(0), &idle, true), None, "idle arms nothing");
        assert_eq!(c.wake_at(at(0), &idle, false), None);
        f.host.on_battery = true;
        let battery = decide(&f, at(0));
        assert_eq!(
            c.wake_at(at(0), &battery, true),
            None,
            "a power event ends it"
        );
        assert_eq!(
            c.wake_at(at(0), &battery, false),
            Some(at(0) + UNWATCHED_POWER)
        );
        f.host.busy = true;
        f.battery_engine = true;
        let load = decide(&f, at(0));
        assert_eq!(c.wake_at(at(0), &load, true), Some(at(0) + LOAD_RECHECK));
        f.host.busy = false;
        f.host.below_floor = true;
        let floor = decide(&f, at(0));
        assert_eq!(c.wake_at(at(0), &floor, true), Some(at(10)));
        assert_eq!(
            c.wake_at(at(10), &floor, true),
            Some(at(10) + Duration::from_secs(20))
        );
        f.host.below_floor = false;
        let clear_again = decide(&f, at(40));
        assert_eq!(c.wake_at(at(40), &clear_again, true), None);
        assert_eq!(
            c.wake_at(at(40), &floor, true),
            Some(at(50)),
            "the floor's count began again"
        );
    }

    /// A deterministic generator (the test needs no library for it).
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn pick(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    /// The first reason of a fact set, by the order the design fixes.
    fn first_block(f: &Facts, now: Instant) -> Option<&'static str> {
        if f.user.state != UserState::On {
            Some("user")
        } else if f.deny_bypassed {
            Some("deny")
        } else if f.typing_until.is_some_and(|t| t > now) && !f.fresh {
            Some("typing")
        } else if f.host.below_floor {
            Some("floor")
        } else {
            None
        }
    }

    /// Random events on the facts and the passes, with the clock moved to the next deadline: the four properties hold at
    /// every step.
    #[test]
    fn random_events_keep_the_four_properties() {
        let _clock = stund::Manual::default();
        for seed in 1..=200u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let mut f = clear();
            let mut core = Core::new();
            let mut now = at(0);
            let watched = seed % 2 == 0;
            for _ in 0..60 {
                match rng.pick(16) {
                    0 => f.user.state = UserState::Paused,
                    1 => f.user.state = UserState::On,
                    2 => f.user.state = UserState::Stopped,
                    3 => f.user.now = !f.user.now,
                    4 => f.typing_until = Some(now + Duration::from_secs(3)),
                    5 => f.fresh = !f.fresh,
                    6 => f.host.below_floor = !f.host.below_floor,
                    7 => f.host.on_battery = !f.host.on_battery,
                    8 => f.host.busy = !f.host.busy,
                    9 => f.battery_engine = !f.battery_engine,
                    10 => {
                        f.disks = match rng.pick(3) {
                            0 => Vec::new(),
                            1 => vec![elevated(now)],
                            _ => vec![saturated(now)],
                        }
                    }
                    11 => {
                        let failed = Tier2::failed(Fault::Store("io".into()));
                        let s = core.settle(now, &failed, &SettleIn::default());
                        assert!(s.due.is_some(), "an IO failure has its clock (seed {seed})");
                    }
                    12 => {
                        let s = core.settle(now, &Tier2::Running, &SettleIn::default());
                        assert_eq!(
                            s.due, None,
                            "a pass that ended well arms none (seed {seed})"
                        );
                        assert_eq!(core.failures(), 0, "seed {seed}");
                    }
                    13 => {
                        core.restart();
                        let again = core.clone();
                        core.restart();
                        assert_eq!(core, again, "a restart twice is a restart once");
                        assert_eq!(core, Core::new(), "a restart keeps nothing (seed {seed})");
                    }
                    14 => f.deny_bypassed = !f.deny_bypassed,
                    _ => {
                        let d = decide(&f, now);
                        let w = core.wake_at(now, &d, watched);
                        now = w.map_or(now + Duration::from_secs(1), |w| w.max(now));
                    }
                }
                let d = decide(&f, now);
                // 1. every block has a reason, in the order of the design
                match first_block(&f, now) {
                    Some("user") => assert_eq!(d.block, Some(Wait::User), "seed {seed}"),
                    Some("deny") => assert_eq!(d.block, Some(Wait::DenyList), "seed {seed}"),
                    Some("typing") => assert_eq!(d.block, Some(Wait::Typing), "seed {seed}"),
                    Some("floor") => assert_eq!(d.block, Some(Wait::DiskFloor), "seed {seed}"),
                    _ => {}
                }
                if f.user.now {
                    assert_eq!(d.hold, None, "index now overrides the holds (seed {seed})");
                }
                // 2. a wait that is not the user's ends: by a clock or by an event (an event has no clock here)
                let mut probe = core.clone();
                let w = probe.wake_at(now, &d, watched);
                match &d.block {
                    Some(Wait::Typing) | Some(Wait::StoreSlow(_)) => {
                        assert!(w.is_some(), "a bounded wait has its deadline (seed {seed})")
                    }
                    Some(Wait::DiskFloor) => assert!(w.is_some(), "seed {seed}"),
                    _ => {}
                }
                // 3. a stop is the user's wait with no clock, whatever else holds
                if f.user.state == UserState::Stopped {
                    assert_eq!(
                        (d.block.clone(), w),
                        (Some(Wait::User), None),
                        "seed {seed}"
                    );
                }
                // the idle rule: nothing blocks and nothing holds, so nothing is armed
                if d.block.is_none() && d.hold.is_none() {
                    assert_eq!(w, None, "an idle project arms no clock (seed {seed})");
                    assert_eq!(d.wake_at, None, "seed {seed}");
                }
                // 4. restart is idempotent: the decision is of the facts alone
                assert_eq!(decide(&f, now), d, "seed {seed}");
            }
            // everything reaches an end: with every hold lifted tier 2 may run, with no clock
            f.user = on();
            f.deny_bypassed = false;
            f.typing_until = None;
            f.host = Host::default();
            f.disks = Vec::new();
            let d = decide(&f, now);
            assert_eq!(
                (d.block, d.hold, d.wake_at),
                (None, None, None),
                "seed {seed}"
            );
        }
    }
}

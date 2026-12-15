//! Properties of the runner's reservations ([D] pure, proptest): random sequences of admissions, launches, ends, link
//! loss, runner restarts and hub restarts, with the hub's frames in any order. The code is `forseti::resv`: the same
//! `step`, `held_mib`, `sweep` and `RoomView` the runner and the hub use.

use forseti::resv::{
    BadStep, Event, HeldRow, Phase, Release, Resv, RoomView, Version, epoch, held_mib,
    room_changed, sweep,
};
use proptest::prelude::*;

const CAP: i64 = 10_000;

#[derive(Clone, Debug)]
enum Op {
    Admit(u64),
    Launch(usize),
    Done(usize),
    End(usize, u8),
    LinkLost,
    RunnerRestart(u8),
    HubRestart,
    Room,
    Stale(usize),
    Hello,
    Named(u8),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        4 => (1u64..6_000).prop_map(Op::Admit),
        3 => (0usize..8).prop_map(Op::Launch),
        3 => (0usize..8).prop_map(Op::Done),
        2 => (0usize..8, 0u8..3).prop_map(|(i, w)| Op::End(i, w)),
        1 => Just(Op::LinkLost),
        1 => any::<u8>().prop_map(Op::RunnerRestart),
        1 => Just(Op::HubRestart),
        3 => Just(Op::Room),
        2 => (0usize..16).prop_map(Op::Stale),
        1 => Just(Op::Hello),
        2 => any::<u8>().prop_map(Op::Named),
    ]
}

/// The runner (its reservations, its version) and the hub (its view, whether the hub's list of attempts was heard).
struct Sim {
    rs: Vec<Resv>,
    version: Version,
    last_epoch: u64,
    now: u64,
    next: u32,
    sent: Vec<RoomView>,
    hub: RoomView,
    named_seen: bool,
    hub_dropped: usize,
}

impl Sim {
    fn new() -> Sim {
        let e = epoch(1_000, 0);
        Sim {
            rs: vec![],
            version: Version::first(e),
            last_epoch: e,
            now: 1_000,
            next: 0,
            sent: vec![],
            hub: RoomView::default(),
            named_seen: true,
            hub_dropped: 0,
        }
    }

    fn free(&self) -> i64 {
        CAP - i64::try_from(held_mib(&self.rs)).unwrap()
    }

    fn view(&self) -> RoomView {
        RoomView {
            version: self.version,
            free_mib: self.free(),
            stopped: false,
            held: self
                .rs
                .iter()
                .filter(|r| r.counts())
                .map(|r| HeldRow {
                    job: r.job.clone(),
                    reserve_mib: r.reserve_mib,
                })
                .collect(),
        }
    }

    /// A change of what the runner holds: its room has a new version, and is sent when it changed.
    fn changed(&mut self) {
        let v = self.view();
        if room_changed(
            self.sent.last().unwrap_or(&RoomView::default()),
            v.free_mib,
            v.stopped,
            &v.held,
            1,
        ) {
            self.version = self.version.next();
            let v = self.view();
            self.sent.push(v);
        }
    }

    fn pick(&self, i: usize, f: impl Fn(&Resv) -> bool) -> Option<usize> {
        let ix: Vec<usize> = (0..self.rs.len()).filter(|k| f(&self.rs[*k])).collect();
        (!ix.is_empty()).then(|| ix[i % ix.len()])
    }

    fn step(&mut self, i: usize, e: Event) -> Result<(), BadStep> {
        self.rs[i].step(e)
    }

    fn apply(&mut self, op: &Op) -> Result<(), String> {
        self.now += 1;
        match op {
            Op::Admit(need) => {
                // the runner admits only what fits what it holds: the one admitter
                if i64::try_from(*need).unwrap() <= self.free() {
                    self.next += 1;
                    self.rs.push(Resv::admitted(
                        &format!("j{}", self.next),
                        1,
                        *need,
                        *need,
                        self.now,
                    ));
                    self.changed();
                }
                if self.free() < 0 {
                    return Err(format!("held {} of {CAP}", held_mib(&self.rs)));
                }
            }
            Op::Launch(i) => {
                if let Some(k) = self.pick(*i, |r| matches!(r.phase, Phase::Admitted { .. })) {
                    self.step(k, Event::Launch { at: self.now })
                        .map_err(|e| e.to_string())?;
                }
            }
            Op::Done(i) => {
                if let Some(k) = self.pick(*i, |r| matches!(r.phase, Phase::Started { .. })) {
                    self.step(k, Event::Ended { at: self.now })
                        .map_err(|e| e.to_string())?;
                    self.changed();
                }
            }
            Op::End(i, w) => {
                let why = [Release::Finished, Release::Failed, Release::LaunchRefused]
                    [usize::from(*w) % 3];
                if let Some(k) = self.pick(*i, |r| !r.over()) {
                    self.step(k, Event::Release(why))
                        .map_err(|e| e.to_string())?;
                    self.changed();
                }
            }
            Op::LinkLost => {
                for k in 0..self.rs.len() {
                    if self.rs[k].counts() {
                        self.step(k, Event::Release(Release::LinkLost))
                            .map_err(|e| e.to_string())?;
                    }
                }
                self.changed();
            }
            Op::RunnerRestart(mask) => {
                let alive = |r: &Resv| r.job.bytes().last().is_some_and(|b| (b ^ mask) & 1 == 0);
                let bad = sweep(&mut self.rs, &alive);
                if !bad.is_empty() {
                    return Err(format!("the sweep took a bad step: {bad:?}"));
                }
                let once = self.rs.clone();
                if !sweep(&mut self.rs, &alive).is_empty() || self.rs != once {
                    return Err("the sweep is not the same twice".into());
                }
                // the new life has a later epoch, even when the clock went back
                let e = epoch(self.now.saturating_sub(500), self.last_epoch);
                if e <= self.last_epoch {
                    return Err("the epoch did not grow".into());
                }
                self.last_epoch = e;
                self.version = Version::first(e);
                let v = self.view();
                self.sent.push(v);
            }
            Op::HubRestart => {
                self.hub = RoomView::default();
                self.named_seen = false;
            }
            Op::Room => {
                if let Some(v) = self.sent.last().cloned() {
                    self.take(v)?;
                }
            }
            Op::Stale(i) => {
                if !self.sent.is_empty() {
                    let v = self.sent[i % self.sent.len()].clone();
                    self.take(v)?;
                }
            }
            Op::Hello => {
                // a hello and its room never end an attempt
                let before = self.rs.clone();
                if let Some(v) = self.sent.last().cloned() {
                    self.take(v)?;
                }
                if self.rs != before {
                    return Err("a hello changed a reservation".into());
                }
            }
            Op::Named(mask) => {
                // the hub's list: the attempts it names are the ones its mask keeps
                self.named_seen = true;
                for k in 0..self.rs.len() {
                    let named = (mask >> (k % 8)) & 1 == 1;
                    if self.rs[k].counts() && !named {
                        self.step(k, Event::Release(Release::HubDropped))
                            .map_err(|e| e.to_string())?;
                        self.hub_dropped += 1;
                    }
                }
                self.changed();
            }
        }
        // a hub that has not heard the list ends nothing
        if !self.named_seen && self.hub_dropped != self.dropped_in_rs() {
            return Err("an attempt was dropped before the hub's list was heard".into());
        }
        Ok(())
    }

    fn dropped_in_rs(&self) -> usize {
        self.rs
            .iter()
            .filter(|r| {
                r.phase
                    == Phase::Released {
                        why: Release::HubDropped,
                    }
            })
            .count()
    }

    /// The hub takes a room frame; its version never goes back, and what it offers fits what it took.
    fn take(&mut self, v: RoomView) -> Result<(), String> {
        let before = self.hub.version;
        self.hub.take(v);
        if self.hub.version < before {
            return Err("the hub took an older room".into());
        }
        for need in [1u64, 100, 5_000, 9_999] {
            if self.hub.offerable(need) && i64::try_from(need).unwrap() > self.hub.free_mib {
                return Err("an offer above the last room".into());
            }
        }
        Ok(())
    }
}

// Whatever the sequence, the runner holds no more than it has, no phase goes back, a sweep run twice is the sweep once,
// the hub never takes an older room (a runner that restarted has a later epoch), and a hello or a room never ends an
// attempt; after the sequence everything that is left can be drained to Released.
proptest! {
    #[test]
    fn the_reservations_stay_in_the_budget_and_reach_an_end(ops in proptest::collection::vec(op(), 1..60)) {
        let mut sim = Sim::new();
        for o in &ops {
            let done = sim.apply(o);
            prop_assert!(done.is_ok(), "{:?}: {:?}", o, done);
        }
        for k in 0..sim.rs.len() {
            if !sim.rs[k].over() {
                prop_assert!(sim.step(k, Event::Release(Release::Finished)).is_ok());
            }
        }
        prop_assert!(sim.rs.iter().all(Resv::over));
        prop_assert_eq!(held_mib(&sim.rs), 0);
    }
}

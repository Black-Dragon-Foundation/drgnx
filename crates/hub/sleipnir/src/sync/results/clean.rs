//! The parts that go: what the disk plan takes, what no record names, and what a restart finds.

use std::collections::BTreeSet;
use std::path::PathBuf;

use forseti::disk::plan as fplan;
use forseti::disk::state::ItemState;
use forseti::results::{Event, Name, State};

use super::{LOCK, WORK, dir_of, item_id, part_of, unmount_own};
use crate::sync::register::Register;

/// Before the disk plan removes the item ID: each result that has this part gives it up. Refused when a job needs one of them,
/// a build runs over it, or a process holds its lock (a job reads it, a join links its files): the results then keep it. The
/// lock is looked at in the step, as a join takes it in one. An item that is no part: nothing.
pub fn let_go(b: &saman::Blocking, reg: &mut Register, id: &str) -> villa::Result<()> {
    let Some(part) = part_of(id) else {
        return Ok(());
    };
    let lock = dir_of(reg.root(), &part).join(LOCK);
    reg.results_step(b, |s| {
        // a probe that fails is no proof that nothing reads it
        if eitri::claim::probe(b, &lock).map_or(true, |p| p == eitri::claim::Probe::Live) {
            return Err(villa::Error::refused("in use: its lock is held"));
        }
        let names: Vec<Name> = s.results().users(&part).map(|r| r.name.clone()).collect();
        names
            .into_iter()
            .try_for_each(|name| s.event(&Event::Evict { name }))
    })
}

/// What one [`sweep`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Swept {
    pub gone: usize,
    /// The parts that no record names and that a job still reads: the item and its lock file. The kernel says when the lock
    /// is free, and the next sweep takes the part.
    pub held: Vec<(String, PathBuf)>,
    /// A file error kept a folder: no event says that it is over.
    pub failed: bool,
}

/// Every part of REG's runner folder that no record names and no process holds, removed. A build that is on record as
/// running and that no process holds has ended, and its end could not be written: it is cut first.
pub fn sweep(b: &saman::Blocking, reg: &mut Register) -> Swept {
    let mut out = Swept::default();
    let live = alive(b, reg);
    let dead = reg
        .results()
        .records()
        .iter()
        .filter_map(|r| match &r.state {
            State::Making { own, .. } if !live.contains(&r.name) => {
                Some((r.name.clone(), own.clone()))
            }
            _ => None,
        });
    for (name, own) in dead.collect::<Vec<_>>() {
        let cut = reg.results_step(b, |s| {
            s.wrote(&item_id(&own.0));
            s.event(&Event::Cut { name: name.clone() })
        });
        if let Err(err) = cut {
            annall::eline!("the results of builds: the end of {name} is not on record: {err}");
            out.failed = true;
        }
    }
    for (id, state) in reg.states() {
        let Some(part) = part_of(&id).filter(|p| !reg.results().parts().contains(p)) else {
            continue;
        };
        // the guard removes it already
        if !matches!(state, ItemState::Kept { .. }) {
            continue;
        }
        let dir = dir_of(reg.root(), &part);
        if crate::sync::guard::claim_live(b, reg, &id) {
            out.held.push((id, dir.join(LOCK)));
            continue;
        }
        // a job that died before its unmount left the mount
        let work = dir.join(WORK);
        if eitri::fs::present(b, jord::linux::ownmount::point(&work)) {
            unmount_own(b, &work);
        }
        let evict = fplan::Evict {
            id: id.clone(),
            step: 0,
            why: fplan::Why::Ordered("no result has it".into()),
            score: None,
            rule: "parts".into(),
        };
        match crate::sync::guard::remove_one(b, reg, &id, &evict, &|_| Ok(())) {
            Ok(()) => out.gone += 1,
            Err(e) => {
                annall::eline!("the results of builds: {id} stays: {e}");
                out.failed = true;
            }
        }
    }
    out
}

/// The builds on record as running whose part a process holds: `serve`, or the job's `job-exec`.
fn alive(b: &saman::Blocking, reg: &Register) -> BTreeSet<Name> {
    let held = |own| {
        // a probe that fails is no proof that the job ended
        eitri::claim::probe(b, &dir_of(reg.root(), own).join(LOCK))
            .map_or(true, |p| p == eitri::claim::Probe::Live)
    };
    let records = reg.results().records().iter();
    records
        .filter(|r| matches!(&r.state, State::Making { own, .. } if held(own)))
        .map(|r| r.name.clone())
        .collect()
}

/// The runner starts on the machine whose boot id is BOOT: a build with no process is gone, and after another boot each
/// result with a part that was not known to be on the disk. What jobs wrote in is read again: one may have ended while no runner
/// was there to see it. Two times give the same as one.
pub fn restart(b: &saman::Blocking, reg: &mut Register, boot: &str) -> villa::Result<()> {
    let live = alive(b, reg);
    reg.results_step(b, |s| {
        s.interrupted(b);
        s.event(&Event::Restart {
            live,
            boot: boot.to_string(),
        })
    })
}

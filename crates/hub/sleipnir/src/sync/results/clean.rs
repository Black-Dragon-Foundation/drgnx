//! The parts that go: what the disk plan takes, what no record names, and what a restart finds.

use std::collections::BTreeSet;
use std::path::PathBuf;

use forseti::disk::plan as fplan;
use forseti::disk::state::{Event::Release, ItemState};
use forseti::results::{Event, Name, State};

use super::{LOCK, WORK, dir_of, part_of};
use crate::sync::outputs;
use crate::sync::register::{Change, Register, epoch_s};

/// Before the disk plan removes the item ID: each result that has this part gives it up. Refused when a job needs one of them
/// or a build runs over it. An item that is no part: nothing.
pub fn let_go(b: &saman::Blocking, reg: &mut Register, id: &str) -> villa::Result<()> {
    let Some(part) = part_of(id) else {
        return Ok(());
    };
    reg.results_step(b, |s| {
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
}

/// Every part of REG's runner folder that no record names and no process holds, removed. A build that is on record as
/// running and that no process holds has ended, and its end could not be written: it is cut first.
pub fn sweep(b: &saman::Blocking, reg: &mut Register) -> Swept {
    let mut out = Swept::default();
    let live = alive(b, reg);
    let dead = reg.results().records().iter().filter_map(|r| {
        let runs = matches!(r.state, State::Making { .. });
        (runs && !live.contains(&r.name)).then(|| Event::Cut {
            name: r.name.clone(),
        })
    });
    for e in dead.collect::<Vec<_>>() {
        if let Err(err) = reg.results_step(b, |s| s.event(&e)) {
            annall::eline!("the results of builds: {e:?} is not on record: {err}");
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
            crate::sync::outputs::stack::unmount_own(b, &work);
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
            Err(e) => annall::eline!("the results of builds: {id} stays: {e}"),
        }
    }
    out
}

/// Every folder of the output pool that this runner had before the results, removed: no job starts from one any more. One
/// that a process of an earlier `serve` still holds stays until that process ends. A second pass finds nothing.
pub fn empty_old_pool(b: &saman::Blocking, reg: &mut Register) -> Swept {
    let mut out = Swept::default();
    let old = reg.states().into_iter().map(|(id, _)| id);
    let old: Vec<String> = old
        .filter(|id| id.starts_with(outputs::ID_PREFIX))
        .collect();
    for id in old {
        let dir = outputs::folder_of(reg.root(), &id);
        // a job in a layer of the folder holds that layer's lock, any other job the folder's own
        let layers = reg
            .folder(&id)
            .map_or_else(Vec::new, |f| outputs::live_layers(b, reg.root(), &id, &f));
        let held = layers
            .first()
            .map(|l| outputs::layer_lock(&dir, l))
            .or_else(|| crate::sync::guard::claim_live(b, reg, &id).then(|| dir.join("hold")));
        if let Some(lock) = held {
            out.held.push((id, lock));
            continue;
        }
        // its job ended and its lock is free, but no end gives an old folder back now: the record says so here
        if matches!(reg.state(&id), Some(ItemState::Held { .. }))
            && let Err(e) = reg.transition(b, &id, Change::State(Release), epoch_s())
        {
            annall::eline!("the results of builds: the old folder {id} stays held: {e}");
            continue;
        }
        let evict = fplan::Evict {
            id: id.clone(),
            step: 0,
            why: fplan::Why::Ordered("the results of builds took its place".into()),
            score: None,
            rule: "outputs".into(),
        };
        match crate::sync::guard::remove_one(b, reg, &id, &evict, &|_| Ok(())) {
            Ok(()) => out.gone += 1,
            Err(e) => annall::eline!("the results of builds: the old folder {id} stays: {e}"),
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
/// result with a part that was not known to be on the disk. Two times give the same as one.
pub fn restart(b: &saman::Blocking, reg: &mut Register, boot: &str) -> villa::Result<()> {
    let live = alive(b, reg);
    reg.results_step(b, |s| {
        s.event(&Event::Restart {
            live,
            boot: boot.to_string(),
        })
    })
}

//! The output pool that a runner had before the results of builds: its folders go one time, after the update. No job starts
//! from one any more, but a job that an older `serve` started may still run in one.

use std::path::{Path, PathBuf};

use forseti::disk::plan as fplan;
use forseti::disk::state::{Event::Release, ItemState};

use super::{Swept, unmount_own};
use crate::sync::register::{Change, Register, epoch_s};

/// The register's ids of the old folders begin with this.
pub const ID_PREFIX: &str = "output:";

/// The runner's folder of the old pool.
const POOL: &str = "pool";
/// The folder of an old folder's layers: each job in a layer had one.
const LAYERS: &str = "layers";

/// The layers of the old folder DIR.
fn layers_of(b: &saman::Blocking, dir: &Path) -> Vec<PathBuf> {
    let entries = eitri::fs::read_dir(b, dir.join(LAYERS));
    entries.map_or_else(|_| vec![], |e| e.flatten().map(|e| e.path()).collect())
}

/// The lock file of the old folder DIR, or of one of its layers, that a process holds. A probe that fails is no proof that
/// nobody does.
pub fn old_folder_held(b: &saman::Blocking, dir: &Path) -> Option<PathBuf> {
    let own = ["hold", "seed"].map(|name| dir.join(name));
    let layers = layers_of(b, dir).into_iter().map(|l| l.join("lock"));
    own.into_iter()
        .chain(layers)
        .find(|lock| eitri::claim::probe(b, lock).map_or(true, |p| p == eitri::claim::Probe::Live))
}

/// Every folder of the old pool of REG's runner folder that no process holds, removed. One that a job of an earlier `serve`
/// still holds stays until that process ends. A second pass finds nothing.
pub fn empty_old_pool(b: &saman::Blocking, reg: &mut Register) -> Swept {
    let mut out = Swept::default();
    for (id, state) in reg.states() {
        let Some(rel) = id.strip_prefix(ID_PREFIX) else {
            continue;
        };
        // the guard removes it already
        if !matches!(
            state,
            ItemState::Making | ItemState::Held { .. } | ItemState::Kept { .. }
        ) {
            out.failed = true;
            continue;
        }
        let dir = reg.root().join(POOL).join(rel);
        if let Some(lock) = old_folder_held(b, &dir) {
            out.held.push((id, lock));
            continue;
        }
        // a job that died before its unmount left its mounts: its own, then the one under it
        for layer in layers_of(b, &dir) {
            unmount_own(b, &layer.join("work"));
            if eitri::fs::present(b, layer.join("lower")) {
                jord::linux::ownmount::unmount(b, &layer.join("lower"));
            }
        }
        // its job ended, and no end gives an old folder back now: the record says so here
        let evict = fplan::Evict {
            id: id.clone(),
            step: 0,
            why: fplan::Why::Ordered("the results of builds took its place".into()),
            score: None,
            rule: "outputs".into(),
        };
        let gone = match state {
            ItemState::Held { .. } => reg
                .transition(b, &id, Change::State(Release), epoch_s())
                .map(|_| ()),
            _ => Ok(()),
        }
        .map_err(|e| e.to_string())
        .and_then(|()| {
            crate::sync::guard::remove_one(b, reg, &id, &evict, &|_| Ok(()))
                .map_err(|e| e.to_string())
        });
        match gone {
            Ok(()) => out.gone += 1,
            Err(e) => {
                annall::eline!("the results of builds: the old folder {id} stays: {e}");
                out.failed = true;
            }
        }
    }
    let old = reg.states().iter().any(|(id, _)| id.starts_with(ID_PREFIX));
    if !old && eitri::fs::present(b, reg.root().join(POOL)) {
        // the locks and the empty folders of its partitions
        match crate::sync::guard::remove_beneath(b, reg.root(), Path::new(POOL)) {
            Ok(()) => {}
            Err(e) => {
                annall::eline!("the results of builds: what is left of the old pool stays: {e}");
                out.failed = true;
            }
        }
    }
    out
}

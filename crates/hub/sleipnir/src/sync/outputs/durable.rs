//! The reboot rule's host side (docs/develop/sleipnir.md, "Known durable"): which pool folders hold what no sync covered,
//! and the sync that covers them. It writes those folders' own files, never the whole file system: a `syncfs` also writes
//! every dirty page of the jobs that run, most of which a build replaces or drops later. A sync never runs on a merge's
//! path: the settle scheduler asks for it in a quiet band (`Action::Sync`). The stop runs none: a restart without a reboot
//! loses no page of the cache.

use std::path::{Path, PathBuf};

use forseti::disk::folder::{Event, Folder, LayerState, Op, Phase};

use super::layer::LAYERS;
use super::{ID_PREFIX, POOL};
use crate::artifact::blobs::flush_all;
use crate::artifact::store::{Entry, entries};
use crate::sync::register::Register;

/// Whether folder F keeps what no sync covered, and no job holds it: a lent folder is its job's, and a sync could not
/// cover what it still writes. A prune that runs removes files under the sync, and its end is a change of its own.
fn owed(f: &Folder) -> bool {
    !matches!(f.phase, Phase::Lent | Phase::Changing(Op::Prune)) && !f.known_durable()
}

/// The pool folders that no job holds and that keep what no sync covered (`Folder::known_durable` is false).
pub fn undurable(reg: &Register) -> Vec<String> {
    reg.states()
        .into_iter()
        .map(|(id, _)| id)
        .filter(|id| reg.folder(id).as_ref().is_some_and(owed))
        .collect()
}

/// What one sync did ([`sync_durable`]).
#[derive(Debug, Default)]
pub struct Synced {
    /// The folders that are known durable now.
    pub covered: Vec<String>,
    /// How long it took, seconds.
    pub secs: f64,
}

/// What a sync writes of one folder, as its record said before the sync began.
struct Look {
    id: String,
    changes: u64,
    /// The folder's own files are not covered.
    data: bool,
    /// Its closed layers, and of these the good ones that no sync covered.
    closed: Vec<String>,
    layers: Vec<String>,
}

impl Look {
    fn of(id: String, f: &Folder) -> Look {
        let closed = |only: &dyn Fn(&str, bool) -> bool| {
            f.layers
                .iter()
                .filter(|l| matches!(l.state, LayerState::Closed { good, .. } if only(&l.id, good)))
                .map(|l| l.id.clone())
                .collect()
        };
        Look {
            changes: f.changes,
            // a merge that stands still moved some of its layers' files into the folder's own
            data: (f.changes > 0 && !f.durable.data) || f.phase == Phase::Changing(Op::Merge),
            closed: closed(&|_, _| true),
            layers: closed(&|id, good| good && !f.durable.layers.iter().any(|d| d == id)),
            id,
        }
    }

    /// The files to write, and each directory that names one of them, for the folder under POOL_DIR.
    fn walk(
        &self,
        b: &saman::Blocking,
        pool_dir: &Path,
        (files, dirs): (&mut Vec<PathBuf>, &mut Vec<PathBuf>),
    ) -> villa::Result<()> {
        let dir = pool_dir.join(self.id.strip_prefix(ID_PREFIX).unwrap_or(&self.id));
        let mut tops = vec![];
        if self.data {
            tops.push(dir.join("data"));
        }
        for l in &self.layers {
            tops.push(dir.join(LAYERS).join(l).join("upper"));
        }
        for top in &tops {
            for (_, path, e) in entries(b, top)? {
                match e {
                    Entry::File { .. } => files.push(path),
                    Entry::Dir => dirs.push(path),
                    Entry::Link(_) => {}
                }
            }
        }
        dirs.extend(tops.iter().filter_map(|t| t.parent()).map(PathBuf::from));
        dirs.extend(tops);
        if !self.layers.is_empty() {
            dirs.push(dir.join(LAYERS));
        }
        dirs.push(dir);
        Ok(())
    }
}

/// The files of the folders LOOKED under POOL_DIR on the disk: their own pages, then one commit of the names.
fn write_out(b: &saman::Blocking, pool_dir: &Path, looked: &[Look]) -> villa::Result<()> {
    let (mut files, mut dirs) = (vec![], vec![]);
    for l in looked {
        l.walk(b, pool_dir, (&mut files, &mut dirs))?;
    }
    flush_all(b, files)?;
    eitri::commit_metadata(b, &dirs)?;
    Ok(())
}

/// The files of each folder of runner folder ROOT that owes a sync ([`undurable`]) written to the disk, then each of these
/// folders' records takes it: the layers closed and the change count as read BEFORE the sync began, so what closed or
/// changed during it is not covered. The files are written under no lock: a job that starts, a merge and an end go on.
///
/// ONLY: the one folder to sync, which waited too long for a quiet disk. Where a file can't be read or flushed by itself, a
/// sync of all the folders falls back to one sync of the whole file system, with a log line; a sync of one folder is an
/// error, because the disk is busy and most of what a sync of it all writes is the jobs' own.
pub fn sync_durable(b: &saman::Blocking, root: &Path, only: Option<&str>) -> villa::Result<Synced> {
    let mut reg = Register::open(b, root)?;
    let looked: Vec<Look> = undurable(&reg)
        .into_iter()
        .filter(|id| only.is_none_or(|o| o == id))
        .filter_map(|id| reg.folder(&id).map(|f| Look::of(id, &f)))
        .collect();
    if looked.is_empty() {
        return Ok(Synced::default());
    }
    let lap = stund::Lap::start();
    if let Err(e) = write_out(b, &root.join(POOL), &looked) {
        if only.is_some() {
            return Err(e);
        }
        annall::eline!(
            "the output pool: the sync of {} folder(s) by their files failed, so the whole file system is synced: {e}",
            looked.len()
        );
        eitri::sync_fs(b, root)
            .map_err(|e| villa::Error::io(format!("the sync of {}: {e}", root.display())))?;
    }
    let mut done = Synced {
        secs: lap.secs(),
        ..Synced::default()
    };
    let mut failed = None;
    for l in looked {
        let (changes, layers) = (l.changes, l.closed);
        let took = reg.folder_event(b, &l.id, None, |_| Event::Synced { changes, layers });
        match (took, reg.folder(&l.id)) {
            (Ok(()), Some(f)) if f.known_durable() => done.covered.push(l.id),
            // the folder went or changed while the sync ran
            (_, None) | (Ok(()), Some(_)) => {}
            (Err(e), Some(_)) => failed = Some((l.id, e)),
        }
    }
    match failed {
        Some((id, e)) => Err(villa::Error::io(format!(
            "the record of {id} did not take the sync: {e}"
        ))),
        None => Ok(done),
    }
}

#[cfg(test)]
mod tests;

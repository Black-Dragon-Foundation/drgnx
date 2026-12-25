//! The ends that the hub has not taken yet ([`crate::exec::Runner::settling`]): a job that ended is still busy in its tree
//! until its end is evidence, or no one's. The batch that ends a job writes the owed end too (the outbox), so no reader
//! finds a job that neither runs nor is owed, and a restart still owes it.

use super::phase::Job;
use super::publish::STORE;
use super::store::{Entry, Store, db, encode, row_op};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The outbox's word for an owed end: delivered at least once, until the hub has taken it.
pub(super) const END_OWED: &str = "end-owed";

/// The owed ends by job id, each with the folder that the job ran in.
pub(super) type OwedEnds = BTreeMap<String, PathBuf>;

/// An owed end as the outbox keeps it.
#[derive(Serialize, Deserialize)]
struct Owed {
    job: String,
    cwd: PathBuf,
}

/// The jobs that a tree may still wait for, in one look ([`Store::open_work`]): a job is live, then its end is owed, with
/// nothing between them.
pub struct OpenWork {
    live: Arc<BTreeMap<String, Entry>>,
    owed: OwedEnds,
}

impl OpenWork {
    /// Whether a job in TOP or a folder inside it waits, runs, or ended with its end not taken.
    pub fn is_in(&self, top: &Path) -> bool {
        let live = |e: &Entry| {
            e.job.phase.ended().is_none()
                && (e.job.pending.as_ref()).is_some_and(|p| p.cwd().starts_with(top))
        };
        self.owed.values().any(|cwd| cwd.starts_with(top)) || self.live.values().any(live)
    }
}

/// The owed ends that a start found in the outbox.
pub(super) fn of_start(found: &urdr::outbox::Start) -> OwedEnds {
    found
        .again
        .iter()
        .filter(|e| e.kind == END_OWED)
        .filter_map(super::publish::effect_of::<Owed>)
        .map(|o| (o.job, o.cwd))
        .collect()
}

impl Store {
    /// The hub takes each job's end from now on: an end is owed until [`Store::end_taken`].
    pub fn owe_ends(&mut self) {
        self.owes_ends = true;
    }

    /// Job J ends in the open batch: its end is owed from the same commit on. A job with no start request (an artifact's
    /// build) ran in no tree.
    pub(super) fn owe_end(&mut self, j: &Job) {
        let Some(end) = j.phase.ended().filter(|_| self.owes_ends) else {
            return;
        };
        // a change of a job that ended before is no new end
        if self.verdict(&j.id).is_some() {
            return;
        }
        let Some(cwd) = j.pending.as_ref().map(|p| p.cwd().to_path_buf()) else {
            return;
        };
        let owed = Owed {
            job: j.id.clone(),
            cwd: cwd.clone(),
        };
        let payload = match encode(&owed) {
            Ok(payload) => payload,
            Err(e) => {
                tracing::error!("job {}: its owed end is not kept: {e}", j.id);
                return;
            }
        };
        let at = end.at;
        self.stage_op(row_op(move |tx| {
            urdr::outbox::put(
                tx,
                STORE,
                END_OWED,
                &payload,
                urdr::outbox::Delivery::AtLeastOnce,
                at,
            )
            .map_err(db)?;
            Ok(())
        }));
        self.owed.insert(j.id.clone(), cwd);
    }

    /// The hub took the end of job ID. A second call changes nothing.
    pub fn end_taken(&mut self, id: &str) -> villa::Result<()> {
        let Some(cwd) = self.owed.remove(id) else {
            return Ok(());
        };
        let payload = encode(&Owed {
            job: id.to_string(),
            cwd,
        })?;
        self.settle_row(END_OWED, &payload)
    }

    /// The jobs whose end the hub has not taken, by id.
    pub fn owed_ends(&self) -> Vec<String> {
        self.owed.keys().cloned().collect()
    }

    /// The live jobs and the owed ends, as they are now.
    pub fn open_work(&self) -> OpenWork {
        OpenWork {
            live: self.snapshot(),
            owed: if self.owes_ends {
                self.owed.clone()
            } else {
                OwedEnds::new()
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::phase::Stop;
    use super::super::testkit::*;
    use super::super::transition::{Effect, Event};
    use super::*;
    use serde_json::json;

    /// [D] pure (a file): from the batch that ends a job on, its tree is busy with the owed end, also after the store is
    /// opened again; the hub's word ends it for good.
    #[test]
    fn an_end_is_owed_from_its_own_batch_until_the_hub_takes_it() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let tree = Path::new("/w/tree");
            let mut s = store(b, dir.path());
            s.owe_ends();
            let mut j = job("xj0", &[]);
            let pending =
                json!({"argv": ["make"], "cwd": "/w/tree/sub", "kind": "other", "timebox_s": 60.0});
            j.pending = Some(serde_json::from_value(pending).unwrap());
            s.submit(j, &ctx(100)).unwrap();
            assert!(s.open_work().is_in(tree) && !s.open_work().is_in(Path::new("/w/tre")));
            assert_eq!(s.owed_ends(), [""; 0]);
            let stop = Stop {
                by: "you".into(),
                at: 110,
            };
            s.apply("xj0", Event::Stop(stop), &ctx(110)).unwrap();
            assert!(s.verdict("xj0").is_some(), "it ended before it started");
            assert_eq!(s.owed_ends(), ["xj0"]);
            assert!(s.open_work().is_in(tree));
            drop(s);

            let mut s = reload(b, dir.path());
            assert!(!s.open_work().is_in(tree), "no reader of the ends");
            s.owe_ends();
            assert!(s.open_work().is_in(tree), "a restart still owes it");
            let again = s.replay().effects;
            assert!(
                matches!(&again[..], [(id, Effect::Ended(_))] if id == "xj0"),
                "the job's own effect and no other: {again:?}"
            );
            s.end_taken("xj0").unwrap();
            assert!(!s.open_work().is_in(tree));
            drop(s);
            let mut s = reload(b, dir.path());
            s.owe_ends();
            assert!(!s.open_work().is_in(tree), "taken for good");
        })
        .unwrap();
    }
}

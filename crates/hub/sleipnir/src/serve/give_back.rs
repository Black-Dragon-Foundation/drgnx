//! A job that must wait for an output folder waits in the hub's queue, never here (docs/develop/sleipnir.md, "The output
//! pool"). Its start meets the pool's choice after the checkout; when that says "wait", the start call removes the
//! attempt's folder (the job's next offer has the same attempt number) and the runner answers with `refuse`, after its
//! `admit`. The refusal names the folder, and a look of the settle says `outputs-free` for it when a job can use it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use forseti::WaitReason;
use forseti::attempt::{Event, Release};

use super::attempts::{self, Meta};
use super::work::Ctx;
use super::{Next, Serve, now_s};
use crate::proto::{Frame, JobRef};
use crate::sync::register::Register;

/// What the runner knows of the jobs it gave back for an output folder. Of this link only: a hello of the hub clears it, as
/// the hub's holds of this runner end there too.
#[derive(Debug, Default)]
pub(super) struct FolderWaits {
    /// The pool folders that a refusal of this link named and no `outputs-free` said since.
    named: BTreeSet<String>,
    /// When each job was given back the first time, seconds: its lend fact says how long it waited.
    since: BTreeMap<String, u64>,
}

impl FolderWaits {
    /// The folders whose end of the wait the hub was not told yet.
    pub(super) fn named(&self) -> Vec<String> {
        self.named.iter().cloned().collect()
    }

    /// JOB starts: when it was given back the first time, if it was.
    pub(super) fn starts(&mut self, job: &str) -> Option<u64> {
        self.since.remove(job)
    }

    /// The hub withdrew JOB: it waits here for nothing.
    pub(super) fn withdrawn(&mut self, job: &str) {
        self.since.remove(job);
    }

    pub(super) fn clear(&mut self) {
        *self = FolderWaits::default();
    }
}

/// Why a job of this runner waits for an output folder, in words: REASON's.
fn words(reason: &WaitReason) -> String {
    match reason {
        WaitReason::MergeWaiting { output, .. } => {
            format!("the folder of its `{output}` output waits for a merge")
        }
        WaitReason::OutputBusy { output } => {
            format!("every build folder of its `{output}` output is held by running jobs")
        }
        _ => "its output folders are not free".to_string(),
    }
}

impl Ctx {
    /// The attempt in DIR (record META) is given back to the hub: its record is closed, then its folder goes with its
    /// register item. One that stays (a file error) is closed at least, and the job's next offer tries again
    /// ([`Ctx::given_back_gone`]).
    pub(super) fn drop_given_back(&self, b: &saman::Blocking, dir: &Path, meta: &Meta) {
        let mut record = meta.record.clone();
        let closed = record
            .step(Event::Close(Release::GivenBack))
            .map_err(|e| villa::Error::internal(e.to_string()))
            .and_then(|()| Ok(attempts::write_record(b, dir, &record)?));
        if let Err(e) = closed {
            annall::eline!("sleipnir serve: {}: its give-back: {e}", meta.r.job);
        }
        self.attempt_folder_gone(b, dir);
    }

    /// Whether the offer that found the folder DIR (record META) may use its name: an attempt that was given back and
    /// whose folder stayed goes now.
    pub(super) fn given_back_gone(&self, b: &saman::Blocking, dir: &Path, meta: &Meta) -> bool {
        let given = forseti::attempt::Phase::Closed {
            why: Release::GivenBack,
        };
        meta.record.phase == given && self.attempt_folder_gone(b, dir)
    }

    /// The attempt folder DIR removed with its register item; whether it is gone.
    fn attempt_folder_gone(&self, b: &saman::Blocking, dir: &Path) -> bool {
        let Ok(rel) = dir.strip_prefix(&self.cfg.root) else {
            return false;
        };
        let id = rel.display().to_string();
        let evict = forseti::disk::plan::Evict {
            id: id.clone(),
            step: 0,
            why: forseti::disk::plan::Why::Ordered("an attempt given back to the hub".into()),
            score: None,
            rule: "given-back".into(),
        };
        let gone = Register::open(b, &self.cfg.root)
            .map_err(std::io::Error::other)
            .and_then(|mut reg| {
                crate::sync::guard::remove_one(b, &mut reg, &id, &evict, &|_| Ok(()))
            });
        if let Err(e) = gone {
            annall::eline!("sleipnir serve: {id}: a given-back attempt's folder stays: {e}");
        }
        !eitri::fs::present(b, dir)
    }
}

impl<W: std::io::Write + 'static> Serve<W> {
    /// Attempt R, admitted here, waits for an output folder (REASON; given back the first time at SINCE): its start call let
    /// go of its slot and removed its folder. Its room and its cores go with it, the hub hears `refuse`, and one look of
    /// the settle is owed: a folder that came free before the refusal is said after it, or the hub would hold the job for
    /// an event that is past.
    pub(super) fn give_back(&mut self, r: &JobRef, reason: WaitReason, since: Option<u64>) -> Next {
        let why = words(&reason);
        annall::eline!(
            "sleipnir serve: {}.{}: given back to the hub: {why}",
            r.job,
            r.attempt
        );
        if let WaitReason::MergeWaiting { folders, .. } = &reason {
            self.folder_waits.named.extend(folders.iter().cloned());
        }
        self.folder_waits
            .since
            .insert(r.job.clone(), since.unwrap_or_else(now_s));
        // its offer armed the controller's settle, and nothing started
        self.link.unstart(&r.job);
        if self.waited.insert(r.job.clone()) {
            self.mark(&r.job, "waited", &why);
        }
        self.forget(&(r.job.clone(), r.attempt));
        // what it held is free: the next look at the machine says so
        self.ready_due = true;
        self.settle_due = true;
        self.send(&Frame::Refuse {
            r: r.clone(),
            why,
            reason: Some(reason),
        })
    }

    /// The folders FREE of a look: a job can use each now, or it is gone. Each that a refusal named is said to the hub, one
    /// time, which gives back the jobs that wait for it (an event, no timer).
    pub(super) fn folders_free(&mut self, b: &saman::Blocking, free: Vec<String>) -> Next {
        let folders: Vec<String> = free
            .into_iter()
            .filter(|id| self.folder_waits.named.remove(id))
            .collect();
        if folders.is_empty() {
            return Next::Go;
        }
        if self.send(&Frame::OutputsFree { folders }) == Next::Stop {
            return Next::Stop;
        }
        self.ready(b)
    }
}

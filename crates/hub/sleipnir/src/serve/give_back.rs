//! A job whose start has no result to start from goes back to the hub's queue, it never waits here (docs/develop/sleipnir.md,
//! "The results of builds"). Its start call sets the attempt's folder aside (the job's next offer may have the same attempt
//! number) and the runner answers with `refuse`, after its `admit`.

use std::path::Path;

use forseti::WaitReason;
use forseti::attempt::{Event, Release};

use super::attempts::{self, Meta};
use super::work::Ctx;
use super::{Next, Serve};
use crate::sync::register::Register;
use hofr::{Frame, JobRef};

impl Ctx {
    /// The attempt in DIR (record META) is given back to the hub: its record is closed, then its folder is set aside with its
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

    /// The attempt folder DIR set aside, one rename: its name is free, and the guard's class removes its files (it holds a
    /// whole checkout) at the end of the look that the give-back owes ([`Ctx::remove_gone`]). Whether the name is free.
    fn attempt_folder_gone(&self, b: &saman::Blocking, dir: &Path) -> bool {
        let Ok(rel) = dir.strip_prefix(&self.cfg.root) else {
            return false;
        };
        let id = rel.display().to_string();
        let gone = Register::open(b, &self.cfg.root)
            .map_err(std::io::Error::other)
            .and_then(|mut reg| crate::sync::guard::set_aside(b, &mut reg, &id));
        if let Err(e) = gone {
            annall::eline!("sleipnir serve: {id}: a given-back attempt's folder stays: {e}");
        }
        !eitri::fs::present(b, dir)
    }
}

impl<W: std::io::Write + 'static> Serve<W> {
    /// Attempt R, admitted here, has no result to start from (REASON): its start call let go of its slot and removed its folder.
    /// Its room and its cores go with it, and the hub hears `refuse`.
    pub(super) fn give_back(&mut self, r: &JobRef, reason: WaitReason) -> Next {
        let why = "the result of its build is not here";
        annall::eline!(
            "sleipnir serve: {}.{}: given back to the hub: {why}",
            r.job,
            r.attempt
        );
        // its offer armed the controller's settle, and nothing started
        self.link.unstart(&r.job);
        if self.waited.insert(r.job.clone()) {
            self.mark(&r.job, "waited", why);
        }
        self.forget(&(r.job.clone(), r.attempt));
        // what it held is free: the next look at the machine says so
        self.ready_due = true;
        self.send(&Frame::Refuse {
            r: r.clone(),
            why: why.to_string(),
            reason: Some(reason),
        })
    }
}

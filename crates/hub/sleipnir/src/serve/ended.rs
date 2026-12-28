//! What ended and still has files here goes (docs/develop/sleipnir.md, "The results of builds"): the parts that no result
//! has, the scratch of closed attempts, the folders of given-back attempts, and the output pool of a runner from before the
//! results. One look at a time removes them, on the disk guard's class. A look is owed at the start of `serve`, at each end
//! of a job, and when the kernel gives a lock that held a folder; the one deadline is for a file error.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use super::results::Starts;
use super::work::Ctx;
use super::{Next, Serve, calls};
use crate::sync::register::{Change, Register, epoch_s};
use crate::sync::{guard, results as store};

/// The scratch of closed attempts: the names in each attempt's folder ([`super::attempts::scratch`]).
pub(super) type Scratch = BTreeMap<PathBuf, Vec<PathBuf>>;

/// What one removal did.
#[derive(Debug, Default)]
pub(super) struct Gone {
    folders: usize,
    /// The lock file of each folder that a process still holds.
    held: Vec<PathBuf>,
    /// The attempt folders that lost scratch: their size is read again.
    emptied: usize,
    /// The scratch that a file error kept.
    kept: Scratch,
    /// A file error kept a folder: no event says that it is over.
    failed: bool,
    /// A removal left sizes to read, or took the last one ([`super::disk::resized`]).
    resized: bool,
}

impl Ctx {
    /// The files of what ended removed: SCRATCH, the folders of given-back attempts ([`guard::empty_aside`]), the parts that
    /// no result has ([`store::sweep`]) and the folders of the old output pool ([`store::empty_old_pool`]).
    pub(super) fn remove_gone(&self, b: &saman::Blocking, scratch: Scratch) -> Gone {
        let mut out = Gone::default();
        let mut emptied = Vec::new();
        for (dir, names) in scratch {
            emptied.push(dir.clone());
            let stays = |name: &PathBuf| match guard::remove_beneath(b, &dir, name) {
                Ok(()) => false,
                Err(e) if e.kind() == io::ErrorKind::NotFound => false,
                Err(e) => {
                    annall::eline!(
                        "sleipnir serve: {}: its scratch `{}`: {e}",
                        dir.display(),
                        name.display()
                    );
                    true
                }
            };
            let left: Vec<PathBuf> = names.into_iter().filter(stays).collect();
            if !left.is_empty() {
                out.kept.insert(dir, left);
            }
        }
        out.failed = !out.kept.is_empty();
        match Register::open(b, &self.cfg.root) {
            Ok(mut reg) => {
                let before = reg.unread();
                out.folders += guard::empty_aside(b, &mut reg);
                for swept in [
                    store::sweep(b, &mut reg),
                    store::empty_old_pool(b, &mut reg),
                ] {
                    out.folders += swept.gone;
                    out.held
                        .extend(swept.held.into_iter().map(|(_, lock)| lock));
                    out.failed |= swept.failed;
                }
                out.resized = super::disk::resized(&before, &reg.unread());
            }
            Err(e) => {
                annall::eline!("sleipnir serve: the ended folders stay: {e}");
                out.failed = true;
            }
        }
        out.emptied = emptied.len();
        self.size_again(b, &emptied);
        out
    }

    /// The register reads the sizes of the job folders DIRS again: they were read at the job's end, with the scratch there.
    /// A `serve` that ends before this owes the same scratch at its next start, and marks them then.
    fn size_again(&self, b: &saman::Blocking, dirs: &[PathBuf]) {
        if dirs.is_empty() {
            return;
        }
        let marked = Register::open(b, &self.cfg.root).and_then(|mut reg| {
            for dir in dirs {
                let Ok(rel) = dir.strip_prefix(&self.cfg.root) else {
                    continue;
                };
                let id = rel.display().to_string();
                if reg.get(&id).is_some() {
                    reg.transition(b, &id, Change::Measuring, epoch_s())?;
                }
            }
            Ok(())
        });
        super::note("the disk register", marked);
    }
}

impl<W: io::Write + 'static> Serve<W> {
    /// One look at what ended: the hub's needed results go on record, the ended builds get their books
    /// ([`Serve::results_kept`]), then the files that nothing needs go ([`Serve::remove_gone`]).
    pub(super) fn look_at_ended(&mut self) -> Next {
        self.look_due = false;
        // it tries each thing again, and what still meets a file error sets the deadline again
        self.look_again = None;
        if self.results_needed_go() == Next::Stop {
            return Next::Stop;
        }
        self.results_kept()
    }

    /// The owed look, when its time came: a call's end after a refusal, or the deadline after a file error.
    pub(super) fn look_tick(&mut self) -> Next {
        if self
            .look_again
            .is_some_and(|d| d.passed(super::Instant::now()))
        {
            self.look_again = None;
            self.look_due = true;
            self.look_refused = false;
        }
        match self.look_due && !self.look_refused {
            true => self.look_at_ended(),
            false => Next::Go,
        }
    }

    /// The files of what ended removed ([`Ctx::remove_gone`]), with the owed scratch, on the guard's class (the disk's one
    /// remover, at the idle I/O class). One at a time: one asked while it runs starts at its end. One that the class refused
    /// owes a look, after a call's end. A folder that an ended job's `job-exec` still holds gets a waiter.
    pub(super) fn remove_gone(&mut self) -> Next {
        if self.running("gone") {
            self.gone_again = true;
            return Next::Go;
        }
        self.gone_again = false;
        let (ctx, scratch) = (self.ctx(), std::mem::take(&mut self.scratch_owed));
        let again = scratch.clone();
        self.call(
            &calls::GUARD,
            "gone",
            None,
            move |b| ctx.remove_gone(b, scratch),
            move |s, _, done| s.gone(again, done),
        )
    }

    /// The end DONE of a removal that had the scratch OWED.
    pub(super) fn gone(&mut self, owed: Scratch, done: villa::Result<Gone>) -> Next {
        let (mut emptied, mut ran) = (0, false);
        match done {
            Ok(gone) => {
                (emptied, ran) = (gone.emptied, true);
                if gone.folders > 0 {
                    annall::eline!(
                        "sleipnir serve: outputs-gone: {} finished folders removed",
                        gone.folders
                    );
                }
                self.disk.event_owed |= gone.resized;
                self.scratch_owed.extend(gone.kept);
                if gone.failed {
                    self.look_later();
                }
                // a part of a job that runs is held by its start, whose end owes a look by itself
                let live = self.live.values().filter_map(|l| l.pool.as_ref());
                let running: Vec<PathBuf> = live.flat_map(Starts::locks).collect();
                for lock in gone.held.into_iter().filter(|l| !running.contains(l)) {
                    self.wait_output(lock);
                }
            }
            Err(e) => {
                annall::eline!("sleipnir serve: the finished folders wait: {e}");
                self.scratch_owed.extend(owed);
                self.look_due = true;
                self.look_refused = true;
            }
        }
        // the folders that lost scratch are sized now and the hub hears it: a disk event
        let event = match (emptied, ran) {
            (0, true) => self.owed_event(),
            (0, false) => Next::Go,
            _ => self.disk_event(),
        };
        if event == Next::Stop {
            return Next::Stop;
        }
        if self.gone_again {
            return self.remove_gone();
        }
        self.results_held()
    }

    /// The one waiter of LOCK, a lock file of an output folder (its `hold`) that an ended job's `job-exec` still has: the
    /// kernel gives the lock when that process ends, and the event starts a look, which removes the folder. No timer and no
    /// poll. The thread lets the lock go before it sends. It needs no stop: it ends with this process, as the waiter of an
    /// item does, and a runner start does the cleanup again (`guard::restart`). A `serve` driven by hand has no loop, so no
    /// waiter. When the thread cannot start, no event will come for LOCK, so the runner's one deadline starts the next look
    /// ([`Serve::look_later`]), which asks for the waiter again.
    pub(super) fn wait_output(&mut self, lock: PathBuf) {
        let Some(events) = self.events.clone() else {
            return;
        };
        if !self.output_waits.insert(lock.clone()) {
            return;
        }
        let waited = lock.clone();
        let started = saman::spawn_thread("output-wait", move |b| {
            if let Err(e) = eitri::claim::wait_free(b, &waited) {
                tracing::warn!(lock = %waited.display(), error = %e, "the wait for an output folder's lock failed; a look reads it");
            }
            drop(events.send(super::Event::OutputLet(waited)));
        });
        if let Err(e) = started {
            annall::eline!("sleipnir serve: the waiter of {}: {e}", lock.display());
            self.output_waits.remove(&lock);
            self.look_later();
        }
    }

    /// One look at what ended is due after [`super::LOOK_AGAIN`], if none is due sooner by this deadline.
    // timer: no event says that a disk works again after a file error, or that the system gives a thread again: one one-shot
    // deadline for the runner, set only while such an error is open
    pub(super) fn look_later(&mut self) {
        self.look_again.get_or_insert_with(|| {
            stund::Deadline::after(super::Instant::now(), super::LOOK_AGAIN)
        });
    }

    /// The waiter of LOCK ended ([`Serve::wait_output`]): a look is owed.
    pub(super) fn output_let(&mut self, lock: &Path) {
        self.output_waits.remove(lock);
        self.look_due = true;
    }
}

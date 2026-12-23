//! The settle scheduler's executor in `serve` (docs/develop/sleipnir.md, "The settle scheduler"): the loop owns the
//! scheduler's budget ([`forseti::settle::State`]) and the merge calls in flight, and runs [`forseti::settle::step`] at
//! the end of each look of the pool folders (`settle`, on its own class). The step's decisions are acted here, each with
//! its reason in the log: a merge is one call on the `serve-merge` class, a yield sets that call's stop flag, a drop is a
//! merge call that finds no good layer, a drain and a new budget are said. The facts come from their owners at each look:
//! the folders from the register, the merges in flight from this executor, the demand from the hub's `demand` frame, the
//! IO pressure from the controller's last look (the one reader of the signal).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use forseti::control::Signal;
use forseti::settle::Words as _;
use forseti::settle::{self as fs, Action, Event};

use super::{Next, Serve, calls};
use crate::proto::Frame;
use crate::sync::outputs::{Finish, Left};

/// What one look of the pool folders found: the walks that ran, and the scheduler's facts of the folders.
#[derive(Debug, Default)]
pub(super) struct Look {
    pub walks: Vec<(&'static str, String, f64)>,
    /// The folders that refusals named and that a job can use now, or that are gone.
    pub free: Vec<String>,
    /// The folders that the look left as they were, each with why: the event that starts the next look for it.
    pub left: Vec<(String, Left)>,
    pub folders: Vec<fs::FolderFact>,
    pub stack_probe: Option<u32>,
    /// The pool folders no job holds that keep what no sync covered (the reboot rule).
    pub undurable: Vec<String>,
}

/// One merge call in flight.
#[derive(Debug)]
struct Running {
    demanded: bool,
    stop: Arc<AtomicBool>,
    /// The folder's rates before this merge: a call that rose over them makes the budget fall.
    prior: Option<fs::MergeRates>,
}

/// The executor's state: the budget, the merge calls in flight (their one owner), the hub's last demand and the events
/// that wait for the next look's facts.
#[derive(Debug)]
pub(super) struct Merges {
    state: fs::State,
    running: BTreeMap<String, Running>,
    /// The hub's last `demand` frame: the hub's holds are its one store, and the frame replaces it whole.
    demand: Vec<fs::Demand>,
    /// The events since the last look, stepped at its end in their order (the budget follows each).
    owed: Vec<Event>,
    /// The last step left a merge for a quiet disk, or a merge no job waits for runs: the controller's look is an event
    /// for the scheduler when the quiet band's answer moves from this one (true: a merge for a quiet disk runs).
    quiet_owed: Option<bool>,
    /// The scheduler's last view (`fs::view`): bounded by the folders that are open or demanded, sent whole on each
    /// change and at each hello (`settle` frame).
    view: Vec<fs::Why>,
    /// A sync call of the reboot rule runs (one at a time).
    syncing: bool,
    /// The folders that keep what no sync covered, as the last look read them, each with when its sync is due on a busy disk
    /// too: [`fs::SYNC_WITHIN`] after the look that first saw it so. A restart starts the time again.
    uncovered: BTreeMap<String, stund::Deadline>,
    /// The folders whose merge met an error of the machine ([`Finish::Owed`]), with its words: no merge of them starts before
    /// the runner's one deadline ([`Serve::look_later`]), whatever look comes in between.
    errors: BTreeMap<String, String>,
    /// The same for the folders whose sync failed.
    sync_errors: BTreeMap<String, String>,
}

/// When the sync of a folder is due that is seen uncovered now.
fn sync_due() -> stund::Deadline {
    stund::Deadline::after(super::Instant::now(), fs::SYNC_WITHIN)
}

impl Merges {
    /// A runner's start: one merge at a time, and the start is the first event.
    pub(super) fn new() -> Merges {
        Merges {
            state: fs::State::start(),
            running: BTreeMap::new(),
            demand: vec![],
            owed: vec![Event::Restart],
            quiet_owed: None,
            view: vec![],
            syncing: false,
            uncovered: BTreeMap::new(),
            errors: BTreeMap::new(),
            sync_errors: BTreeMap::new(),
        }
    }

    /// The deadline passed: the next look may start each merge and each sync again.
    pub(super) fn try_again(&mut self) {
        self.errors.clear();
        self.sync_errors.clear();
    }

    /// The folders of LOOK whose last merge or sync met an error leave the scheduler's facts, and their error is one of the
    /// look's own. A folder that needs no merge or no sync any more is forgotten. A folder that no sync covered counts its
    /// time from its first look.
    pub(super) fn errors_in(&mut self, look: &mut Look) {
        let due = sync_due();
        self.uncovered.retain(|id, _| look.undurable.contains(id));
        for id in &look.undurable {
            self.uncovered.entry(id.clone()).or_insert(due);
        }
        self.sync_errors
            .retain(|id, _| look.undurable.contains(id) && !self.running.contains_key(id));
        look.undurable
            .retain(|id| !self.sync_errors.contains_key(id));
        self.errors.retain(|id, _| {
            look.folders.iter().any(|f| {
                f.id == *id && !matches!(f.kind, fs::Kind::Busy | fs::Kind::Running { .. })
            })
        });
        look.folders.retain(|f| !self.errors.contains_key(&f.id));
        let errors = self.errors.iter().chain(&self.sync_errors);
        look.left
            .extend(errors.map(|(id, w)| (id.clone(), Left::Failed(w.clone()))));
    }

    /// The folder whose sync has waited longest, with when it is due. None while a sync runs (its end reads this again). A
    /// folder whose merge runs has no turn, for its end is a change and owes a look; nor has one whose sync failed, before
    /// the runner's one deadline ([`Serve::look_later`]).
    fn oldest_uncovered(&self) -> Option<(&String, stund::Deadline)> {
        if self.syncing {
            return None;
        }
        self.uncovered
            .iter()
            .filter(|(id, _)| {
                !self.running.contains_key(*id) && !self.sync_errors.contains_key(*id)
            })
            .map(|(id, due)| (id, *due))
            .min_by_key(|(_, due)| due.moment())
    }

    /// When a look is due for a folder that waits too long for its sync ([`fs::SYNC_WITHIN`]): that look starts the sync on a
    /// busy disk too. None while no folder waits for one.
    pub(super) fn sync_deadline(&self) -> Option<stund::Deadline> {
        self.oldest_uncovered().map(|(_, due)| due)
    }

    /// The folder that waits too long for its sync now, for the scheduler's facts.
    fn overdue(&self) -> Option<fs::Overdue> {
        let (folder, due) = self.oldest_uncovered()?;
        let now = super::Instant::now();
        due.passed(now).then(|| fs::Overdue {
            folder: folder.clone(),
            secs: (fs::SYNC_WITHIN + now.saturating_duration_since(due.moment())).as_secs(),
        })
    }

    /// The merge calls in flight, each with whether a job waited for it at its start (the look's facts).
    pub(super) fn running(&self) -> BTreeMap<String, bool> {
        self.running
            .iter()
            .map(|(id, r)| (id.clone(), r.demanded))
            .collect()
    }
}

impl<W: std::io::Write + 'static> Serve<W> {
    /// The hub's `demand` frame: the demand for this runner's pool folders changed, an event for the scheduler.
    pub(super) fn demand_told(&mut self, b: &saman::Blocking, folders: Vec<fs::Demand>) -> Next {
        self.merges.demand = folders;
        self.settle_folders(b)
    }

    /// The controller looked: when the quiet band matters (a merge waits for a quiet disk, or one no job waits for runs),
    /// the look is an event for the scheduler: a look of the folders is owed, and the loop starts it at its next turn.
    /// Only a look that moves the band's answer owes one: a merge for a quiet disk waits and the disk became quiet, or a
    /// merge no job waits for runs and the disk is no longer quiet.
    pub(super) fn merges_pressure_looked(&mut self) {
        let Some(was_quiet) = self.merges.quiet_owed else {
            return;
        };
        let quiet = &self.sizing.merge.targets.quiet;
        if self
            .io_pct()
            .is_some_and(|p| quiet.holds(was_quiet, p) != was_quiet)
        {
            self.settle_due = true;
        }
    }

    /// The IO full share of the controller's last look, percent; none where no pressure file was read.
    pub(super) fn io_pct(&self) -> Option<f64> {
        self.link.last.as_ref().filter(|l| l.psi).map(|l| {
            l.pressure
                .pct
                .get(&Signal::IoFullSystem)
                .copied()
                .unwrap_or(0.0)
        })
    }

    /// A look ended with LOOK's facts: the events since the last look are stepped in order, then the look itself, and
    /// the last step's decisions are acted.
    pub(super) fn merges_looked(&mut self, look: Look) -> Next {
        let facts = fs::Facts {
            folders: look.folders,
            demand: self.merges.demand.clone(),
            io_pct: self.io_pct(),
            stack_probe: look.stack_probe,
            undurable: u32::try_from(look.undurable.len()).unwrap_or(u32::MAX),
            overdue: self.merges.overdue(),
        };
        let sizing = &self.sizing.merge;
        let mut events = std::mem::take(&mut self.merges.owed);
        events.push(Event::Look);
        let mut decisions = vec![];
        for e in &events {
            let (next, out) = fs::step(
                &self.merges.state,
                &facts,
                e,
                &sizing.targets,
                &sizing.settings,
            );
            self.merges.state = next;
            // the budget follows every event; the merges come from the last step only (the facts are this look's)
            decisions = out;
        }
        let mergeable = facts.folders.iter().any(|f| {
            matches!(f.kind, fs::Kind::Waiting | fs::Kind::Paused)
                && !facts.demand.iter().any(|d| d.folder == f.id)
        });
        let rates: BTreeMap<String, Option<fs::MergeRates>> = facts
            .folders
            .iter()
            .map(|f| (f.id.clone(), f.rates.clone()))
            .collect();
        // the hub hears the view when it changed, whole (its copy is replaced, never patched)
        let mut view = fs::view(&self.merges.view, &decisions, &facts, &self.merges.state);
        // a folder whose act met a file error waits for the next look, whatever the budget says: the error is the reason
        for (folder, left) in look.left {
            let Left::Failed(words) = left else {
                continue;
            };
            view.retain(|w| w.folder != folder);
            view.push(fs::Why {
                folder,
                action: "wait".to_string(),
                reason: "file-error".to_string(),
                words: format!(
                    "{words}; the runner looks again within {} s",
                    super::LOOK_AGAIN.as_secs()
                ),
            });
        }
        view.sort_by(|a, b| a.folder.cmp(&b.folder));
        if view != self.merges.view {
            self.merges.view = view;
            if self.merges_view_sent() == Next::Stop {
                return Next::Stop;
            }
        }
        for d in decisions {
            let (action, reason) = d.into_parts();
            annall::eline!(
                "sleipnir serve: settle: {action:?}: {} ({})",
                reason.words(),
                reason.code()
            );
            let next = match action {
                Action::Merge { folder, demanded } => {
                    let prior = rates.get(&folder).cloned().flatten();
                    self.merge_start(folder, demanded, prior)
                }
                Action::Drop { folder } => self.merge_start(folder, false, None),
                Action::Yield { folder } => {
                    if let Some(r) = self.merges.running.get(&folder) {
                        r.stop.store(true, Ordering::Relaxed);
                    }
                    Next::Go
                }
                // the drain is a fact of the record (the borrow reads the chain's depth); the budget is the state's
                Action::Drain { .. } | Action::Limit { .. } => Next::Go,
                Action::Sync { folder } => self.sync_start(folder),
            };
            if next == Next::Stop {
                return Next::Stop;
            }
        }
        let housekeeping = self.merges.running.values().any(|r| !r.demanded);
        // a sync of the reboot rule waits for a quiet disk too
        let owed_sync = facts.undurable > 0 && !self.merges.syncing;
        self.merges.quiet_owed = (mergeable || housekeeping || owed_sync).then_some(housekeeping);
        Next::Go
    }

    /// The settle scheduler's whole view to the hub (`settle` frame).
    pub(super) fn merges_view_sent(&mut self) -> Next {
        self.send(&Frame::Settle {
            folders: self.merges.view.clone(),
        })
    }

    /// When the loop owes a look for a folder that waits too long for its sync ([`Merges::sync_deadline`]). None while a look
    /// is owed or runs: its end reads the folders again.
    pub(super) fn sync_look(&self) -> Option<stund::Deadline> {
        if self.settle_due || self.running("settle") {
            return None;
        }
        self.merges.sync_deadline()
    }

    /// The reboot rule's sync as one call on a class of its own (one at a time): the closed layers and the files of the pool
    /// folder ONLY, or of each folder, become known durable ([`crate::sync::outputs::durable::sync_durable`]). It can take
    /// minutes on a busy disk, so it holds no thread that a merge, an end or a start needs.
    fn sync_start(&mut self, only: Option<String>) -> Next {
        if self.merges.syncing {
            return Next::Go;
        }
        self.merges.syncing = true;
        let ctx = self.ctx();
        let folder = only.clone();
        self.call(
            &calls::DURABLE,
            "sync",
            None,
            move |b| ctx.sync_durable(b, only.as_deref()),
            move |s, _b, done| {
                s.merges.syncing = false;
                match done {
                    Ok(Ok(done)) => {
                        annall::eline!(
                            "sleipnir serve: settle: one sync made {} folder record(s) known durable in {:.3} s",
                            done.covered.len(),
                            done.secs
                        );
                        // a folder that it was for and did not cover (a job took it, or it changed) waits for the next one
                        // from now on
                        s.merges
                            .uncovered
                            .retain(|id, _| !done.covered.contains(id));
                        for (id, due) in &mut s.merges.uncovered {
                            if folder.as_ref().is_none_or(|f| f == id) {
                                *due = sync_due();
                            }
                        }
                    }
                    // the class's refusal and the sync's own error end the same way, as an act of a look that met a file
                    // error: tried again at the runner's one deadline. The look now says it to the hub, and gives the next
                    // folder that waits too long its turn
                    Ok(Err(e)) | Err(e) => {
                        annall::eline!("sleipnir serve: settle: the sync: {e}");
                        let words = format!("its sync failed: {e}");
                        let failed: Vec<String> = match folder {
                            Some(id) => vec![id],
                            None => s.merges.uncovered.keys().cloned().collect(),
                        };
                        let failed = failed.into_iter().map(|id| (id, words.clone()));
                        s.merges.sync_errors.extend(failed);
                        s.settle_due = true;
                    }
                }
                Next::Go
            },
        )
    }

    /// FOLDER's merge as one call on the merge class; DEMANDED: a job waits for it; PRIOR: its rates before.
    fn merge_start(
        &mut self,
        folder: String,
        demanded: bool,
        prior: Option<fs::MergeRates>,
    ) -> Next {
        if self.merges.running.contains_key(&folder) {
            return Next::Go;
        }
        annall::eline!(
            "sleipnir serve: settle: {folder}: its merge starts (IO full {})",
            self.io_pct()
                .map_or_else(|| "unknown".to_string(), |p| format!("{p:.1} %"))
        );
        let stop = Arc::new(AtomicBool::new(false));
        self.merges.running.insert(
            folder.clone(),
            Running {
                demanded,
                stop: stop.clone(),
                prior,
            },
        );
        let ctx = self.ctx();
        let id = folder.clone();
        self.call(
            &calls::MERGE,
            "merge",
            None,
            move |b| ctx.merge_one(b, &id, &stop),
            move |s, b, done| s.merge_ended(b, folder, done),
        )
    }

    /// FOLDER's merge call ended (DONE): its event is owed to the next look, which starts now.
    fn merge_ended(
        &mut self,
        b: &saman::Blocking,
        folder: String,
        done: villa::Result<Option<(Finish, fs::Tally)>>,
    ) -> Next {
        let Some(run) = self.merges.running.remove(&folder) else {
            return Next::Go;
        };
        let end = match done {
            Ok(end) => end,
            Err(e) => {
                // the class refused the call: the folder is as it was, and the next look decides again. A look at once would
                // ask the full class again: it waits for a call's end, or for the deadline when no call runs
                annall::eline!("sleipnir serve: settle: the merge of {folder} did not run: {e}");
                self.settle_due = true;
                self.settle_refused = true;
                self.look_later();
                return Next::Go;
            }
        };
        let freed = match end {
            Some((Finish::Merged, tally)) => {
                self.merges.owed.push(Event::MergeEnded {
                    folder: folder.clone(),
                    tally,
                    prior: run.prior,
                });
                true
            }
            Some((Finish::Dropped, _)) => true,
            Some((Finish::Yielded, _)) => {
                self.merges.owed.push(Event::MergeYielded {
                    folder: folder.clone(),
                });
                false
            }
            Some((Finish::Failed, _)) => {
                self.merges.owed.push(Event::MergeFailed {
                    folder: folder.clone(),
                });
                true
            }
            Some((Finish::Owed(words), _)) => {
                annall::eline!("sleipnir serve: settle: {folder}: its merge is owed: {words}");
                self.merges.errors.insert(folder.clone(), words);
                false
            }
            None => false,
        };
        if freed {
            annall::eline!(
                "sleipnir serve: settle: {folder}: its merge ended (IO full {})",
                self.io_pct()
                    .map_or_else(|| "unknown".to_string(), |p| format!("{p:.1} %"))
            );
        }
        // the merged folder owes its walk, and the step owes its event: the next look runs now, and says `outputs-free`
        // when a job can use the folder
        self.settle_folders(b)
    }
}

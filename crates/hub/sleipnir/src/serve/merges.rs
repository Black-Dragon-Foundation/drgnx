//! The settle scheduler's executor in `serve` (docs/develop/sleipnir.md, "The settle scheduler"): the loop owns the
//! scheduler's budget ([`forseti::settle::State`]) and the merge calls in flight, and runs [`forseti::settle::step`] at
//! the end of each look of the pool folders (`settle`, on its own class). The step's decisions are acted here, each with
//! its reason in the log: a merge is one call on the `serve-merge` class, a yield sets that call's stop flag, a drop is a
//! merge call that finds no good layer, a drain and a new budget are said. The facts come from their owners at each look:
//! the folders from the register, the merges in flight from this executor, the demand from the hub's `demand` frame and
//! the runner's own starts that wait, the IO pressure from the controller's last look (the one reader of the signal).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use forseti::control::Signal;
use forseti::settle::Words as _;
use forseti::settle::{self as fs, Action, Event};

use super::{Next, Serve, calls};
use crate::proto::Frame;
use crate::sync::outputs::Finish;

/// What one look of the pool folders found: the walks that ran, and the scheduler's facts of the folders.
#[derive(Debug, Default)]
pub(super) struct Look {
    pub walks: Vec<(&'static str, String, f64)>,
    pub folders: Vec<fs::FolderFact>,
    pub stack_probe: u32,
    /// The pool folders no job holds that keep what no sync covered (the reboot rule).
    pub undurable: u32,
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
        }
    }

    /// The merge calls in flight, each with whether a job waited for it at its start (the look's facts).
    pub(super) fn running(&self) -> BTreeMap<String, bool> {
        self.running
            .iter()
            .map(|(id, r)| (id.clone(), r.demanded))
            .collect()
    }
}

/// DEMAND with ADD put in: per folder, the highest priority, the most dependents and the jobs of both.
fn joined(mut demand: Vec<fs::Demand>, add: Vec<fs::Demand>) -> Vec<fs::Demand> {
    for d in add {
        match demand.iter_mut().find(|x| x.folder == d.folder) {
            Some(x) => {
                if d.priority.number() < x.priority.number() {
                    x.priority = d.priority;
                }
                x.dependents = x.dependents.max(d.dependents);
                x.waiting = x.waiting.saturating_add(d.waiting);
            }
            None => demand.push(d),
        }
    }
    demand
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
        let local: Vec<fs::Demand> = self
            .waiting_starts
            .values()
            .flat_map(|(c, _)| c.demand())
            .collect();
        let facts = fs::Facts {
            folders: look.folders,
            demand: joined(self.merges.demand.clone(), local),
            io_pct: self.io_pct(),
            stack_probe: look.stack_probe,
            undurable: look.undurable,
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
        let view = fs::view(&self.merges.view, &decisions, &facts, &self.merges.state);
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
                Action::Sync => self.sync_start(),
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

    /// The reboot rule's sync as one call on the merge class (one at a time): the pool folders' closed layers and files
    /// become known durable ([`crate::sync::outputs::durable::sync_durable`]).
    fn sync_start(&mut self) -> Next {
        if self.merges.syncing {
            return Next::Go;
        }
        self.merges.syncing = true;
        let ctx = self.ctx();
        self.call(
            &calls::MERGE,
            "sync",
            None,
            move |b| ctx.sync_durable(b),
            |s, _b, done| {
                s.merges.syncing = false;
                // the class's refusal and the sync's own error end the same way: the next quiet look asks again
                match done {
                    Ok(Ok((n, secs))) => annall::eline!(
                        "sleipnir serve: settle: one sync made {n} folder record(s) known durable in {secs:.3} s"
                    ),
                    Ok(Err(e)) | Err(e) => annall::eline!("sleipnir serve: settle: the sync: {e}"),
                }
                Next::Go
            },
        )
    }

    /// The orderly stop's one sync (the reboot rule): every closed layer and every folder's files are known durable
    /// after it, so a reboot after a stop keeps the pool whole. It runs on the stopping thread, after the last answer.
    pub(super) fn merges_stop_sync(&self, b: &saman::Blocking) {
        match self.ctx().sync_durable(b) {
            Ok((n, secs)) => annall::eline!(
                "sleipnir serve: the stop's sync made {n} folder record(s) known durable in {secs:.3} s"
            ),
            Err(e) => annall::eline!("sleipnir serve: the stop's sync: {e}"),
        }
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

    /// FOLDER's merge call ended (DONE): its event is owed to the next look, which starts now; a merge or a drop makes
    /// the folder lendable, so the hub hears `outputs-free` and the starts that wait try again.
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
                // the class refused the call: the folder is as it was, and the next look decides again
                annall::eline!("sleipnir serve: settle: the merge of {folder} did not run: {e}");
                None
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
            None => false,
        };
        if freed {
            annall::eline!(
                "sleipnir serve: settle: {folder}: its merge ended (IO full {})",
                self.io_pct()
                    .map_or_else(|| "unknown".to_string(), |p| format!("{p:.1} %"))
            );
            // the hub gives back the jobs refused for an output folder: a job that waits for its share's folder starts
            // now, with no timer and no other job's end
            if self.send(&Frame::OutputsFree { folders: 1 }) == Next::Stop {
                return Next::Stop;
            }
            if self.ready(b) == Next::Stop {
                return Next::Stop;
            }
            if self.settled_starts() == Next::Stop {
                return Next::Stop;
            }
        }
        // the merged folder owes its walk, and the step owes its event: the next look runs now
        self.settle_folders(b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use forseti::Priority;

    fn d(folder: &str, priority: Priority, dependents: u32, waiting: u32) -> fs::Demand {
        fs::Demand {
            folder: folder.into(),
            priority,
            dependents,
            waiting,
        }
    }

    // [D] pure: the runner's own waiting starts join the hub's demand per folder: the highest priority, the most
    // dependents, the jobs of both
    #[test]
    fn the_local_starts_join_the_hubs_demand() {
        let hub = vec![d("a", Priority::P3, 1, 2)];
        let local = vec![d("a", Priority::P1, 0, 1), d("b", Priority::P4, 5, 1)];
        assert_eq!(
            joined(hub, local),
            vec![d("a", Priority::P1, 1, 3), d("b", Priority::P4, 5, 1)]
        );
    }
}

//! The results of builds, as the hub sees them (docs/develop/hub.md, "Runners: the queue"; the rules are
//! [`forseti::needs`]): which results each runner must keep, which build a check may use in place of its own, and the build
//! that runs again when a result is lost before the jobs that need it started.
//!
//! The job graph is the one store: a job's spec names its result, and the needed set is read from the jobs that did not
//! end. What a runner says that it has ([`Remote::held`]) is a view of that link.

use super::*;
use forseti::needs::{self, Next, Past};
use forseti::results::{Gone, Name};

/// A build that a check uses in place of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Built {
    pub job: String,
    /// When it ended.
    pub at: u64,
    /// The runner that has its results.
    pub on: String,
}

/// Whether a refusal is for the result that the job starts from: the job then waits for a new build or ends, so the
/// runner is not held off for it.
pub(super) fn of_the_start(why: &WaitReason) -> bool {
    matches!(
        why,
        WaitReason::ResultGone { .. } | WaitReason::ResultOfOtherTree { .. }
    )
}

/// The results that JOB starts from: one for each output that it declares.
fn names_of(job: &QJob) -> Vec<Name> {
    let derived = &job.spec.derived;
    let Some(from) = &derived.start_from else {
        return vec![];
    };
    let outputs = derived.outputs.iter();
    outputs.map(|o| Name::new(&from.job, &o.name)).collect()
}

/// Whether JOB did not start: it can still wait for another build.
fn waits_to_start(job: &QJob) -> bool {
    matches!(job.phase, Phase::Ready { .. } | Phase::Held(_))
}

impl Queue {
    /// The results that no runner may evict now.
    pub(super) fn needed_results(st: &Core) -> BTreeSet<Name> {
        let jobs = st.store.live_arcs();
        let named: Vec<(Name, bool)> = jobs
            .iter()
            .flat_map(|j| {
                let ended = j.phase.ended().is_some();
                names_of(j).into_iter().map(move |n| (n, ended))
            })
            .collect();
        needs::needed(named.iter().map(|(n, ended)| (n, *ended)))
    }

    /// RUNNER hears the results it must keep, when they are not those it was last told on this link. Its caller looked that
    /// the runner said hello ([`Queue::send_pins`]).
    pub(super) fn send_results(st: &mut Core, runner: &str) {
        let needed = Self::needed_results(st);
        let Some(r) = st.runners.get_mut(runner) else {
            return;
        };
        if r.needed_told.as_ref() == Some(&needed) {
            return;
        }
        r.session.send(Frame::Results {
            needed: needed.iter().cloned().collect(),
        });
        r.needed_told = Some(needed);
    }

    /// The build that a check may use in place of its own: the newest one of the whole input key KEY that passed and whose
    /// result a runner says that it has. No unit pass and no commit answers here.
    pub(super) fn built_in(&self, st: &mut Core, key: &str) -> Option<Built> {
        let mut held: Vec<(Name, String, String, u64)> = vec![];
        for (runner, r) in &st.runners {
            for h in r.held.iter().filter(|h| h.key == key) {
                let job = st.store.record(&h.name.job);
                let end = job.as_ref().and_then(|j| j.phase.ended());
                if let Some(end) = end.filter(|e| jb::passed(&e.verdict)) {
                    held.push((h.name.clone(), h.key.clone(), runner.clone(), end.at));
                }
            }
        }
        let past = held
            .iter()
            .map(|(name, key, _, at)| Past { name, key, at: *at });
        let name = needs::built_whole(past, key)?.clone();
        let (_, _, on, at) = held.iter().find(|h| h.0 == name)?;
        Some(Built {
            job: name.job.clone(),
            at: *at,
            on: on.clone(),
        })
    }

    /// Job ID, which a runner refused for WHY, when that is for the result it starts from: a lost result is built again, and
    /// a result of other files ends the job, since no other build of the same files helps it.
    pub(super) fn start_refused(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        id: &str,
        why: &WaitReason,
        now: u64,
        out: &mut Vec<Outcome>,
    ) {
        match why {
            WaitReason::ResultGone { name, why } => {
                self.result_lost(b, st, &name.job, *why, now, out);
            }
            WaitReason::ResultOfOtherTree { .. } => {
                let ev = jb::Event::BuildLost {
                    why: words::wait_text(why),
                };
                let fx = st.apply(id, ev, now);
                self.carry(b, st, fx, None, now, out);
            }
            _ => {}
        }
    }

    /// Runner NAME left the fleet: the results that waiting jobs start from there are lost.
    pub(super) fn results_removed(&self, b: &saman::Blocking, st: &mut Core, name: &str, now: u64) {
        let on_it = |j: &Arc<QJob>| {
            let on = j.place.start_on.as_ref().and_then(|s| s.on.as_deref());
            let from = j.spec.derived.start_from.as_ref()?;
            (on == Some(name) && waits_to_start(j)).then(|| from.job.clone())
        };
        let lost: BTreeSet<String> = st.store.live_arcs().iter().filter_map(on_it).collect();
        let mut out = vec![];
        for job in lost {
            self.result_lost(b, st, &job, Gone::NoMachine, now, &mut out);
        }
        st.outbox.extend(out);
    }

    /// For each runner that refused job ID for its disk: the results there that no pass may remove, and the jobs that need
    /// them. Their ends free the disk.
    pub(super) fn disk_of_results(st: &Core, id: &str) -> Vec<String> {
        let low = |r: &&Remote| {
            matches!(
                r.busy_held.get(id),
                Some(WaitReason::DiskFloorStop { .. } | WaitReason::DiskNeed { .. })
            )
        };
        let jobs = st.store.live_arcs();
        let mut lines = vec![];
        for (name, r) in st.runners.iter().filter(|(_, r)| low(r)) {
            let needs = |j: &&Arc<QJob>| {
                j.phase.ended().is_none()
                    && names_of(j)
                        .iter()
                        .any(|n| r.held.iter().any(|h| h.name == *n))
            };
            let users: Vec<&Arc<QJob>> = jobs.iter().filter(needs).collect();
            let results: BTreeSet<Name> = users.iter().flat_map(|j| names_of(j)).collect();
            if !results.is_empty() {
                lines.push(format!(
                    "no disk on {name}: the results of builds that jobs need stay ({} for {} jobs)",
                    results.len(),
                    users.len()
                ));
            }
        }
        lines
    }

    /// The line of runner NAME when its disk is under its stop floor, with what holds the most there at NOW.
    pub(super) fn low_disk(st: &Core, name: &str, now: u64) -> Option<String> {
        let room = st.runners.get(name)?.ready.as_ref()?.disk?;
        super::super::disk::low_line(room, st.disk.view(Some(name), now).first())
    }

    /// Why runner NAME never takes JOB, its missing features included. A runner that no probe described is taken to have
    /// them.
    fn never_runs(&self, st: &Core, name: &str, job: &QJob) -> Option<WaitReason> {
        let r = st.runners.get(name)?;
        let of = Self::forseti_job(job);
        let features = match r.probed {
            true => {
                super::place::advertised(&r.features, &r.r.enabled, &of.spec.project, r.r.trust)
            }
            false => of.spec.features.clone(),
        };
        let send = job.place.send.forseti(self.local_takes_jobs(st));
        let frozen = st.frozen(job);
        let ahead = frozen.as_deref().map_or(0, Frozen::commits_not_on_origin);
        Self::never_takes(st, (&of, job), name, features, send, ahead)
    }

    /// For each runner, whether every job that waits for the result of BUILD can run there, or the first reason against it.
    /// Empty when no job waits for it, and when no runner can take the build and all of them: such a build runs anywhere,
    /// since it may still serve some of the jobs.
    pub(super) fn where_its_jobs_run(
        &self,
        st: &Core,
        build: &QJob,
    ) -> BTreeMap<String, Result<(), WaitReason>> {
        if build.spec.derived.result_key.is_empty() {
            return BTreeMap::new();
        }
        let jobs = st.store.live_arcs();
        let users: Vec<&Arc<QJob>> = jobs.iter().filter(|j| j.starts_from(&build.id)).collect();
        if users.is_empty() {
            return BTreeMap::new();
        }
        let each: BTreeMap<String, Result<(), WaitReason>> = st
            .runners
            .keys()
            .map(|name| {
                let against = users.iter().find_map(|j| self.never_runs(st, name, j));
                (name.clone(), against.map_or(Ok(()), Err))
            })
            .collect();
        let both = |(name, ok): (&String, &Result<(), WaitReason>)| {
            ok.is_ok() && self.never_runs(st, name, build).is_none()
        };
        match each.iter().any(both) {
            true => each,
            false => BTreeMap::new(),
        }
    }

    /// Each job that waits for a result on a machine that can never take it, while another machine could take both the job
    /// and its build: the result is lost for it, and the build runs again there. With no such machine the job waits, and
    /// says why.
    pub(super) fn wrong_machines(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        now: u64,
        out: &mut Vec<Outcome>,
    ) {
        let misplaced = |j: &Arc<QJob>| {
            let start = j.place.start_on.as_ref().filter(|_| waits_to_start(j))?;
            let on = start.on.as_deref()?;
            self.never_runs(st, on, j)?;
            let build = QJob {
                spec: start.build.spec.clone(),
                place: start.build.place.clone(),
                ..(**j).clone()
            };
            let other = st.runners.keys().any(|n| {
                n != on
                    && self.never_runs(st, n, j).is_none()
                    && self.never_runs(st, n, &build).is_none()
            });
            let from = j.spec.derived.start_from.as_ref()?;
            other.then(|| from.job.clone())
        };
        let lost: BTreeSet<String> = st.store.live_arcs().iter().filter_map(misplaced).collect();
        for job in lost {
            self.result_lost(b, st, &job, Gone::WrongMachine, now, out);
        }
    }

    /// The result of job LOST is lost for WHY: each job that starts from it and did not start waits for one new build, a
    /// job of its check. A job that lost its result too often ends `infra` with each reason. A job that runs has its files
    /// and keeps its name.
    fn result_lost(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        lost: &str,
        why: Gone,
        now: u64,
        out: &mut Vec<Outcome>,
    ) {
        let again = needs::again_id(lost);
        let jobs = st.store.live_arcs();
        let waiting: Vec<Arc<QJob>> = jobs
            .into_iter()
            .filter(|j| waits_to_start(j) && j.starts_from(lost))
            .collect();
        for j in waiting {
            let mut all = j.place.start_on.as_ref().map_or(vec![], |s| s.lost.clone());
            all.push(why);
            let limit = st.settings_of(LOCAL, j.place.sizing.as_ref());
            let next = needs::after_loss(&all, limit.build_again_max);
            let entered = match next {
                Next::Again { .. } => self.build_again(b, st, &j, &again, now),
                Next::Infra { why } => Err(why),
            };
            let ev = match entered {
                Ok(()) => {
                    tracing::info!(
                        "runners: job {}: the result of {lost} is lost ({}): {again} builds it again",
                        j.id,
                        why.text()
                    );
                    st.store.build_again(&j.id, lost, &again);
                    jb::Event::BuildAgain {
                        lost: lost.to_string(),
                        again: again.clone(),
                        why,
                    }
                }
                Err(why) => jb::Event::BuildLost { why },
            };
            let fx = st.apply(&j.id, ev, now);
            self.carry(b, st, fx, None, now, out);
            // the new build may have ended already, for a job that was refused first: this one hears that end now
            if let Some(ev) = st.store.record(&again).as_ref().and_then(need_ended) {
                let fx = st.apply(&j.id, ev, now);
                self.carry(b, st, fx, None, now, out);
            }
        }
        // the names changed
        Self::send_pins_all(st);
        st.ask_place();
    }

    /// Job AGAIN, the build that J starts from, is under way or its result is there: it enters the queue when it is not. Err:
    /// why it cannot be built.
    fn build_again(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        j: &QJob,
        again: &str,
        now: u64,
    ) -> Result<(), String> {
        if let Some(was) = st.store.record(again) {
            let held = |r: &Remote| r.held.iter().any(|h| h.name.job == again);
            match was.phase.ended() {
                None => return Ok(()),
                Some(e) if jb::passed(&e.verdict) && st.runners.values().any(held) => return Ok(()),
                // its result went too, or it is of an earlier check: it runs one time more under its id
                Some(_) => {}
            }
        }
        let start = j.place.start_on.as_ref();
        let build = &start
            .ok_or("the hub does not know the build that it starts from")?
            .build;
        let inputs = st.frozen(j).map(|f| (*f).clone());
        let mut spec = build.spec.clone();
        // what the build needed passed before the first build
        spec.needs.clear();
        let place = Placement {
            needs: vec![],
            ..build.place.clone()
        };
        let s = Submit {
            id: again.to_string(),
            session: build.session.clone(),
            own: build.own,
            spec,
            place,
            pending: build.pending.clone(),
            inputs,
        };
        match self.enter_in(b, st, s, now) {
            true => Ok(()),
            false => Err(format!("the build {again} did not enter the queue")),
        }
    }
}

/// What a job that needs JOB hears when JOB ended already; none while it goes on.
fn need_ended(job: &QJob) -> Option<jb::Event> {
    let end = job.phase.ended()?;
    Some(jb::Event::NeedEnded {
        job: job.id.clone(),
        verdict: end.verdict.clone(),
        no_tree: job.no_tree(),
        ran_on: end.runner().map(String::from),
    })
}

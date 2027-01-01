use super::*;
use crate::runners::artifact::store::USER_PIN;
use sleipnir::sync::outputs::{Lend, Pick, StartFact};

/// The phase histories of jobs, by job ID, as the writer read them ([`jb::Store::histories_later`]).
pub(super) type Histories = BTreeMap<String, Vec<crate::runners::job::store::JobEvent>>;

/// What the owner reads for `jobs/checks` ([`Queue::checks_in`]).
pub(super) struct ChecksRead {
    /// The jobs as the owner has them.
    pub jobs: Arc<BTreeMap<String, jb::store::Entry>>,
    /// The usual seconds of a stage by name, from its history.
    pub usual: BTreeMap<String, f64>,
    /// `(ran, total)` of each running job whose tool says its total.
    pub progress: BTreeMap<String, (u32, u32)>,
}

/// The `jobs why` line of attempt N's `lend` fact, as its runner's result carries it (the runner's `outputs::Lend`): the
/// folders it lent with their warmth and the rule that chose each, or why it lent none. A shape it does not know is shown
/// as it is, never dropped.
pub(super) fn lend_line(n: u32, lend: &Lend) -> String {
    let pick = |p: Pick| match p {
        Pick::Stage => "the folder of its stage closest to its source",
        Pick::Free => "a folder no stage claimed",
        Pick::New => "a new folder",
    };
    // the word the wire has for a reason
    let word = |v: serde_json::Result<Value>| {
        v.ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_else(|| "?".into())
    };
    let text = match lend {
        Lend::Lent { folders, .. } => folders
            .iter()
            .map(|f| {
                format!(
                    "{} {} ({}; {}{}{})",
                    f.output,
                    f.folder,
                    if f.warm { "warm" } else { "cold" },
                    match &f.seeded_from {
                        Some(from) => format!("{}, a copy of {from}", pick(f.pick)),
                        None => pick(f.pick).to_string(),
                    },
                    match f.distance {
                        Some(0) => "; built from the same files".to_string(),
                        Some(1) => "; 1 file differs from what it was built from".to_string(),
                        Some(n) => format!("; {n} files differ from what it was built from"),
                        None => String::new(),
                    },
                    match f.pruned_bytes {
                        Some(n) if n > 0 =>
                            format!("; freed {} MiB of units it did not use", n >> 20),
                        _ => String::new(),
                    }
                )
            })
            .collect::<Vec<_>>()
            .join(", "),
        Lend::NotPooled { reason } => {
            format!("not pooled: {}", word(serde_json::to_value(reason)))
        }
        Lend::Private { reason } => format!(
            "built in folders of its own (it started cold): {}",
            word(serde_json::to_value(reason))
        ),
        Lend::Started { outputs } => {
            let line = |s: &StartFact| {
                let Some(from) = &s.from else {
                    return format!("{} started empty", s.output);
                };
                let differ = match s.distance {
                    Some(0) => "built from the same files".to_string(),
                    Some(1) => "1 file differs".to_string(),
                    Some(n) => format!("{n} files differ"),
                    None => "how many files differ is not known".to_string(),
                };
                let parts = match s.parts {
                    0 => "a copy".to_string(),
                    1 => "1 part".to_string(),
                    n => format!("{n} parts"),
                };
                format!("{} starts from {from}, {differ} ({parts})", s.output)
            };
            outputs.iter().map(line).collect::<Vec<_>>().join(", ")
        }
    };
    format!("attempt {n} outputs: {text}")
}

/// The checks and `jobs` views of the queue (docs/develop/hub.md, "Runners: checks").
impl Queue {
    /// Calls CB with every check that ends, once, when its last stage's row is final.
    pub fn on_check_ended(&self, cb: CheckEndedCb) {
        saman::lock(&self.check_cb).push(cb);
    }

    /// Every commit to the job store is published on BUS ([`jb::Store::publish_to`]).
    pub fn on_job_change(&self, bus: straumr::Bus) {
        // kept: a store that is opened again after a rebuild publishes there too
        *saman::lock(&self.bus) = Some(bus.clone());
        // runs at once, before the restore: the hub's start registers it
        self.setup_tell(move |_, _, st| st.store.publish_to(bus));
    }

    /// The checks that ended and were not told yet (the store's outbox), told to their callbacks and returned, then
    /// acknowledged: one that dies between is told again at the next start. A stage's log is the job's own. The tests'
    /// call, which tells in one step what the job layer tells in two ([`Queue::untold_ends`], [`Queue::told`]).
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn take_check_ends_in(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
    ) -> Vec<runstav::methods::runners::CheckEnded> {
        let mut ends = st.store.untold();
        self.name_logs(b, &mut ends);
        self.fire_check_ends(&ends);
        for e in &ends {
            if let Err(err) = st.store.told(&e.check) {
                tracing::warn!(
                    "runners: check {}: its end is not acknowledged: {}",
                    e.check,
                    err.message()
                );
            }
        }
        ends
    }

    /// Each stage of ENDS that names no log gets its job's own.
    fn name_logs(&self, b: &saman::Blocking, ends: &mut [runstav::methods::runners::CheckEnded]) {
        for e in ends {
            for s in &mut e.stages {
                if s.log.is_none() {
                    s.log = self.job_log(b, &s.job);
                }
            }
        }
    }

    /// The checks that ended and were not told yet and are not in SENT: the owner thread's look, which adds them to SENT
    /// (the job layer tells their callbacks off the owner, [`Queue::fire_check_ends`], then [`Queue::told`]).
    pub(super) fn untold_ends(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        sent: &mut BTreeSet<String>,
    ) -> Vec<runstav::methods::runners::CheckEnded> {
        let mut ends = st.store.untold();
        ends.retain(|e| sent.insert(e.check.clone()));
        self.name_logs(b, &mut ends);
        ends
    }

    /// The checks that ended and whose end is not told yet ([`Queue::told`]), as the job store holds them.
    pub async fn check_ends(&self) -> villa::Result<Vec<runstav::methods::runners::CheckEnded>> {
        self.ask_owner(|b, q, st| {
            let mut ends = st.store.untold();
            q.name_logs(b, &mut ends);
            ends
        })
        .await
    }

    /// ENDS told to every callback of [`Queue::on_check_ended`].
    pub fn fire_check_ends(&self, ends: &[runstav::methods::runners::CheckEnded]) {
        if ends.is_empty() {
            return;
        }
        let cbs = saman::lock(&self.check_cb);
        for e in ends {
            for cb in cbs.iter() {
                cb(e);
            }
        }
    }

    /// Job JOB's log file as the hub holds it, when there is one: what a stage's end names, read from the folder, never
    /// kept.
    fn job_log(&self, b: &saman::Blocking, job: &str) -> Option<String> {
        let log = self.exec_root.join(job).join("log");
        eitri::fs::present(b, &log).then(|| log.display().to_string())
    }

    /// Job JOB's returned files as the hub holds them (`outputs/` of its folder), when it has any: what a stage's end names
    /// besides its log, read from the folder, never kept.
    fn job_outputs(&self, b: &saman::Blocking, job: &str) -> Option<String> {
        let dir = self.exec_root.join(job).join("outputs");
        eitri::fs::present(b, &dir).then(|| dir.display().to_string())
    }

    /// What job JOB of stage STAGE returned that is not where the user looks for it, a line each: what was over its limit and
    /// so did not come to the hub, and a patch that waits for a review. A stage that passed says it in its result.
    fn not_here(&self, b: &saman::Blocking, stage: &str, job: &str) -> Vec<String> {
        let dir = self.exec_root.join(job);
        let read =
            |what, ext| eitri::fs::read_to_string(b, super::returned_file(&dir, what, ext)).ok();
        let stayed = ["patch", "outputs"].into_iter().filter_map(|what| {
            Some(format!(
                "{stage}: its {what} ({} bytes) did not come back: over the limit, it stayed on the runner",
                read(what, ".kept")?.trim()
            ))
        });
        let review = read("patch", ".review").map(|line| format!("{stage}: {line}"));
        stayed.chain(review).collect()
    }

    /// The job in flight with IDENTITY under ROLE: a job with that identity joins it. Its own priority goes up to RAISE
    /// when that is higher (through the one writer of `own`, [`Queue::set_own_in`]).
    pub(super) fn find_live_in(
        &self,
        st: &mut Core,
        identity: &str,
        role: forseti::Role,
        raise: forseti::Priority,
    ) -> Option<super::checks::LiveJob> {
        let live = super::checks::join(&st.in_flight(), identity, role)?;
        if st.job(&live.id).is_some_and(|j| j.own < raise) {
            self.set_own_in(st, &live.id, raise);
        }
        Some(live)
    }

    /// A check under way. REUSED are the stages a reused pass answered; the rest end as their jobs do in the store (a
    /// fast one may have ended already): a check with none left ends at once, and the store tells it from its outbox.
    pub(super) fn open_check_in(
        &self,
        st: &mut Core,
        rec: super::checks::CheckRec,
        reused: BTreeMap<String, super::checks::JobEnd>,
    ) {
        let ctx = st.ctx_local(crate::clock::wall_secs() as u64);
        if let Err(e) = st.store.open_check(&rec, &reused, &ctx) {
            tracing::warn!("runners: check {}: {}", rec.check, e.message());
        }
    }

    /// `jobs/check-state`, first step on the owner: the writer reads the check after the commit of what the owner decided
    /// so far, and the jobs as they are now go with it (nothing is copied). The second step is [`Queue::check_state_from`].
    pub(super) fn check_state_in(
        &self,
        st: &mut Core,
        check: &str,
    ) -> (jb::Later<Option<jb::check::CheckView>>, jb::store::BothMaps) {
        (st.store.check_later(check), st.store.both())
    }

    /// `jobs/check-state`, second step (any thread): where CHECK stands, from what the writer read (FOUND) and the jobs as
    /// the owner had them (JOBS).
    pub(super) fn check_state_from(
        &self,
        b: &saman::Blocking,
        st: &Core,
        jobs: &jb::store::BothMaps,
        check: &str,
        found: Option<jb::check::CheckView>,
    ) -> Option<runstav::methods::runners::CheckState> {
        use runstav::methods::runners::{CheckState, NOT_RUN, StageState, Verdict};
        // where a job stands, from what the store keeps of it: no record of an ended job is unpacked
        let phase_of = |id: &str| {
            jobs.0
                .get(id)
                .map(|e| e.job.phase.clone())
                .or_else(|| saman::lock(&jobs.1).get(id).map(|(_, g)| g.phase.clone()))
        };
        let live = |id: &str| {
            jobs.0
                .get(id)
                .map(|e| e.job.clone())
                .filter(|j| j.phase.ended().is_none())
        };
        // a stage that did not run because its tree does not compile: who found that, while the store keeps its job
        let not_run = |id: &str| {
            let phase = phase_of(id)?;
            let (stage, _) = phase.ended()?.not_run()?;
            Some(format!(
                "{NOT_RUN}: the tree does not compile (stage `{stage}`)"
            ))
        };
        // the stage's word: a red that was its time box running out says so
        let state_of = |id: &str, v: Verdict, why: Option<&forseti::Verdict>| match (v, why) {
            (Verdict::Pass, _) => "pass".to_string(),
            (Verdict::Fail, Some(forseti::Verdict::Timeout)) => "timeout".to_string(),
            (Verdict::Fail, _) => "fail".to_string(),
            (Verdict::Stopped, _) => not_run(id).unwrap_or_else(|| "stopped".to_string()),
            (Verdict::Infra, Some(w)) => format!("infra: {w}"),
            (Verdict::Infra, None) => "infra".to_string(),
        };
        // the check is the store's: its end once every stage ended, else how each stage stands
        let (rec, state, ends, warnings, phase_rows) = found?;
        let warned = |stage: &str, job: &str| {
            let mut lines = warnings.get(job).cloned().unwrap_or_default();
            lines.extend(self.not_here(b, stage, job));
            lines
        };
        let timed = |job: &str| phase_rows.get(job).cloned().unwrap_or_default();
        let from_ended = |e: &runstav::methods::runners::CheckEnded| CheckState {
            check: e.check.clone(),
            done: true,
            stages: e
                .stages
                .iter()
                .map(|s| StageState {
                    stage: s.stage.clone(),
                    job: s.job.clone(),
                    // how its job ended, while the store keeps it
                    state: state_of(
                        &s.job,
                        s.verdict,
                        phase_of(&s.job)
                            .and_then(|p| p.ended().map(|e| e.verdict.clone()))
                            .as_ref(),
                    ),
                    rc: Some(super::check::rc_text(s.verdict, None)),
                    log: s.log.clone().or_else(|| self.job_log(b, &s.job)),
                    outputs: self.job_outputs(b, &s.job),
                    needs_user: vec![],
                    warnings: warned(&s.stage, &s.job),
                    phases: timed(&s.job),
                })
                .collect(),
            ended: Some(e.clone()),
        };
        // the check is the store's: its end once every stage ended, else how each stage stands

        if let jb::check::CheckState::Ended(e) = &state {
            return Some(from_ended(e));
        }
        let stages = rec
            .stages
            .iter()
            .map(|s| {
                if let Some(end) = ends.get(&s.job).cloned().flatten() {
                    let row = super::checks::stage_row(s, &end);
                    return StageState {
                        stage: s.stage.clone(),
                        job: s.job.clone(),
                        state: state_of(&s.job, row.verdict, Some(&end.verdict)),
                        rc: Some(super::check::rc_text(row.verdict, None)),
                        // an ended stage's log is readable while the check goes on (`--out` copies it at once)
                        log: row.log,
                        outputs: self.job_outputs(b, &s.job),
                        needs_user: vec![],
                        warnings: warned(&s.stage, &s.job),
                        phases: timed(&s.job),
                    };
                }
                let state = match live(&s.job) {
                    Some(j) if j.phase.queued() => format!("queued: {}", waits(&j.phase)),
                    Some(j) => format!(
                        "running on {}",
                        j.phase
                            .site()
                            .map(|s| s.name().to_string())
                            .unwrap_or_default()
                    ),
                    // it ended and its end is on its way to the check
                    None => "ending".to_string(),
                };
                StageState {
                    stage: s.stage.clone(),
                    job: s.job.clone(),
                    state,
                    rc: None,
                    log: None,
                    outputs: None,
                    needs_user: self.needs_user_in(st, &s.job),
                    warnings: vec![],
                    phases: timed(&s.job),
                }
            })
            .collect();
        Some(CheckState {
            check: check.to_string(),
            done: false,
            stages,
            ended: None,
        })
    }

    /// `jobs/checks`, first step on the owner: the writer lists the checks after the commit of what the owner decided so
    /// far; the jobs as they are now, each running stage's test counts and each stage's usual time go with it. The second
    /// step is [`Queue::checks_from`].
    pub(super) fn checks_in(
        &self,
        st: &mut Core,
        limit: usize,
    ) -> (jb::Later<Vec<jb::check::Listed>>, ChecksRead) {
        let progress = st
            .store
            .live()
            .into_iter()
            .filter_map(|j| {
                let p = st.live.tests(&j.id)?;
                Some((j.id.clone(), (p.ran, p.total?)))
            })
            .collect();
        // the usual time of each stage by name, from the last runs on every machine (none under three runs)
        let mut runs: BTreeMap<String, Vec<(u64, f64)>> = BTreeMap::new();
        for (key, machines) in &st.history {
            let Some(name) = key.split('\u{1f}').nth(2) else {
                continue;
            };
            if !key.contains("suite") {
                continue;
            }
            for rows in machines.values() {
                // a run that was paused says nothing of how long the stage takes
                let steady = rows.iter().filter(|r| !r.disturbed);
                runs.entry(name.to_string())
                    .or_default()
                    .extend(steady.map(|r| (r.at, r.wall_s)));
            }
        }
        let usual = runs
            .into_iter()
            .filter_map(|(n, r)| p50_minutes(&r).map(|m| (n, m * 60.0)))
            .collect();
        (
            st.store.listing_later(limit),
            ChecksRead {
                jobs: st.store.snapshot(),
                usual,
                progress,
            },
        )
    }

    /// `jobs/checks`, second step (any thread): the lines of the checks LISTED at NOW, open ones first, then the last
    /// LIMIT ended ones.
    pub(super) fn checks_from(
        &self,
        read: &ChecksRead,
        listed: Vec<jb::check::Listed>,
        now: u64,
        limit: usize,
    ) -> Vec<runstav::methods::runners::CheckLine> {
        use jb::checks_list::{CheckIn, StageIn};
        use runstav::methods::runners::{StageWord, Verdict};
        let in_of = |l: &jb::check::Listed| -> CheckIn {
            let stage_in = |s: &jb::check::ListedStage| -> StageIn {
                let job = read.jobs.get(&s.job).map(|e| &*e.job);
                let (word, secs, progress) = match (&s.end, job) {
                    (Some((v, started, ended)), _) => (
                        match (s.reused, v) {
                            (true, _) => StageWord::Cached,
                            (_, Verdict::Pass) => StageWord::Pass,
                            (_, Verdict::Fail | Verdict::Stopped) => StageWord::Red,
                            (_, Verdict::Infra) => StageWord::RedInfra,
                        },
                        (!s.reused).then(|| ended.saturating_sub(*started) as f64),
                        None,
                    ),
                    (None, Some(j)) if j.phase.queued() => (
                        StageWord::Waiting,
                        read.usual
                            .get(&s.stage)
                            .copied()
                            .or_else(|| j.room.as_ref().map(|r| r.expected_s).filter(|e| *e > 0.0)),
                        None,
                    ),
                    (None, Some(j)) => (
                        StageWord::Running,
                        Some(
                            now.saturating_sub(j.room.as_ref().map_or(j.submitted, |r| r.since))
                                as f64,
                        ),
                        read.progress.get(&s.job).copied(),
                    ),
                    // it ended and its end is on its way to the check
                    (None, None) => (StageWord::Running, None, None),
                };
                StageIn {
                    stage: s.stage.clone(),
                    job: Some(s.job.clone()),
                    word,
                    needs: s.needs.clone(),
                    secs,
                    progress,
                }
            };
            // the project file's pipeline in order, a stage the check did not ask for marked; a check an older hub wrote
            // has no pipeline: its asked stages are all there is
            let mut stages: Vec<StageIn> = vec![];
            for name in &l.rec.pipeline {
                match l.stages.iter().find(|s| &s.stage == name) {
                    Some(s) => stages.push(stage_in(s)),
                    None => stages.push(StageIn {
                        stage: name.clone(),
                        job: None,
                        word: StageWord::NotAsked,
                        needs: vec![],
                        secs: None,
                        progress: None,
                    }),
                }
            }
            for s in &l.stages {
                if !l.rec.pipeline.contains(&s.stage) {
                    stages.push(stage_in(s));
                }
            }
            let started = l
                .stages
                .iter()
                .filter_map(|s| match (&s.end, read.jobs.get(&s.job)) {
                    (Some((_, started, _)), _) => Some(*started),
                    (None, Some(e)) => Some(e.job.submitted),
                    (None, None) => None,
                })
                .min()
                .unwrap_or(0);
            let ended = (!l.open)
                .then(|| l.stages.iter().filter_map(|s| s.end.map(|e| e.2)).max())
                .flatten();
            CheckIn {
                check: l.rec.check.clone(),
                submitter: if l.rec.submitter.is_empty() {
                    "user".to_string()
                } else {
                    l.rec.submitter.clone()
                },
                project: l.rec.project.clone(),
                started,
                ended,
                stages,
            }
        };
        let checks = listed.iter().map(in_of).collect();
        jb::checks_list::choose(checks, limit)
            .iter()
            .map(jb::checks_list::line_of)
            .collect()
    }

    /// Jobs waiting at least ten minutes that were not said yet, once each.
    pub(super) fn wait_notices_in(&self, st: &mut Core, now: u64) -> Vec<super::checks::Notice> {
        let live = st.store.live();
        let waiting: Vec<(String, u64, String)> = live
            .iter()
            .filter(|j| j.phase.queued())
            .map(|j| (j.id.clone(), j.submitted, waits(&j.phase)))
            .collect();
        let mut out = st.checks.waited(&waiting, now);
        out.append(&mut st.stops);
        // the announcements: a wait's start, a change of its kind and every five minutes while it lasts (its history
        // is the store's phase history: nothing is kept here but what was said)
        for j in live.iter().filter(|j| j.phase.queued()) {
            let since = match &j.phase {
                Phase::Ready { since, .. } => *since,
                _ => j.submitted,
            };
            if let Some(line) = st.said.say(&j.id, &waits(&j.phase), since, now) {
                out.push(super::checks::Notice {
                    job: j.id.clone(),
                    text: line,
                });
            }
        }
        let ids: Vec<String> = waiting.into_iter().map(|w| w.0).collect();
        st.said.retain(&ids);
        out
    }

    /// Job ID's waits, as `jobs why` words them: read off its phase history in the store.
    fn wait_history(hist: &Histories, id: &str, now: u64) -> Vec<String> {
        let steps: Vec<(u64, Option<String>)> = hist
            .get(id)
            .map(|h| h.as_slice())
            .unwrap_or_default()
            .iter()
            .map(|e| (e.at, jb::render::waiting(&e.phase)))
            .collect();
        super::waits::history_lines(&super::waits::rows(&steps), now)
    }

    /// What the queue knows now, as the resource graph's facts ([`super::graph`]): who runs where and reserves what,
    /// who waits on whom, the images the jobs use and the disk items each machine holds.
    fn graph_facts(st: &Core) -> super::graph::Facts {
        use super::graph::{Facts, Kind, Running, WaitOn, Waiting};
        let mut by_machine: BTreeMap<String, Vec<(String, u64, Option<u64>)>> = BTreeMap::new();
        for r in st.local_running_now() {
            let until =
                (r.expected.minutes > 0.0).then(|| r.started + (r.expected.minutes * 60.0) as u64);
            by_machine
                .entry(LOCAL.to_string())
                .or_default()
                .push((r.id.0, r.reserve_mib, until));
        }
        for (machine, id, o) in st.on_runners() {
            let until = (o.expected_s > 0.0).then(|| o.since + o.expected_s as u64);
            by_machine
                .entry(machine)
                .or_default()
                .push((id.clone(), o.need_mib, until));
        }
        let mut f = Facts::default();
        let live = st.store.live_arcs();
        let stage_of = |id: &str| {
            live.iter()
                .find(|j| j.id == id)
                .map(|j| j.spec.name.clone())
        };
        for (machine, jobs) in &mut by_machine {
            jobs.sort();
            let ids: Vec<&str> = jobs.iter().map(|(id, _, _)| id.as_str()).collect();
            let slots = super::graph::slots(&st.graph, machine, &ids);
            for ((id, mib, until), slot) in jobs.iter().zip(slots) {
                f.running.push(Running {
                    job: id.clone(),
                    stage: stage_of(id),
                    runner: machine.clone(),
                    slot,
                    reserve_mib: *mib,
                    until: *until,
                });
            }
        }
        let biggest = by_machine
            .values()
            .flatten()
            .max_by_key(|(id, mib, _)| (*mib, id.clone()))
            .map(|(id, _, _)| id.clone());
        for j in live.iter().filter(|j| j.phase.queued()) {
            let text = waits(&j.phase);
            let on = match &j.phase {
                Phase::Held(Held::Needs(ids)) if !ids.is_empty() => WaitOn::Job(ids[0].clone()),
                Phase::Held(Held::StatePath { path, holder }) => WaitOn::Lease {
                    dir: path.display().to_string(),
                    holder: holder.clone(),
                },
                _ if text.contains("of memory") => match &biggest {
                    Some(h) => WaitOn::Memory { holder: h.clone() },
                    None => WaitOn::Resource(text.clone()),
                },
                _ => WaitOn::Resource(text.clone()),
            };
            f.waiting.push(Waiting {
                job: j.id.clone(),
                stage: Some(j.spec.name.clone()),
                on,
                reason: text,
            });
        }
        for j in &live {
            if let Some(img) = j.place.image_of(&j.spec) {
                f.uses.push((j.id.clone(), Kind::Image, img.to_string()));
            }
            // what a job that started uses: its caches and artifacts, and the output folders it holds
            if !j.phase.queued() {
                let spec = &j.spec;
                for c in &spec.derived.caches {
                    f.uses.push((j.id.clone(), Kind::Cache, c.name.clone()));
                }
                for a in spec.artifacts.iter() {
                    f.uses.push((j.id.clone(), Kind::Artifact, a.name.clone()));
                }
                for o in j.place.pack.iter().flat_map(|p| p.outputs.iter()) {
                    f.uses.push((j.id.clone(), Kind::Lease, o.clone()));
                }
            }
        }
        f.evicting = st.disk.open_orders();
        f
    }

    /// Looks at the graph now: every edge that appeared or went since the last look is one event, written to
    /// `graph_event` (migration 19), not kept in memory; the retention drops the old ones ([`jb::retention`]).
    pub(super) fn graph_tick_in(&self, st: &mut Core, now: u64) {
        self.graph_in(st, now);
    }

    /// [`Queue::graph_tick_in`] over ST, whose jobs are the store's memory.
    pub(super) fn graph_in(&self, st: &mut Core, now: u64) {
        // each part is compared by itself: only a machine whose items the register changed, so a job that changes
        // looks at no disk item
        let mut events = vec![];
        for machine in st.disk.take_changed() {
            let new = st.disk.item_ids(&machine);
            st.graph_disk_looked += new.len() as u64;
            let old = st.graph_stored.remove(&machine).unwrap_or_default();
            events.extend(super::graph::stored_diff(&machine, &old, &new, now));
            if !new.is_empty() {
                st.graph_stored.insert(machine, new);
            }
        }
        let facts = Self::graph_facts(st);
        if st.graph_facts.as_ref() != Some(&facts) {
            st.graph_built += 1;
            let new = super::graph::build(&facts);
            events.extend(super::graph::diff(&st.graph, &new, now));
            st.graph = new;
            st.graph_facts = Some(facts);
        }
        super::graph::in_diff_order(&mut events);
        st.graph_events += events.len() as u64;
        if events.is_empty() {
            return;
        }
        Self::persist(
            st,
            Box::new(move |c| {
                super::graph::save(c, &events)?;
                Ok(())
            }),
        );
    }

    /// One step of the prune P of `graph_event`, as a batch of its own; the next one is sent only after the commit of this
    /// one (the writer's message), behind what came to the writer meanwhile. So the table's size never holds the writer,
    /// and a stop waits for one step at most: the next run of the retention does the rest. The last step ends the
    /// retention: it writes RAN_AT, when that began, in its transaction (none: a part of it failed).
    pub(super) fn graph_prune_in(
        &self,
        st: &mut Core,
        mut p: super::graph::Prune,
        ran_at: Option<u64>,
    ) {
        let (done, stepped) = std::sync::mpsc::channel();
        Self::persist(
            st,
            Box::new(move |c| {
                let more = p.step(c, super::graph::PRUNE_ROWS)?;
                if let (false, Some(at)) = (more, ran_at) {
                    jb::retention::set_ran_at(c, at)?;
                }
                saman::delivered(done.send((p, more)), "a step of the graph's prune");
                Ok(())
            }),
        );
        let mail = self.mail.clone();
        st.store.on_writer(move |_| match stepped.try_recv() {
            Ok((p, true)) => mail.tell(Msg::Setup(Box::new(
                move |_b: &saman::Blocking, q: &Queue, st: &mut Core| {
                    q.graph_prune_in(st, p, ran_at)
                },
            ))),
            Ok((p, false)) => {
                tracing::info!(
                    graph_events = p.taken(),
                    "runners: the job store's retention of the graph's events ran"
                );
            }
            Err(e) => tracing::warn!("runners: a step of the graph's prune gave no answer: {e}"),
        });
    }

    /// This machine's switches ([`LocalRunner`]): the ones given in P are set (`heavy_for_min` 0 clears its own), then
    /// all of them are returned as they stand at NOW. Nothing given only reads. The registry's record
    /// of this machine is the one store of them (`Registry::switch` writes it first); the runner's atomics are its copy,
    /// which admission reads.
    pub(super) fn switches_in(
        &self,
        st: &mut Core,
        p: &runstav::methods::runners::SwitchParams,
        now: u64,
    ) -> runstav::methods::runners::Switches {
        if let Some(b) = p.battery_ok {
            self.local.set_battery_ok(b);
        }
        if let Some(m) = p.heavy_for_min {
            self.local
                .set_heavy_until((m > 0).then(|| now + u64::from(m) * 60));
        }
        if let Some(on) = p.jobs {
            self.local.set_jobs_on(on);
        }
        let (battery_ok, until) = self.local.switches();
        if p.battery_ok.is_some() || p.heavy_for_min.is_some() || p.jobs.is_some() {
            self.send_rules(st, LOCAL);
            // the switches are the local runner's atomics, which no fingerprint of the state sees
            st.ask_place();
        }
        // jobs on again is an event of this runner's health: it was not checked while they were off
        if p.jobs == Some(true) {
            self.check_now_in(st, LOCAL);
        }
        // the machine's role and its current mode: its own runner's last state frame (none before its first)
        let control = st
            .runners
            .get(LOCAL)
            .and_then(|r| r.ready.as_ref())
            .map(|rd| frame_control(&rd.state));
        runstav::methods::runners::Switches {
            battery_ok,
            jobs: self.local.jobs_on(),
            heavy_until: until.filter(|u| *u > now),
            control,
        }
    }

    /// The switches of runner NAME as they stand, to its `serve` (a `rules` frame: its admission follows them, as the
    /// in-place path's does here): its battery pause, and for this machine the laptop-only mode's end. A change of the
    /// switches is a change of that runner's state: what it refused for a reason that did not end by itself is offered
    /// to it again ([`Queue::never_may_end`]).
    pub(super) fn send_rules(&self, st: &mut Core, name: &str) {
        let (battery_ok, heavy_until) = if name == LOCAL {
            self.local.switches()
        } else {
            (!st.battery_paused.contains(name), None)
        };
        Self::never_may_end(st, name);
        if let Some(r) = st.runners.get(name) {
            r.session.send(Frame::Rules {
                battery_ok,
                heavy_until,
            });
        }
    }

    /// The graph now. A past time is the store's ([`Queue::graph_at`]).
    pub(super) fn graph_now_in(&self, st: &mut Core) -> super::graph::Graph {
        super::graph::with_stored(&st.graph, &st.graph_stored)
    }

    /// The progress guard stopped job ID (WHY: `stuck (stall)`) and kept its report at REPORT: one hub notice says so
    /// (the shell's `__DRGNX_NOTIFY__` of slot-guard stops), taken with the wait notices ([`Queue::wait_notices`]).
    pub(super) fn guard_stop_in(
        &self,
        st: &mut Core,
        id: &str,
        why: &str,
        report: &std::path::Path,
    ) {
        st.stops.push(super::checks::Notice {
            job: id.to_string(),
            text: format!(
                "job {id} was stopped: {why}; the report is at {}",
                report.display()
            ),
        });
    }

    /// The progress guard's reading of local job ID (none: it is no longer under the guard): `jobs --once` shows it
    /// under the local machine.
    pub(super) fn set_guard_line_in(&self, st: &mut Core, id: &str, line: Option<String>) {
        match line {
            Some(l) => st.guards.insert(id.to_string(), l),
            None => st.guards.remove(id),
        };
    }

    /// The wait history lines of job ID, for `jobs why`, and a note when it started on battery.
    pub(super) fn wait_lines_in(
        &self,
        st: &mut Core,
        id: &str,
        record: Option<&QJob>,
        now: u64,
        hist: &Histories,
    ) -> Vec<String> {
        let mut lines = Self::wait_history(hist, id, now);
        if self.local.ran_on_battery(id) {
            lines.push("ran on battery (battery_ok is set)".to_string());
        }
        lines.extend(record.map_or_else(Vec::new, |q| Self::sizing_lines(st, q)));
        lines.extend(Self::disk_of_results(st, id));
        // the job's own record of each attempt's outputs (the attempts' map forgets an attempt at its end)
        if let Some(j) = record {
            let mut lends: Vec<_> = j.lends.iter().collect();
            lends.sort_by_key(|(n, _)| *n);
            lines.extend(lends.into_iter().map(|(n, v)| lend_line(*n, v)));
            // the phase times: the hub's own rows from the phase history, then its runner's from the job's end
            let events = hist.get(id).map(|h| h.as_slice()).unwrap_or_default();
            lines.extend(jb::phase_rows::lines(events, j.phase.ended(), now));
        }
        lines
    }

    /// The lines of `jobs why` for job ID's sizing (design §10): its key's estimate and where it came from, the need,
    /// the settle rule of a key with no rows, the warm mode and its record, and the `oom` attempts (with the end when the
    /// machine could not give more).
    pub(super) fn sizing_lines(st: &Core, q: &QJob) -> Vec<String> {
        use forseti::why;
        if q.kind == jb::Kind::Canary {
            return vec![];
        }
        // a job that has no machine yet is judged on the runner where it may start with the smaller figure (this machine at
        // a tie): its history there is what an offer to it reads
        let machine = match q.phase.site() {
            Some(s) => s.name().to_string(),
            None => st
                .runners
                .keys()
                .max_by_key(|name| (st.pause_swap_of(name), *name == LOCAL))
                .cloned()
                .unwrap_or_else(|| LOCAL.to_string()),
        };
        // the one estimate: the figure an offer to that machine carries, so the need line is the grant's reserve
        let project = q.place.sizing.as_ref();
        let mut basis = st.basis_on(&q.spec, project, &machine, q.evictions);
        let oomed = !q.oom_grants.is_empty();
        let (estimate, from) = st.estimate_from(&q.spec, project, &machine, q.evictions, oomed);
        basis.estimate = estimate;
        let run = match basis.mode {
            forseti::WarmMode::Warm => forseti::estimate::RunMode::Warm,
            forseti::WarmMode::Cold { .. } => forseti::estimate::RunMode::Cold,
        };
        let swap = st.pause_swap_of(&machine);
        let alike = basis
            .estimate
            .mem_p95_mib
            .filter(|_| from == forseti::estimate::UsualFrom::Alike);
        let mut lines = vec![
            alike.map_or_else(|| why::estimate_line(&basis.estimate, run), why::alike_line),
            why::need_line(&basis.estimate, from, q.spec.mem_mib.min, swap),
        ];
        lines.extend(why::no_rows_line(&basis.estimate).map(String::from));
        lines.extend(why::warm_lines(&basis.mode));
        let end = match &q.phase {
            Phase::Ended(e) => match &e.how {
                jb::How::Oom(end) => Some(end),
                _ => None,
            },
            _ => None,
        };
        lines.extend(why::oom_lines(&q.oom_grants, end));
        if q.evictions > 0 {
            lines.push(format!(
                "evictions: {} (shed by its runners); after {} (evict-max) no runner sheds it again",
                q.evictions, basis.settings.evict_max
            ));
        }
        lines
    }

    /// `jobs/why`: what job ID waits for, and what that waits for, to the end of the chain.
    pub(super) fn why_in(
        &self,
        st: &mut Core,
        id: &str,
        hist: &Histories,
    ) -> Vec<runstav::methods::runners::WhyStep> {
        let view = |j: &str| -> Option<super::checks::JobView> {
            // a job set aside at the start: the end of the chain, with the reason
            if let Some(why) = st.store.unread(j) {
                return Some(super::checks::JobView {
                    text: format!("set aside: {why}; its rows stay in the job store"),
                    needs: vec![],
                    eta_s: None,
                });
            }
            let q = st.job(j)?;
            let needs: Vec<String> = match &q.phase {
                Phase::Held(Held::Needs(ids)) => ids.clone(),
                _ => vec![],
            };
            let machine = q.phase.site().map(|s| s.name().to_string());
            let text = match (&machine, needs.first()) {
                (None, Some(n)) => format!("waits for job {n}"),
                (None, None) => Self::wait_words(st, &q),
                (Some(m), _) => format!("runs on {m}"),
            };
            let joined = q
                .place
                .pack
                .as_ref()
                .and_then(|p| super::checks::join(&st.in_flight(), &p.identity, p.role))
                .filter(|l| l.id != q.id);
            let text = match joined {
                Some(l) => format!("{text} ({})", l.joined_line()),
                None => text,
            };
            // the waits it had before and has now (its phase history)
            let waits = Self::wait_history(hist, j, crate::clock::wall_secs() as u64);
            let text = if waits.is_empty() {
                text
            } else {
                format!("{text} [{}]", waits.join("; "))
            };
            let eta_s = machine
                .as_deref()
                .map(|m| st.expected_on(&q.spec, m).minutes)
                .filter(|m| *m > 0.0)
                .map(|m| (m * 60.0) as u64);
            Some(super::checks::JobView { text, needs, eta_s })
        };
        super::checks::why(id, &view)
    }

    /// The job store's place on the change bus ([`Queue::jobs_cursor`]).
    pub(super) fn jobs_cursor_in(&self, st: &mut Core) -> straumr::Cursor {
        straumr::Cursor {
            store: straumr::StoreId::from(jb::STORE),
            instance_id: st.store.instance_id(),
            version: st.store.version(),
        }
    }

    /// `jobs/status`'s machine block: each machine's memory, reservations, pressure, island and disk.
    pub(super) fn machine_block_in(
        &self,
        st: &mut Core,
        now: u64,
    ) -> Vec<runstav::methods::runners::MachineLine> {
        use runstav::methods::runners::MachineLine;
        let disks = self.disk_view_in(st, None, now);
        let disk_of = |name: &str| -> Vec<(String, u64)> {
            disks
                .iter()
                .filter(|d| d.machine == name)
                .flat_map(|d| {
                    d.classes
                        .iter()
                        .map(|c| (c.kind.name().to_string(), c.bytes))
                })
                .collect()
        };
        // the filesystem's allocation: no shortage and no wait comes from it
        let notes_of = |name: &str| -> Vec<String> {
            let mut notes: Vec<String> = disks
                .iter()
                .filter(|d| d.machine == name)
                .filter_map(|d| d.btrfs_unallocated)
                .map(|b| {
                    let gib = b as f64 / (1u64 << 30) as f64;
                    format!("btrfs: {gib:.1} GiB unallocated")
                })
                .collect();
            // the parts of build results, each with its size and idle time
            for d in disks.iter().filter(|d| d.machine == name) {
                notes.extend(super::disk::pool_lines(d, now));
                // a budget that nothing may be removed for: the pass took no live item, what holds the rest, and the
                // biggest part of a result (what the user may remove)
                if let Some(q) = &d.quota_short {
                    let pool = q.pool.as_ref().map_or(String::new(), |f| {
                        format!(
                            "; the biggest part of a build result is {} ({:.1} GB)",
                            f.id,
                            f.bytes as f64 / 1e9
                        )
                    });
                    notes.push(format!(
                        "{} is not met ({:.1} GB over) and no live item was removed for it: {} ({:.1} GB) stays: {}{pool}",
                        q.budget.words(),
                        q.over as f64 / 1e9,
                        q.holder,
                        q.holder_bytes as f64 / 1e9,
                        q.held_by.words()
                    ));
                }
            }
            notes
        };
        // one line per machine from its last `state` frame: free for jobs is the frame's figure, never one of the hub's
        // own (the allocator design, 5.6, F9)
        let waiters = st.disk_limit_waiters();
        let line_of = |name: &str, r: Option<&Remote>| -> MachineLine {
            let mut notes: Vec<String> = Self::low_disk(st, name, now).into_iter().collect();
            if name != LOCAL {
                let taken = r.and_then(|r| r.link.account());
                notes.extend(taken.map(|who| sleipnir::serve::account::taken_text(name, who)));
            }
            notes.extend(notes_of(name));
            let over = disks.iter().find(|d| d.machine == name);
            let over = over.and_then(super::super::stall::limit_of);
            notes.extend(over.and_then(super::super::stall::over_line));
            let rd = r.and_then(|r| r.ready.as_ref());
            if let (Some(waiting), Some(limit)) = (
                waiters.get(name),
                rd.and_then(|rd| st.disk_limit_of(name, rd)),
            ) {
                notes.push(format!(
                    "disk limit: {limit} disk jobs at one time; {waiting} jobs wait for it"
                ));
            }
            let on: Vec<(&String, &OnMachine)> = st.on_runner_figures(name);
            MachineLine {
                name: name.to_string(),
                free_mib: rd.map_or(0, |rd| rd.state.free_for_jobs_mib),
                // what the jobs placed there need, counted with them (`running`): a restart reads it back from the store
                need_mib: on.iter().map(|(_, o)| o.need_mib).sum(),
                running: on.len() as u32,
                control: rd.map(|rd| frame_control(&rd.state)),
                terms: rd.map(|rd| frame_terms(&rd.state)),
                psi: None,
                island: None,
                disk: disk_of(name),
                notes,
                jobs_off: false,
            }
        };
        let mut lines = vec![];
        // the in-process runner is registered as `local` (runners::here): what runs on it is this machine's too, so its
        // line is this machine's; the in-place jobs here add their memory and count (they are not on the runner, so
        // nothing is counted twice)
        let mut local = line_of(LOCAL, st.runners.get(LOCAL));
        let running = st.local_running_now();
        local.need_mib += running.iter().map(|r| r.reserve_mib).sum::<u64>();
        local.running += running.len() as u32;
        local.jobs_off = !self.local.jobs_on();
        local.notes.extend(st.guards.values().cloned());
        local
            .notes
            .extend(self.local.account_taken().map(|d| d.why));
        lines.push(local);
        for (name, r) in st.runners.iter().filter(|(n, _)| n.as_str() != LOCAL) {
            lines.push(line_of(name, Some(r)));
        }
        lines
    }

    /// `jobs/status`'s waiters: each queued job's place in the order the scheduler reads at its tick (the effective
    /// priority, lifted by what waits on a job and by its own wait, then the shortest expected job first;
    /// `forseti::queue_order`, less the fairness between projects that the tick adds), the priority that order reads,
    /// and the head of the queue with what it needs. A job the user paused has no place and is never the head: it waits
    /// for the user, not for room. Read from the store each time, never kept.
    pub(super) fn waiter_lines_in(
        &self,
        st: &mut Core,
    ) -> Vec<runstav::methods::runners::WaiterLine> {
        let live = st.store.live();
        let all: Vec<Job> = live.iter().map(Self::forseti_job).collect();
        let eff = Self::effective_in(st, &all);
        let queued: Vec<Job> = live
            .iter()
            .filter(|j| j.phase.queued() && !matches!(j.phase, Phase::Held(Held::Paused { .. })))
            .map(Self::forseti_job)
            .collect();
        let now = crate::clock::wall_secs() as u64;
        // the tick's own order input: each job's expected time on the machine it waits for
        let expected = Self::order_expected(st, &queued);
        let order = forseti::queue_order(&queued, &eff, &|id| expected[id], now);
        let by_id: HashMap<&JobId, &Job> = queued.iter().map(|j| (&j.id, j)).collect();
        // the head's need is its own room figure (the need of its room refusal), never its declared minimum
        let head = order
            .first()
            .map(|id| (id.0.clone(), Self::head_need(st, &id.0)));
        let total = order.len() as u32;
        order
            .iter()
            .enumerate()
            .map(|(i, id)| runstav::methods::runners::WaiterLine {
                job: id.0.clone(),
                place: i as u32 + 1,
                total,
                head_need_mib: head.as_ref().and_then(|(_, mib)| *mib),
                priority: forseti::ordered_priority(by_id[id], &eff, now).number(),
                head: head.as_ref().map(|(h, _)| h.clone()),
            })
            .collect()
    }

    /// `jobs/history`: the runs of the job named NAME on each machine: how many, how long, the p95 of its memory.
    pub(super) fn history_by_name_in(
        &self,
        st: &mut Core,
        name: &str,
    ) -> Vec<runstav::methods::runners::HistoryLine> {
        let mut by_machine: BTreeMap<String, Vec<&HistRow>> = BTreeMap::new();
        for (key, machines) in &st.history {
            let mut parts = key.split('\u{1f}');
            let named = parts.nth(2) == Some(name) && key.contains("suite");
            if !named {
                continue;
            }
            for (m, rows) in machines {
                // a run that was paused says nothing of how long the job takes
                let steady = rows.iter().filter(|r| !r.disturbed);
                by_machine.entry(m.clone()).or_default().extend(steady);
            }
        }
        by_machine
            .into_iter()
            .map(|(machine, rows)| {
                let runs = rows.len() as u32;
                let minutes =
                    rows.iter().map(|r| r.wall_s).sum::<f64>() / f64::from(runs.max(1)) / 60.0;
                // a row of the older peak definition (it counted the page cache) says nothing of memory
                let mut peaks: Vec<u64> = rows
                    .iter()
                    .filter(|r| r.sz.mem_basis >= forseti::history::MEM_BASIS)
                    .map(|r| r.mem_peak_mib)
                    .collect();
                peaks.sort_unstable();
                let p95 = (!peaks.is_empty()).then(|| {
                    peaks[((peaks.len() as f64 * 0.95).ceil() as usize).clamp(1, peaks.len()) - 1]
                });
                runstav::methods::runners::HistoryLine {
                    machine,
                    runs,
                    minutes,
                    mem_p95_mib: p95,
                    mem_max_mib: peaks.last().copied(),
                    p50_minutes: p50_minutes(
                        &rows.iter().map(|r| (r.at, r.wall_s)).collect::<Vec<_>>(),
                    ),
                }
            })
            .collect()
    }

    /// `jobs/artifacts`: the artifacts the queue knows, of KIND when given.
    pub(super) fn artifact_lines_in(
        &self,
        st: &mut Core,
        kind: Option<&str>,
    ) -> Vec<runstav::methods::runners::ArtifactLine> {
        astore::rows(&st.store)
            .into_iter()
            .filter(|r| kind.is_none_or(|k| r.kind == k))
            .filter_map(|r| {
                // where it is (each machine with a copy), else where a way to it runs (none while it waits)
                let copies = astore::copies(&st.store, &r.project, &r.key, r.variant);
                let at = |present: bool| -> Vec<String> {
                    copies
                        .iter()
                        .filter(|(_, c)| {
                            present
                                == matches!(c, crate::runners::artifact::CopyState::Present { .. })
                                && !c.terminal()
                        })
                        .map(|(m, _)| m.clone())
                        .collect()
                };
                let mut holder = at(true);
                if holder.is_empty() {
                    holder = at(false);
                }
                // one no machine holds or makes is left out
                if holder.is_empty() {
                    return None;
                }
                Some(runstav::methods::runners::ArtifactLine {
                    key: r.key,
                    kind: r.kind,
                    name: r.use_,
                    bytes: r.bytes,
                    holder: holder.join(", "),
                    last_use: r.last_used,
                    pinned: !r.pins.is_empty(),
                })
            })
            .collect()
    }

    /// `jobs pin add|rm ID`: the user's pin on the artifacts whose key starts with ID (at least 6 digits), kept through the
    /// disk guard. False: no artifact has that key (the caller tries the disk's items).
    pub(super) fn pin_artifact_in(&self, st: &mut Core, id: &str, on: bool) -> villa::Result<bool> {
        if id.len() < 6 || !id.chars().all(|c| c.is_ascii_hexdigit()) {
            return Ok(false);
        }
        let rows: Vec<astore::ArtifactRow> = astore::rows(&st.store)
            .into_iter()
            .filter(|r| r.key.starts_with(id))
            .collect();
        let keys: BTreeSet<&str> = rows.iter().map(|r| r.key.as_str()).collect();
        if keys.len() > 1 {
            return Err(villa::Error::invalid(format!(
                "{id} starts {} artifact keys: give more digits",
                keys.len()
            )));
        }
        if rows.is_empty() {
            return Ok(false);
        }
        // a key's every variant and project: the user names the key
        for r in &rows {
            astore::pin(&mut st.store, &r.project, &r.key, r.variant, USER_PIN, on)?;
        }
        Self::send_pins_all(st);
        Ok(true)
    }

    /// The user's pins now: artifact keys.
    pub(super) fn pins_in(&self, st: &mut Core) -> Vec<String> {
        let keys: BTreeSet<String> = astore::rows(&st.store)
            .into_iter()
            .filter(|r| r.pins.contains(USER_PIN))
            .map(|r| r.key)
            .collect();
        keys.into_iter().collect()
    }

    /// `jobs retire`: the queue lets go of what the retired worktrees held (a task's pins on its evidence, named by the
    /// worktree's path); how many pins went.
    pub(super) fn retire_in(&self, st: &mut Core, paths: &[String]) -> u32 {
        let n = astore::unpin_where(&mut st.store, |why| {
            paths
                .iter()
                .any(|p| why == p || why.starts_with(&format!("{p}/")))
        });
        match n {
            Ok(n) => n,
            Err(e) => {
                tracing::warn!("runners: retire: {}", e.message());
                0
            }
        }
    }

    /// A viewer for RUNNER's LEVEL samples (IDS, none: all) every EVERY_MS at most: its batches go to SINK, which says
    /// false once the viewer is gone. The watch's id.
    pub(super) fn telemetry_watch_in(
        &self,
        st: &mut Core,
        conn: u64,
        runner: &str,
        (level, ids, every_ms): (hofr::telemetry::Level, Vec<String>, u64),
        sink: super::telemetry::Sink,
    ) -> villa::Result<u64> {
        let Some(r) = st.runners.get(runner) else {
            return Err(villa::Error::not_found(format!("no runner {runner}")));
        };
        let session = r.session.clone();
        let id = st.telemetry.watch(conn, runner, sink);
        if !session.send(Frame::TelemetryWatch {
            id,
            level,
            ids,
            every_ms,
        }) {
            st.telemetry.unwatch(id);
            return Err(villa::Error::unavailable(format!(
                "{runner} is not connected"
            )));
        }
        Ok(id)
    }

    /// Connection CONN has closed: the job logs, the test progress and the runners' samples that it followed end.
    pub fn conn_closed(&self, conn: u64) {
        self.feed().closed(conn);
        self.tests_feed().closed(conn);
        self.tell_owner(move |_, _, st| {
            for (id, runner) in st.telemetry.closed(conn) {
                if let Some(r) = st.runners.get(&runner) {
                    r.session.send(Frame::TelemetryUnwatch { id });
                }
            }
        });
    }

    /// The viewer under ID is done: its runner stops sending.
    pub fn telemetry_unwatch(&self, id: u64) {
        self.tell_owner(move |_, _, st| {
            if let Some(runner) = st.telemetry.unwatch(id)
                && let Some(r) = st.runners.get(&runner)
            {
                r.session.send(Frame::TelemetryUnwatch { id });
            }
        });
    }

    /// RUNNER's stored history RANGE asks for: the receiver of the answer (it closes when the link is lost).
    pub(super) fn telemetry_range_in(
        &self,
        st: &mut Core,
        runner: &str,
        range: hofr::telemetry::Range,
    ) -> villa::Result<tokio::sync::oneshot::Receiver<super::super::telemetry::Answered>> {
        let Some(r) = st.runners.get(runner) else {
            return Err(villa::Error::not_found(format!("no runner {runner}")));
        };
        let session = r.session.clone();
        let (id, rx) = st.telemetry.range(runner);
        if !session.send(Frame::TelemetryRange { id, range }) {
            st.telemetry.forget(id);
            return Err(villa::Error::unavailable(format!(
                "{runner} is not connected"
            )));
        }
        Ok(rx)
    }

    /// Every machine's disk, or MACHINE's, as `runners/disk` shows it.
    pub(super) fn disk_view_in(
        &self,
        st: &mut Core,
        machine: Option<&str>,
        now: u64,
    ) -> Vec<super::disk::DiskView> {
        st.disk.view(machine, now)
    }

    /// Every runner's network facts, or RUNNER's (`runners/net`), sorted by name; `not_found` for a runner the queue does
    /// not hold.
    pub(super) fn net_view_in(
        &self,
        st: &mut Core,
        runner: Option<&str>,
    ) -> villa::Result<Vec<runstav::methods::runners::RunnerNet>> {
        if let Some(n) = runner
            && !st.runners.contains_key(n)
        {
            return Err(villa::Error::not_found(format!("no runner {n}")));
        }
        let mut out: Vec<_> = st
            .runners
            .iter()
            .filter(|(n, _)| runner.is_none_or(|w| w == n.as_str()))
            .map(|(n, r)| crate::runners::netfacts::runner_net(n, r.probed, &r.net))
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// The user pins item ID on MACHINE (ON) or lets it go; the runner hears its pins again.
    pub(super) fn disk_pin_in(
        &self,
        st: &mut Core,
        machine: &str,
        id: &str,
        on: bool,
    ) -> villa::Result<()> {
        st.disk.user_pin(machine, id, on)?;
        Self::send_pins(st, machine);
        Ok(())
    }

    /// The user's `runner reclaim`: MACHINE's runner plans it from its own register and policy (DRY_RUN: only the plan,
    /// nothing removed). The receiver of the plan, in the order its items go.
    pub(super) fn disk_reclaim_in(
        &self,
        st: &mut Core,
        machine: &str,
        dry_run: bool,
    ) -> villa::Result<tokio::sync::oneshot::Receiver<Vec<forseti::disk::plan::Evict>>> {
        if st.disk.machine(machine).is_none() {
            return Err(villa::Error::not_found(format!(
                "no disk report from {machine}"
            )));
        }
        Self::send_pins(st, machine);
        let (order, rx) = st.disk.ask_reclaim(machine, dry_run);
        let sent = st
            .runners
            .get(machine)
            .is_some_and(|r| r.session.send(Frame::Reclaim { order, dry_run }));
        if !sent {
            st.disk.reclaimed(order, Vec::new());
            return Err(villa::Error::unavailable(format!(
                "{machine} is not connected"
            )));
        }
        Ok(rx)
    }

    /// The hub's policy source joins the disk register.
    pub(super) fn set_disk_policy_in(&self, st: &mut Core, f: super::disk::PolicyFn) {
        st.disk.set_policy_source(f);
    }

    /// A hub-side producer's items join the disk register (`R/server.rs`, one line per source).
    pub(super) fn add_disk_source_in(&self, st: &mut Core, s: Arc<dyn forseti::disk::DiskSource>) {
        st.disk.add_source(s);
    }
}

/// How many of the latest runs the usual time reads.
pub(super) const P50_RUNS: usize = 10;
/// The fewest runs that give a usual time.
pub(super) const P50_MIN_RUNS: usize = 3;

#[cfg(test)]
mod lend_tests {
    use super::*;

    // [D] pure (the proof run of 2026-12-13): `jobs why` says, for each attempt, which folders its runner lent, warm or
    // cold, by which rule, or why it built in folders of its own
    #[test]
    fn jobs_why_words_each_attempts_lend_fact() {
        let read = |v: Value| serde_json::from_value::<Lend>(v).unwrap();
        let lent = serde_json::json!({"outcome": "lent", "folders": [
            {"output": "target", "folder": "o2", "warm": true, "pick": "stage"},
            {"output": "deps", "folder": "o1", "warm": false, "pick": "new"},
            {"output": "doc", "folder": "o4", "warm": true, "pick": "new", "seeded_from": "o2"},
        ]});
        assert_eq!(
            lend_line(2, &read(lent)),
            "attempt 2 outputs: target o2 (warm; the folder of its stage closest to its source), deps o1 (cold; a new folder), doc o4 (warm; a new folder, a copy of o2)"
        );
        // a pass that removed the units it did not use says how much that freed
        let pruned = serde_json::json!({"outcome": "lent", "folders": [
            {"output": "target", "folder": "o2", "warm": true, "pick": "stage", "pruned_bytes": 5 * 1_048_576},
        ]});
        assert_eq!(
            lend_line(2, &read(pruned)),
            "attempt 2 outputs: target o2 (warm; the folder of its stage closest to its source; freed 5 MiB of units it did not use)"
        );
        // how far the folder's last build is from the job's tree
        let far = |n: u32| {
            let fact = serde_json::json!({"outcome": "lent", "folders": [
                {"output": "target", "folder": "o2", "warm": true, "pick": "stage", "distance": n},
            ]});
            lend_line(2, &read(fact))
        };
        let start =
            "attempt 2 outputs: target o2 (warm; the folder of its stage closest to its source; ";
        assert_eq!(far(0), format!("{start}built from the same files)"));
        assert_eq!(
            far(1),
            format!("{start}1 file differs from what it was built from)")
        );
        assert_eq!(
            far(3),
            format!("{start}3 files differ from what it was built from)")
        );
        assert_eq!(
            lend_line(
                1,
                &read(serde_json::json!({"outcome": "private", "reason": "io"}))
            ),
            "attempt 1 outputs: built in folders of its own (it started cold): io"
        );
        assert_eq!(
            lend_line(
                3,
                &read(serde_json::json!({"outcome": "not-pooled", "reason": "network"}))
            ),
            "attempt 3 outputs: not pooled: network"
        );
        let started = serde_json::json!({"outcome": "started", "outputs": [
            {"output": "target", "from": {"job": "b1", "output": "target"}, "distance": 0, "parts": 2},
            {"output": "deps", "from": {"job": "b0", "output": "deps"}, "distance": 1, "parts": 0},
            {"output": "doc", "parts": 0},
        ]});
        assert_eq!(
            lend_line(1, &read(started)),
            "attempt 1 outputs: target starts from b1/target, built from the same files (2 parts), \
             deps starts from b0/deps, 1 file differs (a copy), doc started empty"
        );
    }
}

/// The usual time of a job in minutes: the median `wall_s` of the last [`P50_RUNS`] of RUNS (each `(at, wall_s)`, any
/// order); none under [`P50_MIN_RUNS`] runs.
pub(super) fn p50_minutes(runs: &[(u64, f64)]) -> Option<f64> {
    let mut latest = runs.to_vec();
    latest.sort_by_key(|r| std::cmp::Reverse(r.0));
    latest.truncate(P50_RUNS);
    if latest.len() < P50_MIN_RUNS {
        return None;
    }
    let mut secs: Vec<f64> = latest.iter().map(|r| r.1).collect();
    secs.sort_by(f64::total_cmp);
    let mid = secs.len() / 2;
    let median = if secs.len() % 2 == 1 {
        secs[mid]
    } else {
        (secs[mid - 1] + secs[mid]) / 2.0
    };
    Some(median / 60.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] pure (Task 11): the median of the last 10 runs by time of the run, in minutes; none under 3 runs
    #[test]
    fn history_gives_the_p50_of_the_last_ten_runs() {
        assert_eq!(p50_minutes(&[]), None);
        assert_eq!(p50_minutes(&[(1, 60.0), (2, 120.0)]), None);
        assert_eq!(p50_minutes(&[(3, 180.0), (1, 60.0), (2, 120.0)]), Some(2.0));
        // an even count: the mean of the middle two
        assert_eq!(
            p50_minutes(&[(1, 60.0), (2, 120.0), (3, 180.0), (4, 240.0)]),
            Some(2.5)
        );
        // 12 runs: the 2 oldest (huge) are left out; the last 10 are 60 s .. 600 s, median 330 s
        let mut runs: Vec<(u64, f64)> = vec![(1, 9000.0), (2, 9000.0)];
        runs.extend((1..=10).map(|i| (10 + i, 60.0 * f64::from(i as u32))));
        assert_eq!(p50_minutes(&runs), Some(5.5));
    }
}

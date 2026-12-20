use super::*;

/// Who may hold a pin of the user's (`jobs pin`).
const USER_PIN: &str = "user";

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
pub(super) fn lend_line(n: u32, lend: &Value) -> String {
    let word = |v: &Value| v.as_str().unwrap_or("?").to_string();
    let pick = |p: &str| match p {
        "stage" => "the folder of its stage closest to its source",
        "free" => "a folder no stage claimed",
        "new" => "a new folder",
        _ => "an unknown rule",
    };
    let text = match lend["outcome"].as_str() {
        Some("lent") => lend["folders"]
            .as_array()
            .map(|fs| {
                fs.iter()
                    .map(|f| {
                        format!(
                            "{} {} ({}; {}{})",
                            word(&f["output"]),
                            word(&f["folder"]),
                            if f["warm"].as_bool().unwrap_or(false) {
                                "warm"
                            } else {
                                "cold"
                            },
                            match f["seeded_from"].as_str() {
                                Some(from) => format!(
                                    "{}, a copy of {from}",
                                    pick(f["pick"].as_str().unwrap_or(""))
                                ),
                                None => pick(f["pick"].as_str().unwrap_or("")).to_string(),
                            },
                            match f["pruned_bytes"].as_u64() {
                                Some(n) if n > 0 =>
                                    format!("; freed {} MiB of units it did not use", n >> 20),
                                _ => String::new(),
                            }
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default(),
        Some("not-pooled") => format!("not pooled: {}", word(&lend["reason"])),
        Some("private") => format!(
            "built in folders of its own (it started cold): {}",
            word(&lend["reason"])
        ),
        _ => lend.to_string(),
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

    /// The job in flight with IDENTITY under ROLE: a job with that identity joins it. Its own priority goes up to RAISE
    /// when that is higher (the one write: the job store's `own`, here on the owner).
    pub(super) fn find_live_in(
        &self,
        st: &mut Core,
        identity: &str,
        role: forseti::Role,
        raise: forseti::Priority,
    ) -> Option<super::checks::LiveJob> {
        let live = super::checks::join(&st.in_flight(), identity, role)?;
        if st.job(&live.id).is_some_and(|j| j.own < raise)
            && let Err(e) = st.store.edit(&live.id, |j| j.own = raise)
        {
            tracing::warn!("runners: job {}: {}", live.id, e.message());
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
        use runstav::methods::runners::{CheckState, StageState, Verdict};
        let job = |id: &str| {
            jobs.0
                .get(id)
                .map(|e| (*e.job).clone())
                .or_else(|| saman::lock(&jobs.1).get(id).map(|(_, e)| (*e.job).clone()))
        };
        let live = |id: &str| job(id).filter(|j| j.phase.ended().is_none());
        // the stage's word: a red that was its time box running out says so
        let state_of = |v: Verdict, why: Option<&forseti::Verdict>| match (v, why) {
            (Verdict::Pass, _) => "pass".to_string(),
            (Verdict::Fail, Some(forseti::Verdict::Timeout)) => "timeout".to_string(),
            (Verdict::Fail, _) => "fail".to_string(),
            (Verdict::Stopped, _) => "stopped".to_string(),
            (Verdict::Infra, Some(w)) => format!("infra: {w}"),
            (Verdict::Infra, None) => "infra".to_string(),
        };
        // the check is the store's: its end once every stage ended, else how each stage stands
        let (rec, state, ends, warnings, phase_rows) = found?;
        let warned = |job: &str| warnings.get(job).cloned().unwrap_or_default();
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
                        s.verdict,
                        job(&s.job)
                            .and_then(|j| j.phase.ended().map(|e| e.verdict.clone()))
                            .as_ref(),
                    ),
                    rc: Some(super::check::rc_text(s.verdict, None)),
                    log: s.log.clone().or_else(|| self.job_log(b, &s.job)),
                    outputs: self.job_outputs(b, &s.job),
                    needs_user: vec![],
                    warnings: warned(&s.job),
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
                        state: state_of(row.verdict, Some(&end.verdict)),
                        rc: Some(super::check::rc_text(row.verdict, None)),
                        // an ended stage's log is readable while the check goes on (`--out` copies it at once)
                        log: row.log,
                        outputs: self.job_outputs(b, &s.job),
                        needs_user: vec![],
                        warnings: warned(&s.job),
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
                runs.entry(name.to_string())
                    .or_default()
                    .extend(rows.iter().map(|r| (r.at, r.wall_s)));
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
        for (id, o) in &st.on {
            let until = (o.expected_s > 0.0).then(|| o.since + o.expected_s as u64);
            by_machine.entry(o.machine.clone()).or_default().push((
                id.clone(),
                st.held_mib(id, o),
                until,
            ));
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
            for (i, (id, mib, until)) in jobs.iter().enumerate() {
                f.running.push(Running {
                    job: id.clone(),
                    stage: stage_of(id),
                    runner: machine.clone(),
                    slot: i as u32 + 1,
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
            if let Some(img) = &j.place.image {
                f.uses.push((j.id.clone(), Kind::Image, img.clone()));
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
        f.stored = st.graph_stored.clone();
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
        // the disk items are read every minute, the rest on every look
        let due = now.saturating_sub(st.graph_disk_at) >= 60;
        if due {
            let disks = st.disk.view(None, now);
            st.graph_stored = disks
                .iter()
                .flat_map(|d| {
                    d.items
                        .iter()
                        .map(move |(item, _)| (item.id.clone(), d.machine.clone()))
                })
                .collect();
            st.graph_disk_at = now;
        }
        let facts = Self::graph_facts(st);
        let new = super::graph::build(&facts);
        let events = super::graph::diff(&st.graph, &new, now);
        st.graph = new;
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

    /// This machine's switches ([`LocalRunner`]): the ones given in P are set (`heavy_for_min` 0 and `max_job_mib` 0
    /// clear theirs), then all of them are returned as they stand at NOW. Nothing given only reads. Each is kept in the
    /// job store too (its `local_switch` row, none at its default), in this one turn that sets it, so a hub restart finds
    /// it: the store is the truth and the runner's atomics are what admission reads.
    pub(super) fn switches_in(
        &self,
        st: &mut Core,
        p: &runstav::methods::runners::SwitchParams,
        now: u64,
    ) -> runstav::methods::runners::Switches {
        use super::super::job::tables::Switch;
        let mut keep = |switch: Switch, value: Option<i64>| {
            if let Err(e) = st.store.put_local_switch(switch, value) {
                tracing::warn!("runners: a switch is not kept: {}", e.message());
            }
        };
        if let Some(b) = p.battery_ok {
            self.local.set_battery_ok(b);
            keep(Switch::BatteryOk, b.then_some(1));
        }
        if let Some(m) = p.heavy_for_min {
            let until = (m > 0).then(|| now + u64::from(m) * 60);
            self.local.set_heavy_until(until);
            keep(
                Switch::HeavyUntil,
                until.and_then(|u| i64::try_from(u).ok()),
            );
        }
        if let Some(m) = p.max_job_mib {
            self.local.set_max_job_mib((m > 0).then_some(m));
            keep(
                Switch::MaxJobMib,
                (m > 0).then(|| i64::try_from(m).ok()).flatten(),
            );
        }
        if let Some(on) = p.jobs {
            self.local.set_jobs_on(on);
            keep(Switch::Jobs, (!on).then_some(0));
        }
        let (battery_ok, until, ceiling) = self.local.switches();
        if p.battery_ok.is_some()
            || p.heavy_for_min.is_some()
            || p.max_job_mib.is_some()
            || p.jobs.is_some()
        {
            self.send_rules(st);
        }
        // jobs on again is an event of this runner's health: it was not checked while they were off
        if p.jobs == Some(true) {
            self.check_now_in(st, LOCAL);
        }
        runstav::methods::runners::Switches {
            battery_ok,
            jobs: self.local.jobs_on(),
            heavy_until: until.filter(|u| *u > now),
            max_job_mib: ceiling,
        }
    }

    /// The switches as they stand, to this machine's own runner (a `rules` frame: its admission follows them as the
    /// in-place path's does). A change of the switches is a change of that runner's state: what it refused for a
    /// reason that did not end by itself is offered to it again ([`Queue::never_may_end`]).
    pub(super) fn send_rules(&self, st: &mut Core) {
        let (battery_ok, heavy_until, max_job_mib) = self.local.switches();
        Self::never_may_end(st, LOCAL);
        if let Some(r) = st.runners.get(LOCAL) {
            r.session.send(Frame::Rules {
                battery_ok,
                heavy_until,
                max_job_mib,
            });
        }
    }

    /// The graph now. A past time is the store's ([`Queue::graph_at`]).
    pub(super) fn graph_now_in(&self, st: &mut Core) -> super::graph::Graph {
        st.graph.clone()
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
        now: u64,
        hist: &Histories,
    ) -> Vec<String> {
        let mut lines = Self::wait_history(hist, id, now);
        if self.local.ran_on_battery(id) {
            lines.push("ran on battery (battery_ok is set)".to_string());
        }
        lines.extend(Self::sizing_lines(st, id));
        // the job's own record of each attempt's outputs (the attempts' map forgets an attempt at its end)
        if let Some(j) = st.store.get(id) {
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
    /// the probe slot, the warm mode and its record, and the `oom` attempts (with the end when the machine could not
    /// give more). A job the store does not hold has none.
    pub(super) fn sizing_lines(st: &Core, id: &str) -> Vec<String> {
        use forseti::why;
        let Some(q) = st.store.get(id) else {
            return vec![];
        };
        if q.kind == jb::Kind::Canary {
            return vec![];
        }
        let machine = q
            .phase
            .site()
            .map_or_else(|| LOCAL.to_string(), |s| s.name().to_string());
        let basis = st.basis_on(&q.spec, q.place.sizing.as_ref(), &machine, q.evictions);
        let rows: Vec<forseti::HistRow> = st
            .history_of(&forseti::history_key(&q.spec))
            .into_iter()
            .filter(|r| r.machine == machine)
            .collect();
        // the `{jobs}` of its newest run here: what the need is shown at besides one job
        let jobs = rows
            .iter()
            .max_by_key(|r| r.at)
            .map_or(1, |r| r.sz.jobs.max(1));
        let unit_mib = basis.unit_mib.unwrap_or(basis.settings.unit_mib);
        let mut lines = vec![
            why::estimate_line(&basis.estimate),
            why::need_line(&basis.estimate, jobs, unit_mib),
        ];
        lines.extend(why::probe_line(
            &basis.estimate,
            q.spec.heavy(),
            basis.settings.probes,
        ));
        lines.extend(why::warm_lines(&basis.mode, &forseti::warm::record(&rows)));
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
                "evictions: {} by its runners' memory ladders; the job ends at {} (evict-max)",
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
            let q = st.job(j)?;
            let needs: Vec<String> = match &q.phase {
                Phase::Held(Held::Needs(ids)) => ids.clone(),
                _ => vec![],
            };
            let machine = q.phase.site().map(|s| s.name().to_string());
            let text = match (&machine, needs.first()) {
                (None, Some(n)) => format!("waits for job {n}"),
                (None, None) => waits(&q.phase),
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
        b2: &saman::Blocking,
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
        // the filesystem's allocation, and the alarm when an io-heavy job would wait on it (Task 28)
        let notes_of = |name: &str| -> Vec<String> {
            let mut notes: Vec<String> = disks
                .iter()
                .filter(|d| d.machine == name)
                .filter_map(|d| d.btrfs_unallocated)
                .flat_map(|b| {
                    let gib = b as f64 / (1u64 << 30) as f64;
                    let mut v = vec![format!("btrfs: {gib:.1} GiB unallocated")];
                    if b < 4 << 30 {
                        v.push(
                            "ALARM: btrfs has under 4 GiB unallocated; io-heavy jobs wait for a balance"
                                .to_string(),
                        );
                    }
                    v
                })
                .collect();
            // the output pool: each output folder with its size and idle time
            for d in disks.iter().filter(|d| d.machine == name) {
                notes.extend(super::disk::pool_lines(d, now));
                // a budget that nothing may be removed for: the pass took no live item, what holds the rest, and the
                // biggest pool folder (what the user may remove)
                if let Some(q) = &d.quota_short {
                    let pool = q.pool.as_ref().map_or(String::new(), |f| {
                        format!(
                            "; the biggest pool folder is {} ({:.1} GB)",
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
        let mut lines = vec![];
        let running = st.local_running_now();
        let reserved: u64 = running.iter().map(|r| r.reserve_mib).sum();
        let mut local = MachineLine {
            name: LOCAL.to_string(),
            free_mib: 0,
            reserved_mib: reserved,
            running: running.len() as u32,
            psi: None,
            island: None,
            disk: disk_of(LOCAL),
            notes: notes_of(LOCAL),
            degraded: self.local.degraded(),
            jobs_off: !self.local.jobs_on(),
        };
        if let Some((m, _)) = self.local.state(b2, &running, st.last_local_start, now) {
            local.free_mib = m.mem_available_mib;
            local.psi = Some((m.psi.mem_some10, m.psi.cpu_some10, m.psi.io_full10));
            local.island = m
                .island
                .as_ref()
                .and_then(|i| i.busy.as_ref().map(|j| j.0.clone()));
        }
        if let Some((state, out)) = self
            .local
            .ladder_state(b2, &running, st.last_local_start, now)
        {
            local
                .notes
                .push(super::local::ladder_text(out.level, running.len()));
            local
                .notes
                .extend(forseti::why::ladder_line(&out, &state, now));
        }
        local.notes.extend(st.guards.values().cloned());
        // the in-process runner is registered as `local` (runners::here): what runs on it is this machine's too, so it
        // joins this line (those jobs are on a runner, not `here`, so nothing is counted twice), never a line of its own
        if let Some(r) = st.runners.get(LOCAL) {
            let on: Vec<(&String, &OnMachine)> =
                st.on.iter().filter(|(_, o)| o.machine == LOCAL).collect();
            local.reserved_mib += on.iter().map(|(id, o)| st.held_mib(id, o)).sum::<u64>();
            local.running += on.len() as u32;
            if local.free_mib == 0 {
                local.free_mib = r.ready.as_ref().map_or(0, |rd| rd.available_mib);
            }
        }
        lines.push(local);
        for (name, r) in st.runners.iter().filter(|(n, _)| n.as_str() != LOCAL) {
            let on: Vec<(&String, &OnMachine)> =
                st.on.iter().filter(|(_, o)| &o.machine == name).collect();
            lines.push(MachineLine {
                name: name.clone(),
                free_mib: r.ready.as_ref().map_or(0, |rd| rd.available_mib),
                reserved_mib: on.iter().map(|(id, o)| st.held_mib(id, o)).sum(),
                running: on.len() as u32,
                psi: None,
                island: None,
                disk: disk_of(name),
                notes: notes_of(name),
                degraded: None,
                jobs_off: false,
            });
        }
        lines
    }

    /// `jobs/status`'s waiters: each queued job's place in the order the scheduler reads at its tick (the effective
    /// priority, lifted by what waits on a job and by its own wait, then the shortest expected job first;
    /// `forseti::queue_order`, less the fairness between projects that the tick adds), the priority that order reads,
    /// and the head of the queue with what it needs. Read from the store each time, never kept.
    pub(super) fn waiter_lines_in(
        &self,
        st: &mut Core,
    ) -> Vec<runstav::methods::runners::WaiterLine> {
        let live = st.store.live();
        let all: Vec<Job> = live.iter().map(Self::forseti_job).collect();
        let eff = Self::effective_in(st, &all);
        let queued: Vec<Job> = live
            .iter()
            .filter(|j| j.phase.queued())
            .map(Self::forseti_job)
            .collect();
        let now = crate::clock::wall_secs() as u64;
        let expected: HashMap<JobId, Expected> = queued
            .iter()
            .map(|j| (j.id.clone(), st.expected_on(&j.spec, LOCAL)))
            .collect();
        let order = forseti::queue_order(&queued, &eff, &|id| expected[id], now);
        let by_id: HashMap<&JobId, &Job> = queued.iter().map(|j| (&j.id, j)).collect();
        let head = order
            .first()
            .map(|id| (id.0.clone(), by_id[id].spec.mem_mib.min));
        let total = order.len() as u32;
        order
            .iter()
            .enumerate()
            .map(|(i, id)| runstav::methods::runners::WaiterLine {
                job: id.0.clone(),
                place: i as u32 + 1,
                total,
                head_need_mib: head.as_ref().map(|(_, mib)| *mib),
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
                by_machine.entry(m.clone()).or_default().extend(rows.iter());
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
        let lent = serde_json::json!({"outcome": "lent", "folders": [
            {"output": "target", "folder": "o2", "warm": true, "pick": "stage"},
            {"output": "deps", "folder": "o1", "warm": false, "pick": "new"},
            {"output": "doc", "folder": "o4", "warm": true, "pick": "new", "seeded_from": "o2"},
        ]});
        assert_eq!(
            lend_line(2, &lent),
            "attempt 2 outputs: target o2 (warm; the folder of its stage closest to its source), deps o1 (cold; a new folder), doc o4 (warm; a new folder, a copy of o2)"
        );
        // a pass that removed the units it did not use says how much that freed
        let pruned = serde_json::json!({"outcome": "lent", "folders": [
            {"output": "target", "folder": "o2", "warm": true, "pick": "stage", "pruned_bytes": 5 * 1_048_576},
        ]});
        assert_eq!(
            lend_line(2, &pruned),
            "attempt 2 outputs: target o2 (warm; the folder of its stage closest to its source; freed 5 MiB of units it did not use)"
        );
        assert_eq!(
            lend_line(
                1,
                &serde_json::json!({"outcome": "private", "reason": "busy"})
            ),
            "attempt 1 outputs: built in folders of its own (it started cold): busy"
        );
        assert_eq!(
            lend_line(
                3,
                &serde_json::json!({"outcome": "not-pooled", "reason": "network"})
            ),
            "attempt 3 outputs: not pooled: network"
        );
        // a shape it does not know is shown as it is
        assert_eq!(
            lend_line(4, &serde_json::json!({"outcome": "later"})),
            r#"attempt 4 outputs: {"outcome":"later"}"#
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

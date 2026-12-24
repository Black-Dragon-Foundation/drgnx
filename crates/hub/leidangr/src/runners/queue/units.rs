//! The units round trip of a unit-keyed stage: a runner's `units` listing of an attempt comes in, and its `units-plan`
//! goes out, from the pass records at the units' keys ([`super::unitcache`]). The plan is kept beside the job, for its
//! end (`Queue::evidence_of`).

use super::*;

/// What a runner's `units` frame says: the listing TEXT or ERR (phase `listed`), or the programs of the build (phase
/// `built`) with the units that have no key.
pub(super) struct UnitsSaid<'a> {
    pub(super) text: &'a str,
    pub(super) err: Option<&'a str>,
    pub(super) phase: sleipnir::proto::UnitsPhase,
    pub(super) programs: &'a [sleipnir::proto::ProgramDigest],
    pub(super) no_key: &'a [(String, forseti::unitkey::Unkeyed)],
}

impl Queue {
    /// Runner RUNNER's listing of attempt R's units (`units`): the answer is the plan for the job's command
    /// (`units-plan`), from the pass records at the units' keys. A listing that fails, or that cannot be keyed, answers
    /// none: the job runs whole and records nothing.
    pub(super) fn units_listed(
        &self,
        st: &mut Core,
        runner: &str,
        r: &JobRef,
        said: &UnitsSaid<'_>,
        now: u64,
    ) {
        use super::unitcache::Answer;
        use forseti::unitkey::Unkeyed;
        let (text, err) = (said.text, said.err);
        if st.attempts.frame_ok(runner, r) != Some(false) {
            return;
        }
        let built = said.phase == sleipnir::proto::UnitsPhase::Built;
        // level 2 of an output-keyed stage: what level 1 kept (its units, the ones to run, the tree keys)
        let held = if built {
            let Some(l) = st.store.plan_of(&r.job) else {
                let off = Answer::off(Unkeyed::PlanTimeout);
                return self.units_planned(st, runner, r, off, Default::default());
            };
            Some(super::unitcache::Run {
                units: l.units,
                record: l.record,
                tree_keys: l.tree_keys,
                ..Default::default()
            })
        } else {
            None
        };
        let job = &r.job;
        let kept = st.job(job).and_then(|j| {
            let uc = j.place.pack.as_ref()?.units.clone()?;
            Some((j, uc))
        });
        let Some((j, mut uc)) = kept else {
            let why = Unkeyed::UnitsUnknown("the hub has no listing of this stage".into());
            return self.units_planned(st, runner, r, Answer::off(why), Default::default());
        };
        let id = j.place.pack.map(|p| p.stage_id).unwrap_or_default();
        // a failed listing gives no keys; a failed build answer is `programs unknown` for every unit (level 2 says so)
        if let (Some(e), false) = (err, built) {
            let why = Unkeyed::UnitsUnknown(e.to_string());
            return self.units_planned(st, runner, r, Answer::off(why), Default::default());
        }
        // the files the keys are of are kept beside the job, not in its row
        uc.files = st.store.unit_files(job);
        // the passes are read by the writer, after every batch sent before: the owner reads no file. The plan comes back
        // as a message of the owner's own.
        let (fresh, text, mail) = (j.spec.fresh, text.to_string(), self.mail.clone());
        // a traced stage looks up its manifests under the key facts of THIS runner (none known: no lookup)
        let facts = st.runners.get(runner).and_then(|x| x.key_facts.clone());
        let keep = st.manifests_per_key();
        let (runner, r) = (runner.to_string(), r.clone());
        let (programs, no_key, err) = (
            said.programs.to_vec(),
            said.no_key.to_vec(),
            err.map(str::to_string),
        );
        st.store.on_writer(move |c| {
            let digest = id.digest();
            let files = uc.files.clone();
            // the tree is indexed once for the whole listing, not once for each manifest
            let index = files
                .as_ref()
                .map(|f| forseti::recorded::TreeIndex::of(f.as_slice()));
            let traced = id.recorded.is_some();
            // the record of a unit at a key: its job and its time
            let hit = |u: &str, k: &str| {
                if traced {
                    jb::passes::manifest_hit_in(c, &digest, u, k, index.as_ref()?, keep)
                } else {
                    jb::passes::pass_in(c, &digest, u, k)
                }
            };
            let have = |u: &str, k: &str| hit(u, k).map(|(_, at)| at);
            let beside = |chosen: &[String], keys: &std::collections::BTreeMap<String, String>| {
                jb::passes::beside_in(c, &digest, chosen, keys)
            };
            let ask = super::unitcache::Ask {
                fresh,
                now,
                have: &have,
                facts: facts.as_ref(),
                beside: Some(&beside),
            };
            let ans = match &held {
                Some(held) => {
                    let b = super::unitcache::Built {
                        programs: &programs,
                        no_key: &no_key,
                        err: err.as_deref(),
                    };
                    super::unitcache::answer_built(&uc, &id, held, &b, &ask)
                }
                None => super::unitcache::answer_listed(&uc, &id, &text, &ask),
            };
            // a job that runs nothing says whose records stand for it
            let hits: jb::passes::HitJobs = ans
                .skip
                .iter()
                .flat_map(|h| h.iter())
                .filter_map(|(u, k)| Some((u.to_string(), hit(u, k)?.0)))
                .collect();
            mail.tell(Msg::Setup(Box::new(
                move |_b: &saman::Blocking, q: &Queue, st: &mut Core| {
                    q.units_planned(st, &runner, &r, ans, hits)
                },
            )));
        });
    }

    /// The answer to a listing of job R's stage's units (`units-plan`): the command to run, from the passes the job store
    /// holds at the units' keys. What the listing and the plan are is kept beside the job, for its end, with the jobs HITS
    /// whose records let it run nothing.
    fn units_planned(
        &self,
        st: &mut Core,
        runner: &str,
        r: &JobRef,
        ans: super::unitcache::Answer,
        hits: jb::passes::HitJobs,
    ) {
        match &ans.off {
            // said with the plan after the build
            _ if ans.then_build => {}
            None => {}
            // the check asked for it
            Some(why @ forseti::unitkey::Unkeyed::Filtered) => {
                tracing::info!("runners: {}: no pass record for this run: {why}", r.job)
            }
            Some(why) => tracing::warn!("runners: {}: no pass record for this run: {why}", r.job),
        }
        let blank = super::unitcache::Run::default();
        if let Some(run) = ans.run.as_ref().or(ans.off.as_ref().map(|_| &blank)) {
            let plan = jb::passes::Listed {
                off: ans.off.clone(),
                units: run.units.clone(),
                record: run.record.clone(),
                whole: run.whole.clone(),
                fixed: run.fixed.clone(),
                keys: run.keys.clone(),
                tree_keys: run.tree_keys.clone(),
                tree_only: run.tree_only.clone(),
                parts: run.parts.clone(),
                no_key: run.no_key.clone(),
                hits,
            };
            if let Err(e) = st.store.put_plan(&r.job, &plan) {
                tracing::warn!(
                    "runners: {}: its units are not kept: {}",
                    r.job,
                    e.message()
                );
            }
        }
        if let Some(rr) = st.runners.get(runner) {
            rr.session.send(Frame::UnitsPlan {
                r: r.clone(),
                why: ans.off.as_ref().map(ToString::to_string),
                argv: ans.argv,
                skip: ans.skip.is_some(),
                then: ans.then_build.then_some(sleipnir::proto::Then::Build),
                views: ans.views,
            });
        }
    }
}

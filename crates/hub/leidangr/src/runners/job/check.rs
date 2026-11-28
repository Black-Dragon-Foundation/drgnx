//! The check entity (runners rebuild, item 6). A check is the user's one request for several stages; its state is a view
//! of its stages' ends and nothing else:
//!
//! - [`CheckState::Open`] names the stage jobs that have not ended (its reason: what it waits for);
//! - [`CheckState::Ended`] is the check's end, with every stage's row, written in the same transaction as the end of the
//!   last stage job ([`Store::apply`]), together with the effect that tells it (the outbox's `check-ended`, delivered at
//!   least once, acknowledged by [`Store::told`]).
//!
//! The one writer is the store: [`Store::open_check`] and the end of a stage job. Stopping a check is stopping its stage
//! jobs; it ends when they have. A restart reads the open checks back from the store and ends each whose stages all
//! ended meanwhile.

use super::super::check::{wire_verdict, worst};
use super::super::checks::{CheckRec, JobEnd};
use super::store::Store;
use super::transition::Ctx;
use runstav::methods::runners::CheckEnded;
use std::collections::BTreeMap;

/// A check's one state.
#[derive(Clone, Debug, PartialEq)]
pub enum CheckState {
    /// The stage jobs not ended yet (at least one).
    Open { waiting: Vec<String> },
    /// Every stage ended: the check's end.
    Ended(CheckEnded),
}

impl Store {
    /// Job JOB's test rows: RAN of them ran, FAILED did not pass. Kept beside the job, for its stage's row.
    pub fn put_tests(&mut self, job: &str, ran: u32, failed: u32) -> villa::Result<()> {
        let _stub = (job, ran, failed);
        Ok(())
    }

    /// How job ID ended, as a check's stage row says it (none while it goes on): its end, the machine its last attempt
    /// ran on and when that attempt started (its phase history), and its test rows.
    pub fn job_end(&self, id: &str) -> Option<JobEnd> {
        let _stub = id;
        None
    }

    /// A check REC is under way. REUSED: the stages a pass answered (no job ran them), by job id. It ends at once when no
    /// stage is left to wait for. A check whose id the store holds is refused.
    pub fn open_check(
        &mut self,
        rec: &CheckRec,
        reused: &BTreeMap<String, JobEnd>,
        ctx: &Ctx,
    ) -> villa::Result<CheckState> {
        let _stub = (rec, reused, ctx, wire_verdict, worst);
        Ok(CheckState::Open { waiting: vec![] })
    }

    /// Check ID, with its state.
    pub fn check(&self, id: &str) -> Option<(CheckRec, CheckState)> {
        let _stub = id;
        None
    }

    /// The checks the store holds that have not ended, by id.
    pub fn open_checks(&self) -> Vec<(CheckRec, CheckState)> {
        vec![]
    }

    /// The checks that ended and were not told yet, oldest first.
    pub fn untold(&self) -> Vec<CheckEnded> {
        vec![]
    }

    /// Check ID's end was told: acknowledged. A second call changes nothing.
    pub fn told(&mut self, id: &str) -> villa::Result<()> {
        let _stub = id;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::phase::Site;
    use super::super::testkit::*;
    use super::super::transition::Event;
    use super::*;
    use crate::runners::checks::StageRec;
    use forseti::Verdict;
    use proptest::prelude::*;
    use runstav::methods::runners::{CheckRole, Verdict as Wire};

    fn rec(check: &str, jobs: &[&str]) -> CheckRec {
        CheckRec {
            check: check.into(),
            project: "p1".into(),
            tree: "t1".into(),
            commit: None,
            worktree: None,
            tag: None,
            role: CheckRole::Gate,
            stages: jobs
                .iter()
                .map(|j| StageRec {
                    stage: format!("s-{j}"),
                    job: j.to_string(),
                })
                .collect(),
            artifacts: vec![],
        }
    }

    fn ready(s: &mut Store, ids: &[&str]) {
        for id in ids {
            s.submit(job(id, &[]), &ctx(100)).unwrap();
            s.apply(id, placed(Site::Local, 1, 101), &ctx(101)).unwrap();
        }
    }

    fn end(s: &mut Store, id: &str, v: Verdict, at: u64) {
        s.apply(id, Event::Verdict(v), &ctx(at)).unwrap();
    }

    fn waiting(s: &Store, check: &str) -> Option<Vec<String>> {
        match s.check(check)?.1 {
            CheckState::Open { waiting } => Some(waiting),
            CheckState::Ended(_) => None,
        }
    }

    // [D] pure (a file): the state is a view of the stages' ends, written with the end of the last one
    #[test]
    fn a_check_ends_in_the_transaction_that_ends_its_last_stage() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(dir.path());
        ready(&mut s, &["xj0", "xj1"]);
        let state = s
            .open_check(&rec("c1", &["xj0", "xj1"]), &BTreeMap::new(), &ctx(101))
            .unwrap();
        assert_eq!(
            state,
            CheckState::Open {
                waiting: vec!["xj0".into(), "xj1".into()]
            }
        );
        end(&mut s, "xj0", Verdict::Pass, 110);
        assert_eq!(waiting(&s, "c1"), Some(vec!["xj1".to_string()]));
        assert!(s.untold().is_empty(), "not over yet");
        s.put_tests("xj1", 5, 2).unwrap();
        end(&mut s, "xj1", Verdict::Red, 120);
        let (_, state) = s.check("c1").unwrap();
        let CheckState::Ended(done) = state else {
            panic!("the last stage ended: {state:?}");
        };
        assert_eq!(done.verdict, Wire::Fail, "the worst of its stages");
        assert_eq!(
            done.stages
                .iter()
                .map(|r| (r.job.as_str(), r.verdict, r.tests))
                .collect::<Vec<_>>(),
            vec![("xj0", Wire::Pass, None), ("xj1", Wire::Fail, Some((5, 2)))]
        );
        assert_eq!(done.stages[1].machine, "local");
        assert_eq!((done.stages[1].started, done.stages[1].ended), (101, 120));
        assert_eq!(s.untold(), vec![done.clone()]);
        s.told("c1").unwrap();
        s.told("c1").unwrap();
        assert!(s.untold().is_empty(), "told once");
        assert!(s.open_checks().is_empty());
    }

    // [D] pure (a file): a stage a pass answered has no job; a check of such stages only ends at once
    #[test]
    fn reused_stages_answer_without_a_job_and_a_check_of_only_those_ends_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(dir.path());
        let reused = |v| JobEnd {
            verdict: v,
            tests: Some((3, 0)),
            machine: "r1".into(),
            started: 50,
            ended: 60,
            log: None,
        };
        let only = BTreeMap::from([("xj9".to_string(), reused(Verdict::Pass))]);
        let state = s
            .open_check(&rec("c1", &["xj9"]), &only, &ctx(101))
            .unwrap();
        assert!(matches!(state, CheckState::Ended(ref e) if e.verdict == Wire::Pass));
        assert_eq!(s.untold().len(), 1);
        // a mix: it waits for the job only
        ready(&mut s, &["xj0"]);
        let mix = BTreeMap::from([("xj8".to_string(), reused(Verdict::Pass))]);
        s.open_check(&rec("c2", &["xj8", "xj0"]), &mix, &ctx(102))
            .unwrap();
        assert_eq!(waiting(&s, "c2"), Some(vec!["xj0".to_string()]));
        end(&mut s, "xj0", Verdict::Pass, 110);
        assert!(matches!(s.check("c2").unwrap().1, CheckState::Ended(_)));
        assert!(
            s.open_check(&rec("c2", &["xj0"]), &BTreeMap::new(), &ctx(111))
                .is_err(),
            "a check's id is its own"
        );
    }

    // [D] pure (a file): the restart story: an open check is read back and ends when its stages do; an end not told is
    // told again, one told is not
    #[test]
    fn a_restart_reads_the_open_checks_back_and_tells_an_end_once() {
        let dir = tempfile::tempdir().unwrap();
        {
            let mut s = store(dir.path());
            ready(&mut s, &["xj0", "xj1", "xj2"]);
            s.open_check(&rec("c1", &["xj0", "xj1"]), &BTreeMap::new(), &ctx(101))
                .unwrap();
            s.open_check(&rec("c2", &["xj2"]), &BTreeMap::new(), &ctx(101))
                .unwrap();
            end(&mut s, "xj0", Verdict::Pass, 110);
            end(&mut s, "xj2", Verdict::Pass, 111);
            s.told("c2").unwrap();
        }
        let mut s = reload(dir.path());
        assert_eq!(
            s.open_checks()
                .iter()
                .map(|(r, _)| r.check.as_str())
                .collect::<Vec<_>>(),
            vec!["c1"]
        );
        assert!(s.untold().is_empty(), "c2 was told");
        end(&mut s, "xj1", Verdict::Pass, 120);
        assert_eq!(
            s.untold()
                .iter()
                .map(|e| e.check.as_str())
                .collect::<Vec<_>>(),
            vec!["c1"]
        );
        // a second restart changes nothing
        let s = reload(dir.path());
        assert_eq!(s.untold().len(), 1);
        assert!(s.open_checks().is_empty());
    }

    // [D] pure (a file): stopping a check is stopping its stages: it ends stopped, from any state of them
    #[test]
    fn stopping_every_stage_ends_the_check_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(dir.path());
        ready(&mut s, &["xj0"]);
        s.submit(job("xj1", &[]), &ctx(100)).unwrap();
        s.open_check(&rec("c1", &["xj0", "xj1"]), &BTreeMap::new(), &ctx(101))
            .unwrap();
        let stop = |at| {
            Event::Stop(super::super::phase::Stop {
                by: "you".into(),
                at,
            })
        };
        s.apply("xj1", stop(110), &ctx(110)).unwrap();
        assert_eq!(waiting(&s, "c1"), Some(vec!["xj0".to_string()]));
        s.apply("xj0", stop(111), &ctx(111)).unwrap();
        s.apply("xj0", Event::Verdict(Verdict::Cancelled), &ctx(112))
            .unwrap();
        let CheckState::Ended(done) = s.check("c1").unwrap().1 else {
            panic!("both stages ended");
        };
        assert_eq!(done.verdict, Wire::Stopped);
    }

    #[derive(Clone, Debug)]
    enum Op {
        Place(usize),
        Verdict(usize, u8),
        Stop(usize),
        Told(usize),
        Restart,
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            (0usize..4).prop_map(Op::Place),
            (0usize..4, 0u8..4).prop_map(|(i, v)| Op::Verdict(i, v)),
            (0usize..4).prop_map(Op::Stop),
            (0usize..2).prop_map(Op::Told),
            Just(Op::Restart),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]
        // [D] property: over any sequence of placings, verdicts, stops, tellings and restarts, a check is open exactly
        // while one of its stages has not ended (each open check waits for those, and for no other), its end is the worst
        // of the stages' ends, it is told once, and a restart changes nothing; once every stage is stopped it has ended
        #[test]
        fn a_check_is_open_exactly_while_a_stage_goes_on(
            ops in proptest::collection::vec(op(), 1..30)
        ) {
            let dir = tempfile::tempdir().unwrap();
            let mut s = store(dir.path());
            let ids = ["xj0", "xj1", "xj2", "xj3"];
            for id in ids {
                s.submit(job(id, &[]), &ctx(100)).unwrap();
            }
            // c0 has stages 0 and 1; c1 has stages 1 (shared), 2 and 3
            let checks = [vec!["xj0", "xj1"], vec!["xj1", "xj2", "xj3"]];
            for (i, c) in checks.iter().enumerate() {
                s.open_check(&rec(&format!("c{i}"), c), &BTreeMap::new(), &ctx(100)).unwrap();
            }
            let mut now = 100u64;
            let mut told = [0u32; 2];
            for op in ops {
                now += 1;
                match op {
                    Op::Place(i) => {
                        let n = s.get(ids[i]).unwrap().attempt + 1;
                        tried(&mut s, ids[i], placed(Site::Local, n, now), &ctx(now));
                    }
                    Op::Verdict(i, v) => {
                        let v = match v { 0 => Verdict::Pass, 1 => Verdict::Red, 2 => Verdict::Infra("x".into()), _ => Verdict::Cancelled };
                        tried(&mut s, ids[i], Event::Verdict(v), &ctx(now));
                    }
                    Op::Stop(i) => {
                        let stop = Event::Stop(super::super::phase::Stop { by: "you".into(), at: now });
                        tried(&mut s, ids[i], stop, &ctx(now));
                    }
                    Op::Told(c) => {
                        if matches!(s.check(&format!("c{c}")).map(|x| x.1), Some(CheckState::Ended(_)))
                            && s.untold().iter().any(|e| e.check == format!("c{c}"))
                        {
                            told[c] += 1;
                        }
                        s.told(&format!("c{c}")).unwrap();
                    }
                    Op::Restart => {
                        let before: Vec<_> = (0..2).map(|c| s.check(&format!("c{c}"))).collect();
                        s = reload(dir.path());
                        let after: Vec<_> = (0..2).map(|c| s.check(&format!("c{c}"))).collect();
                        prop_assert_eq!(before, after);
                    }
                }
                for (i, c) in checks.iter().enumerate() {
                    let name = format!("c{i}");
                    let (_, state) = s.check(&name).expect("a check is never forgotten");
                    let still: Vec<String> = c
                        .iter()
                        .filter(|j| s.get(j).unwrap().phase.ended().is_none())
                        .map(|j| j.to_string())
                        .collect();
                    match state {
                        CheckState::Open { waiting } => {
                            prop_assert!(!waiting.is_empty(), "an open check has its reason");
                            prop_assert_eq!(waiting, still);
                        }
                        CheckState::Ended(done) => {
                            prop_assert!(still.is_empty(), "ended with {still:?} going on");
                            let verdicts: Vec<Wire> = c
                                .iter()
                                .map(|j| wire_verdict(&s.get(j).unwrap().phase.ended().unwrap().verdict))
                                .collect();
                            prop_assert_eq!(done.verdict, worst(&verdicts));
                            prop_assert_eq!(done.stages.len(), c.len());
                        }
                    }
                }
            }
            // stop works from every state: stop what goes on, and every check has ended
            for id in ids {
                now += 1;
                if s.get(id).unwrap().phase.ended().is_none() {
                    let stop = Event::Stop(super::super::phase::Stop { by: "you".into(), at: now });
                    tried(&mut s, id, stop, &ctx(now));
                    // a stop here ends at its process's exit
                    tried(&mut s, id, Event::Verdict(Verdict::Cancelled), &ctx(now));
                }
            }
            for i in 0..2 {
                prop_assert!(
                    matches!(s.check(&format!("c{i}")).unwrap().1, CheckState::Ended(_)),
                    "c{i} has ended"
                );
            }
            // each end was told at most once by this run's tellings
            prop_assert!(told.iter().all(|n| *n <= 1));
        }
    }
}

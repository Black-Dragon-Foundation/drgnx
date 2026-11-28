//! What the queue keeps about checks (docs/develop/hub.md, "Runners: checks"): the jobs in flight by identity (a job
//! with the identity of one in flight joins it), the author's recent passes (reused for a day), the checks under way
//! (their end is told once, when every stage's row is final), the waits that were told (once each, at ten minutes) and
//! the chain `jobs why` follows. Pure: the queue feeds it and reads it under its own lock.

use std::collections::{BTreeMap, BTreeSet};

use forseti::cachekey::{self, Cached, Counts, Stored, Want};
use forseti::{JobId, Role};
use runstav::methods::runners::{CheckEnded, CheckRole, StageEnded, Verdict, WhyStep};

use super::check::{wire_verdict, worst};

/// How many recent results are kept: the oldest go first.
const PASSES_KEPT: usize = 4000;

/// A job in flight another job may join.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveJob {
    pub id: String,
    /// The session that started it; none: the user.
    pub by: Option<String>,
    pub at: u64,
}

impl LiveJob {
    /// What the client of a joining check is told.
    pub fn joined_line(&self) -> String {
        let day = self.at % 86400;
        format!(
            "joined job {} (started by {} at {:02}:{:02} UTC)",
            self.id,
            self.by.as_deref().unwrap_or("you"),
            day / 3600,
            day % 3600 / 60
        )
    }
}

/// How a job ended, as its check's row needs it.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct JobEnd {
    pub verdict: forseti::Verdict,
    pub tests: Option<(u32, u32)>,
    pub machine: String,
    pub started: u64,
    pub ended: u64,
    pub log: Option<String>,
}

/// One stage of a check under way.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StageRec {
    pub stage: String,
    pub job: String,
}

/// A check under way.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CheckRec {
    pub check: String,
    pub project: String,
    pub tree: String,
    pub commit: Option<String>,
    pub worktree: Option<String>,
    pub tag: Option<String>,
    pub role: CheckRole,
    pub stages: Vec<StageRec>,
    pub artifacts: Vec<String>,
}

/// A job that has waited long enough to be said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub job: String,
    pub text: String,
}

/// A job as `why` reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobView {
    /// What it does or waits for, in words.
    pub text: String,
    /// The jobs it still waits for.
    pub needs: Vec<String>,
    pub eta_s: Option<u64>,
}

/// How long a job waits before the hub says so, once.
pub const WAIT_NOTICE_S: u64 = 600;

/// A job that has not ended, with its stage's identity and role: what the job store holds of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InFlight {
    pub identity: String,
    pub role: Role,
    pub job: LiveJob,
}

/// The job in flight with IDENTITY under ROLE among LIVE (the oldest, when there are several), if any; an empty
/// identity is never joined.
pub fn join(live: &[InFlight], identity: &str, role: Role) -> Option<LiveJob> {
    if identity.is_empty() {
        return None;
    }
    live.iter()
        .filter(|f| f.identity == identity && f.role == role)
        .min_by_key(|f| (f.job.at, f.job.id.clone()))
        .map(|f| f.job.clone())
}

/// The author's passes, the checks under way and the waits told. Which jobs are in flight, and how a stage ended, are
/// the job store's: the queue reads them there ([`join`], and the `end_of` of [`Checks::ended`]).
#[derive(Default)]
pub struct Checks {
    passes: Vec<Stored>,
    /// Each check under way, with the ends of its stages a reused pass answered (no job of the store's ran them).
    open: Vec<(CheckRec, BTreeMap<String, JobEnd>)>,
    told: BTreeSet<String>,
}

impl Checks {
    /// A result of IDENTITY by job ID, kept for a day ([`cachekey::MAX_AGE_S`]); a red or an infra end is kept as a red,
    /// so it is never answered.
    pub fn record(&mut self, identity: &str, id: &str, counts: Counts, red: bool, now: u64) {
        if identity.is_empty() {
            return;
        }
        self.passes.push(Stored {
            key: identity.to_string(),
            job: JobId(id.to_string()),
            at: now,
            counts,
            red,
        });
        self.passes
            .retain(|s| now.saturating_sub(s.at) <= cachekey::MAX_AGE_S);
        if self.passes.len() > PASSES_KEPT {
            let drop = self.passes.len() - PASSES_KEPT;
            self.passes.drain(..drop);
        }
    }

    /// The pass an author's job of IDENTITY may reuse; none for a gate, a fresh or a timing job, a red, a pass over a day
    /// old, or one the job's expectation no longer accepts.
    pub fn reuse(&self, identity: &str, want: &Want, now: u64) -> Option<Cached> {
        if identity.is_empty() {
            return None;
        }
        cachekey::lookup(&self.passes, identity, now, want)
    }

    /// A check under way.
    pub fn open(&mut self, rec: CheckRec) {
        self.open.push((rec, BTreeMap::new()));
    }

    /// A check under way, some of whose stages a reused pass answered (REUSED); END_OF says how a stage's job ended,
    /// from the store. When none is left to wait for it ends at once.
    pub fn open_with(
        &mut self,
        rec: CheckRec,
        reused: BTreeMap<String, JobEnd>,
        end_of: &dyn Fn(&str) -> Option<JobEnd>,
    ) -> Option<CheckEnded> {
        if let Some(ends) = all_ended(&rec, &reused, end_of) {
            return Some(finish(&rec, &ends));
        }
        self.open.push((rec, reused));
        None
    }

    /// Job ID ended: every check whose stages have all ended now (END_OF reads each stage's end in the store) ends,
    /// once, with every stage.
    pub fn ended(&mut self, id: &str, end_of: &dyn Fn(&str) -> Option<JobEnd>) -> Vec<CheckEnded> {
        let mut done = vec![];
        let mut i = 0;
        while i < self.open.len() {
            let (rec, reused) = &self.open[i];
            let ends = rec
                .stages
                .iter()
                .any(|s| s.job == id)
                .then(|| all_ended(rec, reused, end_of))
                .flatten();
            match ends {
                Some(ends) => {
                    let (rec, _) = self.open.remove(i);
                    done.push(finish(&rec, &ends));
                }
                None => i += 1,
            }
        }
        done
    }

    /// The checks under way that name job ID (their ids).
    pub fn checks_of(&self, id: &str) -> Vec<String> {
        self.open
            .iter()
            .filter(|(r, _)| r.stages.iter().any(|s| s.job == id))
            .map(|(r, _)| r.check.clone())
            .collect()
    }

    /// The checks under way: their records and the stages a reused pass answered.
    pub fn open_checks(&self) -> impl Iterator<Item = &(CheckRec, BTreeMap<String, JobEnd>)> {
        self.open.iter()
    }

    /// The jobs of WAITING (`(id, since, text)`) that waited [`WAIT_NOTICE_S`] by NOW and were not said before.
    pub fn waited(&mut self, waiting: &[(String, u64, String)], now: u64) -> Vec<Notice> {
        self.told.retain(|j| waiting.iter().any(|w| &w.0 == j));
        let mut out = vec![];
        for (id, since, text) in waiting {
            if now.saturating_sub(*since) >= WAIT_NOTICE_S && self.told.insert(id.clone()) {
                out.push(Notice {
                    job: id.clone(),
                    text: format!("job {id} has waited 10 min: {text}"),
                });
            }
        }
        out
    }
}

/// Every stage's end of REC (a reused one, else its job's as END_OF reads it), or none while one goes on.
pub(crate) fn all_ended(
    rec: &CheckRec,
    reused: &BTreeMap<String, JobEnd>,
    end_of: &dyn Fn(&str) -> Option<JobEnd>,
) -> Option<BTreeMap<String, JobEnd>> {
    if rec.stages.is_empty() {
        return None;
    }
    rec.stages
        .iter()
        .map(|s| {
            let end = reused.get(&s.job).cloned().or_else(|| end_of(&s.job))?;
            Some((s.job.clone(), end))
        })
        .collect()
}

pub(crate) fn finish(rec: &CheckRec, ends: &BTreeMap<String, JobEnd>) -> CheckEnded {
    let stages: Vec<StageEnded> = rec
        .stages
        .iter()
        .filter_map(|s| ends.get(&s.job).map(|e| stage_row(s, e)))
        .collect();
    let verdicts: Vec<Verdict> = stages.iter().map(|s| s.verdict).collect();
    CheckEnded {
        check: rec.check.clone(),
        project: rec.project.clone(),
        tree: rec.tree.clone(),
        commit: rec.commit.clone(),
        worktree: rec.worktree.clone(),
        tag: rec.tag.clone(),
        role: rec.role,
        verdict: worst(&verdicts),
        stages,
        artifacts: rec.artifacts.clone(),
    }
}

/// The wait chain of job START: itself, then the job it waits for first, and so on to a job that waits for nothing.
/// `view` answers for a job still in the queue; a job it does not know ended (the chain stops there).
pub fn why(start: &str, view: &dyn Fn(&str) -> Option<JobView>) -> Vec<WhyStep> {
    let mut steps = vec![];
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut cur = start.to_string();
    while let Some(v) = view(&cur) {
        seen.insert(cur.clone());
        let next = v
            .needs
            .iter()
            .find(|n| !seen.contains(*n) && view(n).is_some())
            .cloned();
        steps.push(WhyStep {
            job: cur.clone(),
            text: v.text,
            eta_s: v.eta_s,
        });
        match next {
            Some(n) => cur = n,
            None => break,
        }
    }
    steps
}

/// The stage rows of a check's end as the wire has them (also used by the state of a check).
pub fn stage_row(rec: &StageRec, end: &JobEnd) -> StageEnded {
    StageEnded {
        job: rec.job.clone(),
        stage: rec.stage.clone(),
        verdict: wire_verdict(&end.verdict),
        tests: end.tests,
        machine: end.machine.clone(),
        started: end.started,
        ended: end.ended,
        log: end.log.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use forseti::Expect;

    const T0: u64 = 1_000_000;

    fn counts(ran: u32) -> Counts {
        Counts {
            ran,
            counts_rows: true,
            ..Counts::default()
        }
    }

    fn want() -> Want {
        Want::default()
    }

    fn end(v: forseti::Verdict) -> JobEnd {
        JobEnd {
            verdict: v,
            tests: Some((3, 0)),
            machine: "r1".into(),
            started: T0,
            ended: T0 + 60,
            log: Some("/l".into()),
        }
    }

    fn rec(check: &str, jobs: &[(&str, &str)]) -> CheckRec {
        CheckRec {
            check: check.into(),
            project: "p".into(),
            tree: "tree-1".into(),
            commit: Some("c0ffee".into()),
            worktree: Some("/w".into()),
            tag: Some("t".into()),
            role: CheckRole::Author,
            stages: jobs
                .iter()
                .map(|(s, j)| StageRec {
                    stage: (*s).into(),
                    job: (*j).into(),
                })
                .collect(),
            artifacts: vec!["k1".into()],
        }
    }

    fn flight(id: &str, identity: &str, role: Role, at: u64) -> InFlight {
        InFlight {
            identity: identity.into(),
            role,
            job: LiveJob {
                id: id.into(),
                by: None,
                at,
            },
        }
    }

    /// A stage end lookup over ENDS (a job not in it goes on).
    fn ends_of(ends: &[(&str, forseti::Verdict)]) -> impl Fn(&str) -> Option<JobEnd> + use<> {
        let ends: Vec<(String, forseti::Verdict)> = ends
            .iter()
            .map(|(j, v)| (j.to_string(), v.clone()))
            .collect();
        move |id: &str| {
            ends.iter()
                .find(|(j, _)| j == id)
                .map(|(_, v)| end(v.clone()))
        }
    }

    /// [D] pure
    #[test]
    fn an_identical_job_in_flight_is_joined() {
        let mut live = vec![flight("j1", "ident", Role::Author, T0)];
        let j = join(&live, "ident", Role::Author).expect("joined");
        assert_eq!(j.id, "j1");
        assert!(join(&live, "other", Role::Author).is_none());
        // of two in flight, the oldest is joined
        live.push(flight("j0", "ident", Role::Author, T0 - 5));
        assert_eq!(join(&live, "ident", Role::Author).unwrap().id, "j0");
        // when none is in flight there is nothing to join
        assert!(join(&[], "ident", Role::Author).is_none());
    }

    /// [D] pure
    #[test]
    fn a_gate_and_an_author_job_never_join() {
        let mut live = vec![flight("j1", "ident", Role::Author, T0)];
        assert!(join(&live, "ident", Role::Gate).is_none());
        live.push(flight("g1", "ident", Role::Gate, T0));
        assert_eq!(join(&live, "ident", Role::Gate).unwrap().id, "g1");
        assert_eq!(join(&live, "ident", Role::Author).unwrap().id, "j1");
    }

    /// [D] pure
    #[test]
    fn a_job_without_identity_is_never_joined() {
        // a timing or a fresh job carries an empty identity
        let live = vec![flight("t1", "", Role::Author, T0)];
        assert!(join(&live, "", Role::Author).is_none());
    }

    /// [D] pure
    #[test]
    fn joined_lines_say_joined() {
        let by_user = LiveJob {
            id: "j7".into(),
            by: None,
            at: T0,
        };
        let by_agent = LiveJob {
            id: "j8".into(),
            by: Some("s-12".into()),
            at: T0,
        };
        assert_eq!(
            by_user.joined_line(),
            "joined job j7 (started by you at 13:46 UTC)"
        );
        assert_eq!(
            by_agent.joined_line(),
            "joined job j8 (started by s-12 at 13:46 UTC)"
        );
    }

    /// [D] pure
    #[test]
    fn an_author_pass_is_reused_for_a_day() {
        let mut c = Checks::default();
        c.record("ident", "j1", counts(3), false, T0);
        let hit = c.reuse("ident", &want(), T0 + 3600).expect("reused");
        assert_eq!((hit.job.0.as_str(), hit.at), ("j1", T0));
        assert!(c.reuse("ident", &want(), T0 + 24 * 3600 + 1).is_none());
        assert!(c.reuse("other", &want(), T0 + 1).is_none());
    }

    /// [D] pure
    #[test]
    fn a_gate_never_reuses_a_pass() {
        let mut c = Checks::default();
        c.record("ident", "j1", counts(3), false, T0);
        let gate = Want {
            gate: true,
            ..want()
        };
        assert!(c.reuse("ident", &gate, T0 + 1).is_none());
        for w in [
            Want {
                fresh: true,
                ..want()
            },
            Want {
                timing: true,
                ..want()
            },
        ] {
            assert!(c.reuse("ident", &w, T0 + 1).is_none());
        }
    }

    /// [D] pure
    #[test]
    fn a_red_is_never_reused() {
        let mut c = Checks::default();
        c.record("ident", "j1", counts(3), true, T0);
        assert!(c.reuse("ident", &want(), T0 + 1).is_none());
        // and a pass the job's current expectation no longer accepts is not reused either
        c.record("ident2", "j2", counts(1), false, T0);
        let strict = Want {
            expect: Expect {
                min_ran: Some(5),
                max_skipped: None,
            },
            ..want()
        };
        assert!(c.reuse("ident2", &strict, T0 + 1).is_none());
    }

    /// [D] pure
    #[test]
    fn a_finished_check_emits_check_ended_once_with_every_stage() {
        let mut c = Checks::default();
        c.open(rec("c1", &[("fmt", "j1"), ("unit", "j2")]));
        assert_eq!(c.checks_of("j1"), ["c1"]);
        // the first stage ended: the check is not over
        let one = ends_of(&[("j1", forseti::Verdict::Pass)]);
        assert!(c.ended("j1", &one).is_empty());
        let both = ends_of(&[
            ("j1", forseti::Verdict::Pass),
            ("j2", forseti::Verdict::Red),
        ]);
        let done = c.ended("j2", &both);
        assert_eq!(done.len(), 1, "{done:?}");
        let e = &done[0];
        assert_eq!(
            (e.check.as_str(), e.project.as_str(), e.tree.as_str()),
            ("c1", "p", "tree-1")
        );
        assert_eq!(e.commit.as_deref(), Some("c0ffee"));
        assert_eq!(e.worktree.as_deref(), Some("/w"));
        assert_eq!(e.tag.as_deref(), Some("t"));
        assert_eq!(e.role, CheckRole::Author);
        assert_eq!(e.verdict, Verdict::Fail);
        let stages: Vec<(&str, &str, Verdict)> = e
            .stages
            .iter()
            .map(|s| (s.stage.as_str(), s.job.as_str(), s.verdict))
            .collect();
        assert_eq!(
            stages,
            [("fmt", "j1", Verdict::Pass), ("unit", "j2", Verdict::Fail)]
        );
        assert_eq!(e.artifacts, ["k1"]);
        assert_eq!(e.stages[0].machine, "r1");
        assert_eq!((e.stages[0].started, e.stages[0].ended), (T0, T0 + 60));
        // told once: a repeated end of the same job says nothing
        assert!(c.ended("j2", &both).is_empty());
        assert!(c.checks_of("j2").is_empty());
    }

    /// [D] pure
    #[test]
    fn an_infra_stage_makes_the_check_infra_and_a_cancelled_one_stopped() {
        let mut c = Checks::default();
        c.open(rec("c1", &[("a", "j1"), ("b", "j2")]));
        let ends = ends_of(&[
            ("j1", forseti::Verdict::Infra("disk".into())),
            ("j2", forseti::Verdict::Cancelled),
        ]);
        let done = c.ended("j2", &ends);
        assert_eq!(done[0].verdict, Verdict::Infra);
        assert_eq!(done[0].stages[1].verdict, Verdict::Stopped);
    }

    /// [D] pure
    #[test]
    fn two_checks_that_share_a_joined_job_each_end_once() {
        let mut c = Checks::default();
        c.open(rec("c1", &[("unit", "j1")]));
        c.open(rec("c2", &[("unit", "j1")]));
        let done = c.ended("j1", &ends_of(&[("j1", forseti::Verdict::Pass)]));
        let mut ids: Vec<&str> = done.iter().map(|e| e.check.as_str()).collect();
        ids.sort();
        assert_eq!(ids, ["c1", "c2"]);
    }

    /// [D] pure
    #[test]
    fn a_wait_over_ten_minutes_notifies_once() {
        let mut c = Checks::default();
        let waiting = vec![("j1".to_string(), T0, "needs 2048 MiB".to_string())];
        assert!(c.waited(&waiting, T0 + WAIT_NOTICE_S - 1).is_empty());
        let n = c.waited(&waiting, T0 + WAIT_NOTICE_S);
        assert_eq!(n.len(), 1);
        assert_eq!(n[0].job, "j1");
        assert!(
            n[0].text.contains("needs 2048 MiB") && n[0].text.contains("10 min"),
            "{}",
            n[0].text
        );
        // once: later ticks say nothing more of it
        assert!(c.waited(&waiting, T0 + WAIT_NOTICE_S + 120).is_empty());
        // a second job that waits is its own notice
        let two = vec![
            waiting[0].clone(),
            (
                "j2".to_string(),
                T0 + 100,
                "behind priority 2 work".to_string(),
            ),
        ];
        let n = c.waited(&two, T0 + 100 + WAIT_NOTICE_S);
        assert_eq!(n.iter().map(|n| n.job.as_str()).collect::<Vec<_>>(), ["j2"]);
    }

    fn chain() -> impl Fn(&str) -> Option<JobView> {
        let jobs: BTreeMap<&str, JobView> = BTreeMap::from([
            (
                "c",
                JobView {
                    text: "waits for job b".into(),
                    needs: vec!["b".into()],
                    eta_s: Some(30),
                },
            ),
            (
                "b",
                JobView {
                    text: "waits for job a".into(),
                    needs: vec!["a".into()],
                    eta_s: Some(20),
                },
            ),
            (
                "a",
                JobView {
                    text: "needs 4096 MiB of memory; 512 MiB is free for jobs".into(),
                    needs: vec![],
                    eta_s: Some(10),
                },
            ),
        ]);
        move |id: &str| jobs.get(id).cloned()
    }

    /// [D] pure
    #[test]
    fn why_follows_needs_to_the_end() {
        let steps = why("c", &chain());
        let got: Vec<(&str, &str)> = steps
            .iter()
            .map(|s| (s.job.as_str(), s.text.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("c", "waits for job b"),
                ("b", "waits for job a"),
                ("a", "needs 4096 MiB of memory; 512 MiB is free for jobs"),
            ]
        );
        assert_eq!(steps[2].eta_s, Some(10));
        // a job that ended is where the chain stops; an unknown job has no steps
        assert!(why("zz", &chain()).is_empty());
        assert_eq!(why("b", &chain()).len(), 2);
    }

    /// [D] pure
    #[test]
    fn why_stops_on_a_cycle() {
        let view = |id: &str| {
            Some(JobView {
                text: "waits".into(),
                needs: vec![if id == "x" { "y".into() } else { "x".into() }],
                eta_s: None,
            })
        };
        assert_eq!(why("x", &view).len(), 2);
    }
}

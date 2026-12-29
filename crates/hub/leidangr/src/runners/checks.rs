//! What the queue keeps about checks (docs/develop/hub.md, "Runners: checks"): only the waits that were told (once each,
//! at ten minutes, [`Checks`]). The rest is the job store's, read at each look: the jobs in flight by identity (a job
//! with the identity of one in flight joins it), the passes, the checks under way (their end is told once, when every
//! stage's row is final). This module also has the pure helpers for them and the chain `jobs why` follows. The queue's
//! owner thread is its one caller.

use std::collections::{BTreeMap, BTreeSet};

use forseti::Role;
use runstav::methods::runners::{
    CheckEnded, CheckRole, Refusal, StageEnded, TestRow, Verdict, WhyStep,
};

use super::check::{wire_verdict, worst};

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
    /// Each test it ran, by name and verdict.
    #[serde(default)]
    pub rows: Vec<TestRow>,
}

/// One stage of a check under way.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StageRec {
    pub stage: String,
    pub job: String,
    /// The command its job runs.
    #[serde(default)]
    pub command: Option<String>,
    /// The selector the stage word asked for (`STAGE=SELECTOR`).
    #[serde(default)]
    pub filter: Option<String>,
    /// The stages it needs, by name (its plan's edges: the critical path of a check follows them).
    #[serde(default)]
    pub needs: Vec<String>,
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
    /// Who asked for it: the session's id, or `user`; empty for a check an older hub wrote.
    #[serde(default)]
    pub submitter: String,
    /// The stages of the project file's pipeline in order, the ones this check did not ask for among them; empty for a
    /// check an older hub wrote (its asked stages are then all there is).
    #[serde(default)]
    pub pipeline: Vec<String>,
    /// Why the hub refused the check before it made a job (it then has no stages): its record ends at once, with this
    /// reason. None: a check that runs.
    #[serde(default)]
    pub refused: Option<Refusal>,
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

/// The waits that were told. The jobs in flight, the passes and the checks under way (with how a stage ended) are the
/// job store's: the queue reads them there ([`join`], [`super::job::Store::reuse`], [`super::job::Store::check`]).
#[derive(Default)]
pub struct Checks {
    told: BTreeSet<String>,
}

impl Checks {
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

/// A selector that no stage matched a row of fails the check: the stages that were given the same selector (`conformance=GLOB`
/// gives it to every shard, and the shards that own no row of it end 0 with a count of 0) passed with `ran` 0 in all. The
/// first stage of that group then fails, with a row that names the selector (`no row matches GLOB`), so the gate never
/// takes a selection that ran nothing for a pass. A stage with no count (a reused pass, a parser with no rows) leaves its
/// group alone.
fn no_row_matches(stages: &mut [StageEnded]) {
    let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, s) in stages.iter().enumerate() {
        if let Some(f) = s.filter.as_deref().filter(|f| !f.is_empty()) {
            groups.entry(f.to_string()).or_default().push(i);
        }
    }
    for (glob, at) in groups {
        let counted = at
            .iter()
            .all(|i| stages[*i].verdict == Verdict::Pass && stages[*i].tests.is_some());
        let ran: u32 = at
            .iter()
            .filter_map(|i| stages[*i].tests)
            .map(|t| t.0)
            .sum();
        if counted && ran == 0 {
            let first = &mut stages[at[0]];
            first.verdict = Verdict::Fail;
            first.rows.push(TestRow {
                name: format!("no row matches {glob}"),
                verdict: runstav::methods::runners::TestVerdict::Fail,
            });
        }
    }
}

pub(crate) fn finish(rec: &CheckRec, ends: &BTreeMap<String, JobEnd>) -> CheckEnded {
    let mut stages: Vec<StageEnded> = rec
        .stages
        .iter()
        .filter_map(|s| ends.get(&s.job).map(|e| stage_row(s, e)))
        .collect();
    no_row_matches(&mut stages);
    let verdicts: Vec<Verdict> = stages.iter().map(|s| s.verdict).collect();
    CheckEnded {
        check: rec.check.clone(),
        project: rec.project.clone(),
        tree: rec.tree.clone(),
        commit: rec.commit.clone(),
        worktree: rec.worktree.clone(),
        tag: rec.tag.clone(),
        role: rec.role,
        // a refused check ran nothing: it fails, with its reason
        verdict: match rec.refused {
            Some(_) => Verdict::Fail,
            None => worst(&verdicts),
        },
        stages,
        artifacts: rec.artifacts.clone(),
        refused: rec.refused.clone().map(Box::new),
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
        rows: end.rows.clone(),
        command: rec.command.clone(),
        filter: rec.filter.clone(),
        test_set: test_set(&end.rows),
    }
}

/// The hash of the names of ROWS, in any order: the same tests are one set (none: no rows).
fn test_set(rows: &[TestRow]) -> Option<String> {
    use sha2::{Digest, Sha256};
    if rows.is_empty() {
        return None;
    }
    let mut names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
    names.sort_unstable();
    let sum = Sha256::digest(names.join("\n").as_bytes());
    Some(sum.iter().take(8).map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: u64 = 1_000_000;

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

    /// The stage rows of a check whose stages were given FILTER, each with its `ran` count (none: a stage with no count).
    fn stages_given(filter: &str, ran: &[Option<u32>]) -> Vec<StageEnded> {
        ran.iter()
            .enumerate()
            .map(|(i, r)| StageEnded {
                job: format!("j{i}"),
                stage: format!("conformance-{}", i + 1),
                verdict: Verdict::Pass,
                tests: r.map(|n| (n, 0)),
                machine: "desktop".into(),
                started: 0,
                ended: 0,
                log: None,
                rows: vec![],
                command: None,
                filter: Some(filter.into()),
                test_set: None,
            })
            .collect()
    }

    /// [D] pure (F14): `conformance=GLOB` gives the glob to every shard; the shards with no row of it end 0 with a count of
    /// 0, and the check passes when one shard had a row, and fails with `no row matches GLOB` when none had.
    #[test]
    fn a_selector_that_no_stage_matched_fails_the_check_and_one_that_one_matched_passes() {
        let mut some = stages_given("runners/jobs-*", &[Some(0), Some(2), Some(0)]);
        no_row_matches(&mut some);
        assert!(some.iter().all(|s| s.verdict == Verdict::Pass), "{some:?}");
        assert!(some.iter().all(|s| s.rows.is_empty()));
        let mut none = stages_given("runners/jobs-*", &[Some(0), Some(0), Some(0)]);
        no_row_matches(&mut none);
        assert_eq!(none[0].verdict, Verdict::Fail);
        assert_eq!(none[0].rows[0].name, "no row matches runners/jobs-*");
        assert!(none[1..].iter().all(|s| s.verdict == Verdict::Pass));
        assert_eq!(
            worst(&none.iter().map(|s| s.verdict).collect::<Vec<_>>()),
            Verdict::Fail
        );
        // one stage with its own selector that ran nothing fails the same way
        let mut one = stages_given("nope/*", &[Some(0)]);
        no_row_matches(&mut one);
        assert_eq!(one[0].verdict, Verdict::Fail);
    }

    /// [D] pure: a stage with no count (a reused pass, a parser with no rows), a failed stage and a stage with no
    /// selector leave their group alone: the rule reads counts, never guesses.
    #[test]
    fn a_stage_without_a_count_or_a_selector_is_never_failed_for_no_row() {
        let mut unknown = stages_given("g/*", &[Some(0), None]);
        no_row_matches(&mut unknown);
        assert!(unknown.iter().all(|s| s.verdict == Verdict::Pass));
        let mut red = stages_given("g/*", &[Some(0), Some(0)]);
        red[1].verdict = Verdict::Fail;
        no_row_matches(&mut red);
        assert!(red[0].rows.is_empty(), "the red stage's own failure stands");
        let mut plain = stages_given("g/*", &[Some(0)]);
        plain[0].filter = None;
        no_row_matches(&mut plain);
        assert_eq!(plain[0].verdict, Verdict::Pass);
    }
}

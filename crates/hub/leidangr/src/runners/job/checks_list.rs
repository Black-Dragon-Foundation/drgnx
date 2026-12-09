//! The checks list (`jobs/checks`): the pure part. The owner reads the check records and the job rows into [`CheckIn`]s;
//! this module chooses which checks are listed ([`choose`]), says how each stage stands and which stages set the time
//! of the check ([`line_of`], [`critical_path`]). Nothing here reads a store.

use runstav::methods::runners::{CheckLine, StageCell, StageWord};

/// One stage of a check, as the owner read it.
#[derive(Clone, Debug, PartialEq)]
pub struct StageIn {
    pub stage: String,
    /// Its job; none for a stage the check did not ask for.
    pub job: Option<String>,
    pub word: StageWord,
    /// The stages it needs, by name.
    pub needs: Vec<String>,
    /// Seconds it ran or has run; for a waiting stage the seconds its history expects; none when nothing says.
    pub secs: Option<f64>,
    /// A running stage's `(ended, total)` units or tests, when they are known.
    pub progress: Option<(u32, u32)>,
}

/// One check, as the owner read it.
#[derive(Clone, Debug, PartialEq)]
pub struct CheckIn {
    pub check: String,
    pub submitter: String,
    pub project: String,
    pub started: u64,
    /// When its last stage ended; none while it is open.
    pub ended: Option<u64>,
    pub stages: Vec<StageIn>,
}

/// The checks to list from CHECKS (newest first): every open one, then the first LIMIT ended ones, in the same order.
pub fn choose(checks: Vec<CheckIn>, limit: usize) -> Vec<CheckIn> {
    let (open, ended): (Vec<CheckIn>, Vec<CheckIn>) =
        checks.into_iter().partition(|c| c.ended.is_none());
    open.into_iter()
        .chain(ended.into_iter().take(limit))
        .collect()
}

/// The stages that set the time of a check: from STAGES, each `(name, needs, seconds)`, the chain of needs whose seconds
/// add up to the most, first stage first. A need that is not among STAGES counts as none.
pub fn critical_path(stages: &[(String, Vec<String>, f64)]) -> Vec<String> {
    // the longest chain that ends at stage I, and the need before it on that chain; a need cycle ends the chain
    fn best(
        stages: &[(String, Vec<String>, f64)],
        i: usize,
        seen: &mut Vec<usize>,
    ) -> (f64, Vec<usize>) {
        seen.push(i);
        let (_, needs, secs) = &stages[i];
        let mut tail: (f64, Vec<usize>) = (0.0, vec![]);
        for n in needs {
            let Some(j) = stages.iter().position(|s| &s.0 == n) else {
                continue;
            };
            if seen.contains(&j) {
                continue;
            }
            let b = best(stages, j, seen);
            if b.0 > tail.0 {
                tail = b;
            }
        }
        seen.pop();
        let mut chain = tail.1;
        chain.push(i);
        (tail.0 + secs.max(0.0), chain)
    }
    let mut top: Option<(f64, Vec<usize>)> = None;
    for i in 0..stages.len() {
        let b = best(stages, i, &mut vec![]);
        if top.as_ref().is_none_or(|t| b.0 > t.0) {
            top = Some(b);
        }
    }
    top.map(|t| t.1.into_iter().map(|i| stages[i].0.clone()).collect())
        .unwrap_or_default()
}

/// CHECK's line: each stage's cell with its percent and seconds, and the critical path marked.
pub fn line_of(c: &CheckIn) -> CheckLine {
    let asked: Vec<(String, Vec<String>, f64)> = c
        .stages
        .iter()
        .filter(|s| s.word != StageWord::NotAsked)
        .map(|s| (s.stage.clone(), s.needs.clone(), s.secs.unwrap_or(0.0)))
        .collect();
    let path = critical_path(&asked);
    CheckLine {
        check: c.check.clone(),
        submitter: c.submitter.clone(),
        project: c.project.clone(),
        started: c.started,
        ended: c.ended,
        stages: c
            .stages
            .iter()
            .map(|s| {
                let asked = s.word != StageWord::NotAsked;
                StageCell {
                    stage: s.stage.clone(),
                    job: s.job.clone().filter(|_| asked),
                    word: s.word,
                    percent: match (s.word, s.progress) {
                        (StageWord::Running, Some((done, total))) if total > 0 => {
                            // a running stage is never at 100: it has not ended
                            Some(
                                u8::try_from((u64::from(done) * 100 / u64::from(total)).min(99))
                                    .unwrap_or(99),
                            )
                        }
                        _ => None,
                    },
                    secs: s.secs.filter(|_| asked).map(|t| t.max(0.0).round() as u64),
                    critical: asked && path.contains(&s.stage),
                }
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stage(name: &str, word: StageWord, needs: &[&str], secs: Option<f64>) -> StageIn {
        StageIn {
            stage: name.into(),
            job: (word != StageWord::NotAsked).then(|| format!("j-{name}")),
            word,
            needs: needs.iter().map(|n| n.to_string()).collect(),
            secs,
            progress: None,
        }
    }

    fn check(name: &str, started: u64, ended: Option<u64>) -> CheckIn {
        CheckIn {
            check: name.into(),
            submitter: "user".into(),
            project: "p".into(),
            started,
            ended,
            stages: vec![stage("fmt", StageWord::Pass, &[], Some(1.0))],
        }
    }

    /// [D] pure (D8): every open check is listed, and of the ended ones the last LIMIT (the input is newest first).
    #[test]
    fn the_checks_list_gives_running_and_the_last_n_ended() {
        // newest first: two open checks among 25 ended ones
        let mut all = vec![];
        for n in (0..27u64).rev() {
            let open = n == 26 || n == 10;
            all.push(check(&format!("c{n}"), 100 + n, (!open).then_some(200 + n)));
        }
        let got = choose(all, 20);
        let names: Vec<&str> = got.iter().map(|c| c.check.as_str()).collect();
        assert_eq!(got.len(), 22, "{names:?}");
        assert_eq!(&names[..2], ["c26", "c10"], "the open ones lead: {names:?}");
        assert_eq!(names[2], "c25", "{names:?}");
        assert_eq!(names[21], "c5", "{names:?}");
        assert!(
            !names.contains(&"c4") && !names.contains(&"c0"),
            "the older ended ones are left out: {names:?}"
        );
    }

    /// [D] pure (D8): each stage's cell says its word; a running stage says its percent (3 of 12 is 25); a stage the check
    /// did not ask for has no job and no seconds; a stage off the critical path is not marked.
    #[test]
    fn stage_cells_say_each_state() {
        let mut running = stage("nextest", StageWord::Running, &["build"], Some(30.0));
        running.progress = Some((3, 12));
        let c = CheckIn {
            check: "c1".into(),
            submitter: "s7".into(),
            project: "p".into(),
            started: 100,
            ended: None,
            stages: vec![
                stage("fmt", StageWord::Pass, &[], Some(2.0)),
                stage("clippy", StageWord::Red, &[], Some(40.0)),
                stage("deny", StageWord::RedInfra, &[], Some(1.0)),
                stage("build", StageWord::Cached, &[], None),
                running,
                stage("doctest", StageWord::Waiting, &["build"], Some(90.0)),
                stage("conformance", StageWord::NotAsked, &[], None),
            ],
        };
        let l = line_of(&c);
        assert_eq!(
            (l.submitter.as_str(), l.started, l.ended),
            ("s7", 100, None)
        );
        let words: Vec<StageWord> = l.stages.iter().map(|s| s.word).collect();
        assert_eq!(
            words,
            [
                StageWord::Pass,
                StageWord::Red,
                StageWord::RedInfra,
                StageWord::Cached,
                StageWord::Running,
                StageWord::Waiting,
                StageWord::NotAsked
            ]
        );
        let nextest = &l.stages[4];
        assert_eq!(nextest.percent, Some(25));
        assert_eq!(nextest.secs, Some(30));
        assert_eq!(
            l.stages[5].secs,
            Some(90),
            "a waiting stage: its expected time"
        );
        assert_eq!(l.stages[5].percent, None);
        let off = &l.stages[6];
        assert_eq!(
            (off.job.as_deref(), off.secs, off.critical),
            (None, None, false)
        );
        assert_eq!(l.stages[0].job.as_deref(), Some("j-fmt"));
    }

    /// [D] pure (D8): the critical path is the chain of needs that takes the longest, first stage first.
    #[test]
    fn the_critical_path_follows_needs_and_time() {
        let s = |n: &str, needs: &[&str], t: f64| {
            (
                n.to_string(),
                needs.iter().map(|x| x.to_string()).collect::<Vec<_>>(),
                t,
            )
        };
        let stages = vec![
            s("fmt", &[], 1.0),
            s("clippy", &[], 4.0),
            s("build", &[], 6.0),
            s("nextest", &["build"], 7.0),
            s("doctest", &["build"], 2.0),
        ];
        assert_eq!(critical_path(&stages), ["build", "nextest"]);
        // a stage alone is its own path; none gives none
        assert_eq!(critical_path(&stages[..1]), ["fmt"]);
        assert_eq!(critical_path(&[]), Vec::<String>::new());
        // the cells mark exactly those stages
        let c = CheckIn {
            check: "c1".into(),
            submitter: "user".into(),
            project: "p".into(),
            started: 0,
            ended: None,
            stages: vec![
                stage("fmt", StageWord::Pass, &[], Some(1.0)),
                stage("build", StageWord::Pass, &[], Some(6.0)),
                stage("nextest", StageWord::Running, &["build"], Some(7.0)),
                stage("doctest", StageWord::Pass, &["build"], Some(2.0)),
            ],
        };
        let l = line_of(&c);
        let marked: Vec<&str> = l
            .stages
            .iter()
            .filter(|s| s.critical)
            .map(|s| s.stage.as_str())
            .collect();
        assert_eq!(marked, ["build", "nextest"]);
    }
}

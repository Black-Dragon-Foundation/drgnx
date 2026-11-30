//! The process gates (work tracking §5.13, "Evidence from the harness"): red, green and mutations, decided from the
//! harness's own run records. Pure functions over [`RunView`]s: a run is read from a record the hub wrote, never from
//! what an agent says. A row's class is [`forseti::RowClass`], as `redfirst` reads it: an assertion is a red; a compile
//! error, a timeout and a crash are not (a compile error only for a row the plan marks `red: compile`).

use forseti::{Row, RowClass, RowVerdict};
use saga::record::{MutationRow, RedRow};

/// How a stage of a run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StageVerdict {
    Pass,
    Fail,
    /// The machine's: no result (a kill, a timeout, a lost link).
    Infra,
    Stopped,
}

/// One stage of a run: its verdict, how many tests it counted and its rows by name.
#[derive(Clone, Debug, PartialEq)]
pub struct StageView {
    pub stage: String,
    pub verdict: StageVerdict,
    pub tests: Option<(u32, u32)>,
    pub rows: Vec<Row>,
    /// The selector a filtered run ran with (a red run that names its rows).
    pub filter: Option<String>,
    /// The hash of the listed test names.
    pub test_set: Option<String>,
}

/// A run record as the gates read it.
#[derive(Clone, Debug, PartialEq)]
pub struct RunView {
    pub id: String,
    /// The frozen tree's key: the commit's tree, then `:` and the overlay's key.
    pub tree: String,
    /// Every stage passed.
    pub pass: bool,
    pub stages: Vec<StageView>,
    /// The mutation (`m34`) this run is the run of, when it is one.
    pub mutant: Option<String>,
}

/// The trees of the commits of a task's `base..head`, oldest first.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct BranchTrees {
    pub trees: Vec<String>,
}

/// Why a red row is not red.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotRedWhy {
    DidNotRun,
    Passed,
    /// A stage that is no test stage failed (a build, a lint): nothing says the test fails.
    BuildError,
    Timeout,
    Crash,
    /// The tests did not compile, and the row is not marked `red: compile`.
    CompileNotMarked,
    /// The run is of a tree outside the task's `base..head`.
    OtherTree,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RedVerdict {
    Red { run: String },
    CompileRed { run: String },
    NotRed { row: String, why: NotRedWhy },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GreenRefused {
    /// No run of a tree later than the red run.
    NoLaterRun,
    /// A later run has this row failing or not run.
    RowNotPassing(String),
    /// A later run has the rows passing, but the rest of the gate is not green.
    RestNotGreen(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MutantVerdict {
    /// The run of the mutant turned its row red.
    Caught {
        run: String,
    },
    /// The run of the mutant left its row green or not run.
    Survived {
        run: String,
    },
    NotRun,
}

impl BranchTrees {
    /// The place of RUN's tree among the trees (its overlay's key is ignored); none: not of this branch.
    pub fn position(&self, run: &RunView) -> Option<usize> {
        let tree = run.tree.split(':').next().unwrap_or_default();
        self.trees.iter().position(|t| t == tree)
    }
}

/// A stage that runs tests: its name says so.
fn is_test_stage(s: &StageView) -> bool {
    s.stage.contains("test")
}

/// The row NAME in the test stages of RUN.
fn row_in<'a>(run: &'a RunView, name: &str) -> Option<&'a Row> {
    run.stages
        .iter()
        .filter(|s| is_test_stage(s))
        .flat_map(|s| s.rows.iter())
        .find(|r| r.name == name)
}

/// How one red row stands in RUN: `Ok(true)` it failed on an assertion, `Ok(false)` the tests did not compile and the
/// plan marks the row `red: compile`, else why it is not red.
fn row_red(run: &RunView, row: &RedRow) -> Result<bool, NotRedWhy> {
    if let Some(r) = row_in(run, &row.name) {
        return match (r.verdict, r.class) {
            (RowVerdict::Fail, Some(RowClass::Crash)) => Err(NotRedWhy::Crash),
            (RowVerdict::Fail, Some(RowClass::Timeout | RowClass::Infra)) => {
                Err(NotRedWhy::Timeout)
            }
            (RowVerdict::Fail, Some(RowClass::Build)) => {
                if row.compile {
                    Ok(false)
                } else {
                    Err(NotRedWhy::CompileNotMarked)
                }
            }
            (RowVerdict::Fail, _) => Ok(true),
            _ => Err(NotRedWhy::Passed),
        };
    }
    let tests: Vec<&StageView> = run.stages.iter().filter(|s| is_test_stage(s)).collect();
    if tests
        .iter()
        .any(|s| matches!(s.verdict, StageVerdict::Infra | StageVerdict::Stopped))
    {
        return Err(NotRedWhy::Timeout);
    }
    if tests
        .iter()
        .any(|s| s.verdict == StageVerdict::Fail && s.rows.is_empty())
    {
        return if row.compile {
            Ok(false)
        } else {
            Err(NotRedWhy::CompileNotMarked)
        };
    }
    if run
        .stages
        .iter()
        .any(|s| !is_test_stage(s) && s.verdict != StageVerdict::Pass)
    {
        return Err(NotRedWhy::BuildError);
    }
    Err(NotRedWhy::DidNotRun)
}

/// The task's red: every one of ROWS ran and failed on an assertion in one run of RUNS whose tree is of BRANCH.
pub fn red(rows: &[RedRow], runs: &[RunView], branch: &BranchTrees) -> RedVerdict {
    let first = |why| RedVerdict::NotRed {
        row: rows.first().map(|r| r.name.clone()).unwrap_or_default(),
        why,
    };
    let mine: Vec<&RunView> = runs
        .iter()
        .filter(|r| branch.position(r).is_some())
        .collect();
    if mine.is_empty() {
        return first(if runs.is_empty() {
            NotRedWhy::DidNotRun
        } else {
            NotRedWhy::OtherTree
        });
    }
    // the run that has the most red rows is told; of equals, the later one
    let mut best: Option<(usize, RedVerdict)> = None;
    for run in mine {
        let mut done = 0;
        let mut compile = false;
        let mut verdict = None;
        for row in rows {
            match row_red(run, row) {
                Ok(c) => {
                    done += 1;
                    compile |= !c;
                }
                Err(why) => {
                    verdict = Some(RedVerdict::NotRed {
                        row: row.name.clone(),
                        why,
                    });
                    break;
                }
            }
        }
        let v = verdict.unwrap_or(if compile {
            RedVerdict::CompileRed {
                run: run.id.clone(),
            }
        } else {
            RedVerdict::Red {
                run: run.id.clone(),
            }
        });
        if best.as_ref().is_none_or(|(n, _)| done >= *n) {
            best = Some((done, v));
        }
    }
    best.map_or_else(|| first(NotRedWhy::DidNotRun), |(_, v)| v)
}

/// The task's green after the red run RED_RUN: the id of the first run of a later tree of BRANCH in which every one of
/// ROWS passes and the rest of the gate is green.
pub fn green(
    rows: &[RedRow],
    red_run: &RunView,
    runs: &[RunView],
    branch: &BranchTrees,
) -> Result<String, GreenRefused> {
    let Some(at) = branch.position(red_run) else {
        return Err(GreenRefused::NoLaterRun);
    };
    let mut refused = GreenRefused::NoLaterRun;
    for run in runs {
        if !branch.position(run).is_some_and(|p| p > at) {
            continue;
        }
        if let Some(bad) = rows
            .iter()
            .find(|r| row_in(run, &r.name).is_none_or(|x| x.verdict != RowVerdict::Pass))
        {
            if matches!(refused, GreenRefused::NoLaterRun) {
                refused = GreenRefused::RowNotPassing(bad.name.clone());
            }
        } else if run.pass {
            return Ok(run.id.clone());
        } else {
            refused = GreenRefused::RestNotGreen(run.id.clone());
        }
    }
    Err(refused)
}

/// Each mutation of TABLE with what the runs of RUNS say of it.
pub fn mutations(table: &[MutationRow], runs: &[RunView]) -> Vec<(String, MutantVerdict)> {
    table
        .iter()
        .map(|m| {
            let verdict = match runs
                .iter()
                .rev()
                .find(|r| r.mutant.as_deref() == Some(m.m.as_str()))
            {
                None => MutantVerdict::NotRun,
                Some(r) if row_in(r, &m.row).is_some_and(Row::failed) => {
                    MutantVerdict::Caught { run: r.id.clone() }
                }
                Some(r) => MutantVerdict::Survived { run: r.id.clone() },
            };
            (m.m.clone(), verdict)
        })
        .collect()
}

#[cfg(test)]
mod tests;

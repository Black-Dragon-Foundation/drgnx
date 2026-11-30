//! The process gates (work tracking §5.13, "Evidence from the harness"): red, green and mutations, decided from the
//! harness's own run records. Pure functions over [`RunView`]s: a run is read from a record the hub wrote, never from
//! what an agent says. A row's class is [`forseti::RowClass`], as `redfirst` reads it: an assertion is a red; a compile
//! error, a timeout and a crash are not (a compile error only for a row the plan marks `red: compile`).

use forseti::Row;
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
        let _unbuilt = run;
        None
    }
}

/// The task's red: every one of ROWS ran and failed on an assertion in one run of RUNS whose tree is of BRANCH.
pub fn red(rows: &[RedRow], runs: &[RunView], branch: &BranchTrees) -> RedVerdict {
    let _unbuilt = (runs, branch);
    RedVerdict::NotRed {
        row: rows.first().map(|r| r.name.clone()).unwrap_or_default(),
        why: NotRedWhy::DidNotRun,
    }
}

/// The task's green after the red run RED_RUN: the id of the first run of a later tree of BRANCH in which every one of
/// ROWS passes and the rest of the gate is green.
pub fn green(
    rows: &[RedRow],
    red_run: &RunView,
    runs: &[RunView],
    branch: &BranchTrees,
) -> Result<String, GreenRefused> {
    let _unbuilt = (rows, red_run, runs, branch);
    Err(GreenRefused::NoLaterRun)
}

/// Each mutation of TABLE with what the runs of RUNS say of it.
pub fn mutations(table: &[MutationRow], runs: &[RunView]) -> Vec<(String, MutantVerdict)> {
    let _unbuilt = (table, runs);
    Vec::new()
}

#[cfg(test)]
mod tests;

//! The process gates: red, green and mutations from run records.
//! test-pattern: A (pure functions over built runs).

use forseti::{Row, RowClass};
use saga::record::{MutationRow, RedRow};

use super::*;

fn red_row(name: &str, compile: bool) -> RedRow {
    RedRow {
        name: name.into(),
        compile,
    }
}

fn stage(name: &str, verdict: StageVerdict, rows: Vec<Row>) -> StageView {
    let ran = rows.len() as u32;
    let failed = rows.iter().filter(|r| r.failed()).count() as u32;
    StageView {
        stage: name.into(),
        verdict,
        tests: (ran > 0).then_some((ran, failed)),
        rows,
        filter: None,
        test_set: None,
    }
}

fn run(id: &str, tree: &str, stages: Vec<StageView>) -> RunView {
    RunView {
        id: id.into(),
        tree: tree.into(),
        pass: stages.iter().all(|s| s.verdict == StageVerdict::Pass),
        stages,
        mutant: None,
    }
}

fn branch(trees: &[&str]) -> BranchTrees {
    BranchTrees {
        trees: trees.iter().map(|t| (*t).to_owned()).collect(),
    }
}

fn failing(name: &str) -> Row {
    Row::fail(name, RowClass::Assert)
}

/// The red needs every row to have run and failed in ONE run: two runs that each fail one row are not a red.
#[test]
fn red_needs_every_row_failed_in_one_run() {
    let rows = [red_row("row_one", false), red_row("row_two", false)];
    let b = branch(&["t1"]);
    let a = run(
        "run:a",
        "t1:k",
        vec![stage(
            "nextest",
            StageVerdict::Fail,
            vec![failing("row_one")],
        )],
    );
    let c = run(
        "run:c",
        "t1:k",
        vec![stage(
            "nextest",
            StageVerdict::Fail,
            vec![failing("row_two")],
        )],
    );
    // the run that came last of those with the most red rows is the one that is told: it lacks row_one
    assert_eq!(
        red(&rows, &[a.clone(), c], &b),
        RedVerdict::NotRed {
            row: "row_one".into(),
            why: NotRedWhy::DidNotRun
        }
    );
    let both = run(
        "run:both",
        "t1:k",
        vec![stage(
            "nextest",
            StageVerdict::Fail,
            vec![failing("row_one"), failing("row_two")],
        )],
    );
    assert_eq!(
        red(&rows, &[a, both], &b),
        RedVerdict::Red {
            run: "run:both".into()
        }
    );
    // a row that passed is not red either
    let passed = run(
        "run:p",
        "t1:k",
        vec![stage(
            "nextest",
            StageVerdict::Fail,
            vec![failing("row_one"), Row::pass("row_two")],
        )],
    );
    assert_eq!(
        red(&rows, &[passed], &b),
        RedVerdict::NotRed {
            row: "row_two".into(),
            why: NotRedWhy::Passed
        }
    );
}

/// A build that did not compile is a red only for a row the plan marks `red: compile`.
#[test]
fn a_compile_failure_counts_only_for_a_red_compile_row() {
    let broken = run(
        "run:b",
        "t1:k",
        vec![
            stage("fmt", StageVerdict::Pass, vec![]),
            stage("nextest", StageVerdict::Fail, vec![]),
        ],
    );
    let b = branch(&["t1"]);
    assert_eq!(
        red(
            &[red_row("new_api", true)],
            std::slice::from_ref(&broken),
            &b
        ),
        RedVerdict::CompileRed {
            run: "run:b".into()
        }
    );
    assert_eq!(
        red(
            &[red_row("new_api", false)],
            std::slice::from_ref(&broken),
            &b
        ),
        RedVerdict::NotRed {
            row: "new_api".into(),
            why: NotRedWhy::CompileNotMarked
        }
    );
    // a lint or a build that failed says nothing of a test
    let lint = run(
        "run:l",
        "t1:k",
        vec![stage("clippy", StageVerdict::Fail, vec![])],
    );
    assert_eq!(
        red(&[red_row("new_api", true)], &[lint], &b),
        RedVerdict::NotRed {
            row: "new_api".into(),
            why: NotRedWhy::BuildError
        }
    );
    // a timeout and a crash are no red
    let slow = run(
        "run:s",
        "t1:k",
        vec![stage("nextest", StageVerdict::Infra, vec![])],
    );
    assert_eq!(
        red(&[red_row("x", false)], &[slow], &b),
        RedVerdict::NotRed {
            row: "x".into(),
            why: NotRedWhy::Timeout
        }
    );
    let dead = run(
        "run:d",
        "t1:k",
        vec![stage(
            "nextest",
            StageVerdict::Fail,
            vec![Row::fail("x", RowClass::Crash)],
        )],
    );
    assert_eq!(
        red(&[red_row("x", false)], &[dead], &b),
        RedVerdict::NotRed {
            row: "x".into(),
            why: NotRedWhy::Crash
        }
    );
}

/// Green comes after red, at a later tree, with the rows passing and the rest of the gate green.
#[test]
fn green_must_follow_red_at_a_later_tree() {
    let rows = [red_row("row_one", false)];
    let b = branch(&["t1", "t2", "t3"]);
    let red_run = run(
        "run:red",
        "t1:k",
        vec![stage(
            "nextest",
            StageVerdict::Fail,
            vec![failing("row_one")],
        )],
    );
    let ok = |id: &str, tree: &str| {
        run(
            id,
            tree,
            vec![
                stage("clippy", StageVerdict::Pass, vec![]),
                stage("nextest", StageVerdict::Pass, vec![Row::pass("row_one")]),
            ],
        )
    };
    // a pass at the same tree is no green after the red
    assert_eq!(
        green(&rows, &red_run, &[ok("run:same", "t1:k")], &b),
        Err(GreenRefused::NoLaterRun)
    );
    // a pass at a later tree is
    assert_eq!(
        green(
            &rows,
            &red_run,
            &[ok("run:same", "t1:k"), ok("run:later", "t2:k")],
            &b
        ),
        Ok("run:later".into())
    );
    // the rows pass, the rest of the gate does not
    let lint_red = run(
        "run:lint",
        "t3:k",
        vec![
            stage("clippy", StageVerdict::Fail, vec![]),
            stage("nextest", StageVerdict::Pass, vec![Row::pass("row_one")]),
        ],
    );
    assert_eq!(
        green(&rows, &red_run, &[lint_red], &b),
        Err(GreenRefused::RestNotGreen("run:lint".into()))
    );
    // a later run where the row still fails
    let still = run(
        "run:still",
        "t2:k",
        vec![stage(
            "nextest",
            StageVerdict::Fail,
            vec![failing("row_one")],
        )],
    );
    assert_eq!(
        green(&rows, &red_run, &[still], &b),
        Err(GreenRefused::RowNotPassing("row_one".into()))
    );
}

/// A mutation is caught when the run of the mutant turns its row red, and holds the review when the row stays green.
#[test]
fn a_mutation_that_leaves_its_row_green_holds_review() {
    let table = [
        MutationRow {
            m: "m1".into(),
            task: "1".into(),
            mutation: "a".into(),
            row: "row_one".into(),
        },
        MutationRow {
            m: "m2".into(),
            task: "2".into(),
            mutation: "b".into(),
            row: "row_two".into(),
        },
        MutationRow {
            m: "m3".into(),
            task: "3".into(),
            mutation: "c".into(),
            row: "row_three".into(),
        },
    ];
    let mut caught = run(
        "run:m1",
        "t1:k",
        vec![stage(
            "nextest",
            StageVerdict::Fail,
            vec![failing("row_one")],
        )],
    );
    caught.mutant = Some("m1".into());
    let mut survived = run(
        "run:m2",
        "t1:k",
        vec![stage(
            "nextest",
            StageVerdict::Pass,
            vec![Row::pass("row_two")],
        )],
    );
    survived.mutant = Some("m2".into());
    // a plain run that fails row_three is no run of m3
    let plain = run(
        "run:plain",
        "t1:k",
        vec![stage(
            "nextest",
            StageVerdict::Fail,
            vec![failing("row_three")],
        )],
    );
    assert_eq!(
        mutations(&table, &[caught, survived, plain]),
        [
            (
                "m1".to_owned(),
                MutantVerdict::Caught {
                    run: "run:m1".into()
                }
            ),
            (
                "m2".to_owned(),
                MutantVerdict::Survived {
                    run: "run:m2".into()
                }
            ),
            ("m3".to_owned(), MutantVerdict::NotRun),
        ]
    );
}

/// A run of another branch, or of an older tree, is not the task's red.
#[test]
fn a_run_of_another_branch_does_not_count_for_the_task() {
    let rows = [red_row("row_one", false)];
    let elsewhere = run(
        "run:other",
        "tX:k",
        vec![stage(
            "nextest",
            StageVerdict::Fail,
            vec![failing("row_one")],
        )],
    );
    let b = branch(&["t1", "t2"]);
    assert_eq!(
        red(&rows, std::slice::from_ref(&elsewhere), &b),
        RedVerdict::NotRed {
            row: "row_one".into(),
            why: NotRedWhy::OtherTree
        }
    );
    // the same failure at a tree of the branch (with any overlay key) counts
    let mine = run(
        "run:mine",
        "t2:other-key",
        vec![stage(
            "nextest",
            StageVerdict::Fail,
            vec![failing("row_one")],
        )],
    );
    assert_eq!(
        red(&rows, &[elsewhere, mine], &b),
        RedVerdict::Red {
            run: "run:mine".into()
        }
    );
    // no run at all
    assert_eq!(
        red(&rows, &[], &b),
        RedVerdict::NotRed {
            row: "row_one".into(),
            why: NotRedWhy::DidNotRun
        }
    );
}

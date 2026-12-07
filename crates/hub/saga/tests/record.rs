//! Records as fields: the adopted status vocabulary, a plan and a spec parsed into fields and rendered back byte for
//! byte, and the facts (`**Files:**`, the lanes' `Owns`, estimates) that the import used to drop.
//! test-pattern: A (pure functions over fixture text).

use saga::record::{parse_plan, parse_spec, render_plan, render_spec};
use saga::status::adopt_status;

const VIEW: &str = "/org/docs/plans/drgnx/2026-11-23-runners-cutover.md";

include!("fixtures/runners_like.rs");

#[test]
fn review_adopts_as_in_review() {
    assert_eq!(adopt_status("review"), Ok("in-review"));
    assert_eq!(adopt_status("Review"), Ok("in-review"));
    assert_eq!(adopt_status("in-review"), Ok("in-review"));
    assert_eq!(adopt_status("superseded"), Ok("superseded"));
    assert_eq!(adopt_status("wip"), Ok("running"));
    assert!(adopt_status("wibble").is_err());
}

#[test]
fn an_unknown_status_word_is_a_problem_naming_file_task_and_word() {
    let text = "# P\n\n### Task 1: a\n\n**Status:** review\n\n### Task 2: b\n\n**Status:** wibble — hmm\n\n- [ ] x\n";
    let problems = parse_plan(text, VIEW).expect_err("an unknown word refuses the file");
    assert_eq!(problems.len(), 1, "{problems:?}");
    let p = &problems[0];
    assert_eq!(p.file, VIEW);
    assert_eq!(p.task.as_deref(), Some("2"));
    assert_eq!(p.line, 9, "the status line's line");
    assert!(p.message.contains("wibble"), "{p:?}");
    assert!(
        p.to_string().contains(VIEW) && p.to_string().contains("task 2"),
        "{p}"
    );
}

#[test]
fn parse_then_render_is_byte_identical_for_the_runners_plan() {
    let text = runners_like();
    let p = parse_plan(&text, VIEW).unwrap();
    assert_eq!(p.title, "Runners cut-over — implementation plan");
    assert_eq!(p.view_path, VIEW);
    assert_eq!(p.tasks.len(), 42);
    let count = |s: &str| p.tasks.iter().filter(|t| t.status == s).count();
    assert_eq!(
        (count("in-review"), count("done"), count("open")),
        (30, 5, 7)
    );
    assert_eq!(p.status, "running", "some tasks moved, not all closed");
    assert_eq!(
        p.tasks[0].reason.as_deref(),
        Some("built on task/runners-w0, in review")
    );
    assert_eq!(render_plan(&p), text);
}

#[test]
fn render_is_deterministic() {
    let text = runners_like();
    let mut p = parse_plan(&text, VIEW).unwrap();
    p.tasks[2].status = "done".into();
    p.tasks[2].reason = Some("closed by the user".into());
    let once = render_plan(&p);
    assert_eq!(once, render_plan(&p), "the same fields, the same bytes");
    assert_ne!(once, text);
    let again = parse_plan(&once, VIEW).unwrap();
    assert_eq!(again.tasks[2].status, "done");
    assert_eq!(again.tasks[2].reason.as_deref(), Some("closed by the user"));
    for (i, (a, b)) in again
        .tasks
        .iter()
        .zip(parse_plan(&text, VIEW).unwrap().tasks.iter())
        .enumerate()
    {
        if i != 2 {
            assert_eq!(a.body, b.body, "task {} is untouched", a.number);
        }
    }
    // a spec renders back as it came, and its status is the graph's word
    let spec = include_str!("fixtures/spec-a.md");
    let s = parse_spec(spec, "/org/docs/specs/drgnx/a.md").unwrap();
    assert_eq!(s.status, "done", "approved is done");
    assert_eq!(s.title, "The menu bar: design");
    assert_eq!(render_spec(&s), spec);
    assert_eq!(render_spec(&s), render_spec(&s));
    assert!(parse_spec("# X\n\n**Status:** wibble\n", "/x.md").is_err());
}

#[test]
fn files_bullets_and_owns_become_fields() {
    let p = parse_plan(&runners_like(), VIEW).unwrap();
    assert_eq!(
        p.tasks[3].files,
        [
            "crates/hub/leidangr/src/t4.rs",
            "crates/hub/leidangr/src/lib.rs"
        ]
    );
    assert_eq!(p.tasks[3].depends, ["3"]);
    assert!(p.tasks[0].depends.is_empty());
    assert_eq!(p.tasks[4].estimate_days, Some(0.5));
    assert_eq!(p.tasks[3].estimate_days, None);
    assert_eq!(p.tasks[3].steps.len(), 2);
    assert_eq!(
        p.owns,
        [
            (
                "A".to_owned(),
                vec![
                    "crates/hub/leidangr/".to_owned(),
                    "crates/hub/sleipnir/".to_owned()
                ]
            ),
            (
                "B".to_owned(),
                vec!["crates/hub/ratatoskr/src/runner_cli.rs".to_owned()]
            ),
        ]
    );
    assert_eq!(p.waves.len(), 6);
    assert_eq!(p.waves[0].name, "Wave 0");
    assert_eq!(p.waves[0].estimate_days, Some(2.0));
    assert_eq!(p.waves[5].estimate_days, Some(7.0));
    assert_eq!(p.waves[1].tasks, ["8", "9", "10", "11", "12", "13", "14"]);
}

const PROCESS_PLAN: &str = "# A plan\n\nIntro.\n\n## Wave 1 — gates\n\n### Task 3: a thing\n\n**Status:** open\n\n**Kind:** bugfix\n**Tier:** capable\n\n- [ ] **Tests:**\n  - `a_gate_names_its_rows`;\n  - `a_new_api_row` (red: compile);\n  - `third_row`.\n- [ ] **Mutation m3:** a change → `a_gate_names_its_rows`.\n\n### Task 4: another\n\n**Status:** open\n\n- [ ] do it\n\n## Mutations\n\n| m | Task | Mutation | Row that goes red |\n|---|---|---|---|\n| 3 | 3 | the row list dropped | `a_gate_names_its_rows` |\n| 4 | 4 | the cap off by one | `another_row` |\n";

/// A task's kind, tier and red rows, and the plan's mutations table, are facts of the record; the render stays
/// byte for byte the text.
#[test]
fn red_rows_and_the_mutations_table_parse_and_render_byte_identical() {
    use saga::record::{MutationRow, RedRow, Tier, WorkKind};
    let p = parse_plan(PROCESS_PLAN, VIEW).unwrap();
    let t = &p.tasks[0];
    assert_eq!(t.kind, Some(WorkKind::Bugfix));
    assert_eq!(t.model_tier, Some(Tier::Capable));
    assert_eq!(
        t.red_rows,
        [
            RedRow {
                name: "a_gate_names_its_rows".into(),
                compile: false
            },
            RedRow {
                name: "a_new_api_row".into(),
                compile: true
            },
            RedRow {
                name: "third_row".into(),
                compile: false
            },
        ]
    );
    assert_eq!(p.tasks[1].kind, None);
    assert!(p.tasks[1].red_rows.is_empty());
    assert_eq!(
        p.mutations,
        [
            MutationRow {
                m: "m3".into(),
                task: "3".into(),
                mutation: "the row list dropped".into(),
                row: "a_gate_names_its_rows".into()
            },
            MutationRow {
                m: "m4".into(),
                task: "4".into(),
                mutation: "the cap off by one".into(),
                row: "another_row".into()
            },
        ]
    );
    assert_eq!(render_plan(&p), PROCESS_PLAN);
}

/// The controller's rulings are listed at the end of the plan's view, each with its reason and what it costs if wrong;
/// a plan with none is its text.
#[test]
fn a_plans_rulings_are_listed_at_its_end() {
    use saga::record::{RulingLine, render_plan_with_rulings};
    let p = parse_plan(PROCESS_PLAN, VIEW).unwrap();
    assert_eq!(render_plan_with_rulings(&p, &[]), PROCESS_PLAN);
    let r = [
        RulingLine {
            what: "split task 3".into(),
            why: "five rounds did not close it".into(),
            cost_if_wrong: "one more round".into(),
        },
        RulingLine {
            what: "keep the cap".into(),
            why: "the rounds are the cap".into(),
            cost_if_wrong: "a loop".into(),
        },
    ];
    let text = render_plan_with_rulings(&p, &r);
    assert!(
        text.starts_with(PROCESS_PLAN),
        "the plan's text stays whole"
    );
    let tail = &text[PROCESS_PLAN.len()..];
    assert_eq!(
        tail,
        "\n## Rulings\n\n- **split task 3** — five rounds did not close it. Cost if wrong: one more round.\n- **keep the cap** — the rounds are the cap. Cost if wrong: a loop.\n"
    );
}

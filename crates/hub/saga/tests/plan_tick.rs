//! A tick changes the box of its step and nothing else, byte for byte, and only a step whose text changed is written
//! again; a status line's reason is not lost; a task number with a dot is read whole.
//! test-pattern: A (text in, text out).

use proptest::prelude::*;
use saga::import::{self, AnyDoc};
use saga::plan::{self, TaskRewrite};
use saga::status::task_with_status;

const PIECES: [&str; 3] = [
    include_str!("fixtures/tick-wrapped-status.md"),
    include_str!("fixtures/tick-steps-then-rule.md"),
    include_str!("fixtures/tick-nested-lists.md"),
];

/// The steps of the task piece RAW as `plans/get` gives them.
fn steps_of(raw: &str) -> Vec<(bool, String)> {
    plan::parse(raw).tasks[0]
        .steps
        .iter()
        .map(|s| (s.done, s.text.clone()))
        .collect()
}

fn with_steps(raw: &str, steps: &[(bool, String)]) -> String {
    plan::rewrite_task(
        raw,
        &TaskRewrite {
            steps: Some(steps),
            ..TaskRewrite::default()
        },
    )
}

/// What `drgnx plan status PLAN TASK done` writes: every step ticked through `rewrite_task`, then the status.
fn done(raw: &str) -> String {
    let steps: Vec<(bool, String)> = steps_of(raw).into_iter().map(|(_, t)| (true, t)).collect();
    let ticked = with_steps(raw, &steps);
    task_with_status(&ticked, "done", None).unwrap_or(ticked)
}

/// RAW with every box outside a code block ticked, and the status line's word `done`.
fn ticked(raw: &str) -> String {
    let mut fenced = false;
    raw.split_inclusive('\n')
        .map(|l| {
            if l.trim_start().starts_with("```") {
                fenced = !fenced;
            }
            if !fenced && l.trim_start().starts_with("- [ ] ") {
                l.replacen("[ ]", "[x]", 1)
            } else {
                l.replacen("**Status:** open", "**Status:** done", 1)
            }
        })
        .collect()
}

#[test]
fn done_changes_only_the_boxes_and_the_status_word_of_real_plan_pieces() {
    for piece in PIECES {
        assert_eq!(done(piece), ticked(piece));
    }
}

#[test]
fn a_changed_step_is_the_only_one_written_again() {
    let piece = PIECES[2];
    let second = "- [ ] Fix every `JobSpec` literal added since the base for `role`. Task 46's `runtime_db` migration becomes 13\n  (Wave 1's 12 has merged).\n";
    let mut steps = steps_of(piece);
    steps[1] = (false, "Fix every literal.\n(Then check.)".into());
    let want = piece.replacen(second, "- [ ] Fix every literal.\n  (Then check.)\n", 1);
    assert_eq!(with_steps(piece, &steps), want);
    // a step taken out, and one added after the last
    let mut steps = steps_of(piece);
    steps.remove(1);
    steps.push((false, "Report.".into()));
    let want = piece.replacen(second, "", 1);
    assert_eq!(with_steps(piece, &steps), format!("{want}- [ ] Report.\n"));
}

#[test]
fn a_stale_nested_box_does_not_write_its_step_again() {
    // the view's text of the step was read before `done` ticked the nested box in the file
    let piece = "### Task 1: a\n\n- [ ] one\n  - [x] inner\n";
    assert_eq!(
        with_steps(piece, &[(true, "one\n- [ ] inner".into())]),
        "### Task 1: a\n\n- [x] one\n  - [x] inner\n"
    );
}

#[test]
fn a_new_reason_replaces_the_wrapped_one_whole() {
    let piece = PIECES[0];
    let got = task_with_status(piece, "blocked", Some("waits for Task 3")).unwrap();
    let want = piece.replacen(
        "**Status:** open — Batch 1; stopped after Task 3 for the runners; refreshed\n2026-12-07 to today's `kvardi`, `lykill` and `tafl`.\n",
        "**Status:** blocked — waits for Task 3\n",
        1,
    );
    assert_eq!(got, want);
}

#[test]
fn a_task_number_with_a_dot_is_read_whole_and_keeps_its_record() {
    let text = "# P\n\n### Task 0.1: a\n\nx\n\n### Task 0.2: b\n\n**Depends:** Task 0.1\n\n### Task 1.2b — c\n";
    let doc = plan::parse(text);
    let read: Vec<(&str, &str)> = doc
        .tasks
        .iter()
        .map(|t| (t.number.as_str(), t.title.as_str()))
        .collect();
    assert_eq!(read, [("0.1", "a"), ("0.2", "b"), ("1.2b", "c")]);
    let doc = import::parse("plan", text).unwrap();
    assert!(matches!(doc, AnyDoc::Plan(_)));
    let ops = import::ops(&doc, std::path::Path::new("/w/p.md"));
    // the keys the records were made with: an id is made from its key, so no record is made or retired
    let keys: Vec<&str> = ops.iter().map(|o| o.key.as_str()).collect();
    assert_eq!(keys, ["head", "task 0", "task 0 #2", "task 1"]);
    assert_eq!(ops[2].task.as_ref().unwrap().deps, ["0.1"]);
    assert_eq!(saga::md::task_heading("Task 5. The rest"), Some("5"));
}

/// One line of a task's body.
fn line() -> impl Strategy<Value = &'static str> {
    prop::sample::select(vec![
        "- [ ] a step\n",
        "- [x] a done step\n",
        "- [ ] a step\n",
        "  wrapped text\n",
        "  - a nested item\n",
        "    - [ ] a nested step\n",
        "- a plain item\n",
        "A paragraph.\n",
        "and its wrapped line\n",
        "\n",
        "```\n",
        "---\n",
        "**Note:** a label\n",
        "**Status:** open — later\n",
        "trailing blanks   \n",
        "\twith a tab\n",
        "- [ ] crlf\r\n",
    ])
}

proptest! {
    #[test]
    fn ticking_steps_changes_only_their_boxes(
        lines in prop::collection::vec(line(), 0..24),
        marks in prop::collection::vec(any::<bool>(), 24),
        eol in any::<bool>(),
    ) {
        let mut raw = String::from("### Task 1: a\n\n");
        raw.extend(lines);
        if !eol {
            raw.truncate(raw.trim_end_matches(['\n', '\r']).len());
        }
        let old = steps_of(&raw);
        let new: Vec<(bool, String)> = old
            .iter()
            .enumerate()
            .map(|(i, (_, t))| (marks[i % marks.len()], t.clone()))
            .collect();
        let got = with_steps(&raw, &new);
        prop_assert_eq!(steps_of(&got), new);
        prop_assert_eq!(got.replace("[x]", "[ ]"), raw.replace("[x]", "[ ]"));

        // and through the status: `done` ticks, and changes no other byte than boxes and the status word
        if !old.is_empty() {
            let got = done(&raw);
            let bare = |s: &str| s.replace("[x]", "[ ]").replace("**Status:** done", "**Status:** open");
            prop_assert_eq!(bare(&got), bare(&raw));
        }
    }
}

use super::*;

fn run(
    task: &str,
    arm: Arm,
    solved: bool,
    turns: u32,
    cached: u64,
    out: u64,
    bytes: u64,
) -> TaskRun {
    TaskRun {
        task: task.into(),
        arm,
        model: "dsf".into(),
        solved,
        turns,
        cached_input: cached,
        output: out,
        tool_output_bytes: bytes,
    }
}

#[test]
fn the_report_compares_turns_tokens_and_tool_bytes_per_arm() {
    let runs = [
        run("fix-a", Arm::Fallback, true, 14, 90_000, 2_100, 52_000),
        run("fix-a", Arm::Drgnx, true, 9, 40_000, 1_800, 18_000),
        run("fix-b", Arm::Fallback, true, 8, 30_000, 900, 12_000),
        run("fix-b", Arm::Drgnx, false, 7, 25_000, 800, 9_000),
    ];
    let text = report(&runs);
    for task in ["fix-a", "fix-b"] {
        assert!(text.contains(task), "{text}");
    }
    let line = |task: &str, arm: &str| {
        text.lines()
            .find(|l| l.contains(task) && l.contains(arm))
            .unwrap_or_else(|| panic!("no line for {task} {arm}: {text}"))
            .to_owned()
    };
    let l = line("fix-a", "drgnx");
    for fact in ["9", "40000", "1800", "18000", "solved"] {
        assert!(l.contains(fact), "{l}");
    }
    let l = line("fix-b", "drgnx");
    assert!(l.contains("not solved") && l.contains("25000"), "{l}");
    let l = line("fix-a", "fallback");
    assert!(l.contains("14") && l.contains("52000"), "{l}");
}

#[test]
fn a_task_where_drgnx_takes_more_turns_is_flagged() {
    let runs = [
        run("slow", Arm::Fallback, true, 6, 1, 1, 1),
        run("slow", Arm::Drgnx, true, 9, 1, 1, 1),
        run("fast", Arm::Fallback, true, 9, 1, 1, 1),
        run("fast", Arm::Drgnx, true, 6, 1, 1, 1),
        run("same", Arm::Fallback, true, 5, 1, 1, 1),
        run("same", Arm::Drgnx, true, 5, 1, 1, 1),
        run("one-arm", Arm::Drgnx, true, 50, 1, 1, 1),
    ];
    assert_eq!(flagged(&runs), ["slow"]);
    let text = report(&runs);
    assert!(
        text.lines()
            .any(|l| l.contains("FLAG") && l.contains("slow")),
        "{text}"
    );
    assert!(
        !text
            .lines()
            .any(|l| l.contains("FLAG") && l.contains("fast")),
        "{text}"
    );
}

#[test]
fn a_diff_outside_the_allowed_paths_is_not_solved() {
    let allowed = vec![
        "crates/x/src/lib.rs".to_owned(),
        "crates/x/tests/".to_owned(),
    ];
    let own = |p: &[&str]| p.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    assert!(solved(
        true,
        &own(&["crates/x/src/lib.rs", "crates/x/tests/a/b.rs"]),
        &allowed
    ));
    assert!(
        !solved(false, &own(&["crates/x/src/lib.rs"]), &allowed),
        "the check failed"
    );
    assert!(!solved(
        true,
        &own(&["crates/x/src/lib.rs", "crates/y/src/lib.rs"]),
        &allowed
    ));
    assert!(
        !solved(true, &own(&["crates/x/tests-other/a.rs"]), &allowed),
        "a folder is its own files, not a name prefix"
    );
    assert!(
        solved(true, &[], &allowed),
        "no change is inside every path"
    );
}

#[test]
fn the_claude_part_refuses_without_live() {
    let e = claude_part(false, 20, "sonnet").unwrap_err();
    assert!(e.to_string().contains("--live"), "{e}");
    let plan = claude_part(true, 20, "sonnet").unwrap();
    assert_eq!((plan.tasks, plan.model.as_str()), (20, "sonnet"));
    assert!(claude_part(true, 0, "sonnet").is_err(), "no tasks");
}

#[test]
fn a_task_file_names_its_start_brief_check_and_allowed_paths() {
    let t = Task::parse(
        "name = \"fix-a\"\nstart = \"abc123\"\nbrief = \"Make x return 2.\"\ncheck = \"cargo test -p x\"\nallowed = [\"crates/x/src/lib.rs\", \"crates/x/tests/\"]\n",
    )
    .unwrap();
    assert_eq!(
        (
            t.name.as_str(),
            t.start.as_str(),
            t.check.as_str(),
            t.allowed.len()
        ),
        ("fix-a", "abc123", "cargo test -p x", 2)
    );
    assert!(
        Task::parse("name = \"x\"\n").is_err(),
        "a task without a start, brief, check or paths"
    );
    assert!(
        Task::parse("name = \"x\"\nstart = \"a\"\nbrief = \"b\"\ncheck = \"c\"\nallowed = []\n")
            .is_err()
    );
}

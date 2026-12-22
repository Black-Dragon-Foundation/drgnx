use super::*;

fn tasks_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../")
        .join(TASKS_DIR)
}

/// [D] The 20 task files of the repo all parse, each is named like its file, starts from a commit id, and checks with a
/// runners command; two of them never share a name or a test.
#[test]
fn the_twenty_task_files_parse_and_are_distinct() {
    let dir = tasks_dir();
    let tasks = saman::entry(|b| load_tasks(b, &dir))
        .expect("a runtime")
        .expect("every file parses");
    assert_eq!(tasks.len(), 20, "the benchmark has 20 tasks");
    let mut names = std::collections::BTreeSet::new();
    let mut checks = std::collections::BTreeSet::new();
    for t in &tasks {
        assert!(names.insert(t.name.clone()), "a name twice: {}", t.name);
        assert!(checks.insert(t.check.clone()), "a check twice: {}", t.name);
        assert!(
            t.start.len() >= 9 && t.start.chars().all(|c| c.is_ascii_hexdigit()),
            "{}: `start` is a commit id of 9 or more hex digits",
            t.name
        );
        assert!(
            t.check.starts_with("ratatoskr jobs check "),
            "{}: the check runs on the runners",
            t.name
        );
        assert!(
            t.allowed.iter().all(|a| a.starts_with("crates/")),
            "{}: the diff may touch only code",
            t.name
        );
        assert!(
            saman::entry(|b| eitri::fs::is_file(b, tasks_dir().join(format!("{}.toml", t.name))))
                .expect("a runtime"),
            "{}: the file is named like the task",
            t.name
        );
    }
}

/// [D] The live arm never starts by itself: `claude` without `--live` is refused, with it a plan is made (and no
/// process starts).
#[test]
fn the_claude_part_refuses_without_live() {
    let args = |live| EvalArgs::Claude {
        tasks: 2,
        model: "m".into(),
        profile_fallback: "a".into(),
        profile_drgnx: "b".into(),
        repo: None,
        keys_fd: None,
        live,
    };
    let err = saman::entry(|b| run(b, &Env::process(), args(false)))
        .expect("a runtime")
        .expect_err("refused");
    assert!(err.to_string().contains("--live"), "{err}");
}

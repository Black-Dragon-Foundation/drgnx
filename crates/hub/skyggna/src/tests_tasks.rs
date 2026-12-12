//! tasks.json (spec §9.2, tier 2): `shell` and `process` tasks, `dependsOn` in order, `${defaultBuildTask}`, a failing
//! task stopping the start, `isBackground` tasks let the start go at their problem matcher's end pattern.
use super::launch::Os;
use super::tasks::{self, Step};
use serde_json::json;
use std::path::Path;

fn file(text: &str) -> Vec<serde_json::Value> {
    tasks::parse(text).unwrap()
}

#[test]
fn tasks_json_is_read_as_jsonc_and_an_error_says_where() {
    let t = file(
        "{ // build steps\n \"tasks\": [ {\"label\": \"b\", \"type\": \"shell\", \"command\": \"make\"}, ], }",
    );
    assert_eq!(t.len(), 1);
    let e = tasks::parse("{\n \"tasks\": [ {\"label\": } ]\n}").unwrap_err();
    assert_eq!(e.line, 2, "{e}");
}

#[test]
fn a_shell_task_runs_its_line_in_sh_and_a_process_task_runs_its_argv_as_is() {
    let t = file(
        r#"{"tasks": [
          {"label": "s", "type": "shell", "command": "make", "args": ["all", "it's"]},
          {"label": "p", "type": "process", "command": "cargo", "args": ["build", "a b"]}]}"#,
    );
    let s = tasks::order(&t, "s", Os::Linux).unwrap();
    assert_eq!(
        s[0].argv,
        vec!["/bin/sh", "-c", "make all 'it'\\''s'"],
        "args quoted for the shell"
    );
    let p = tasks::order(&t, "p", Os::Linux).unwrap();
    assert_eq!(p[0].argv, vec!["cargo", "build", "a b"], "never split");
}

#[test]
fn depends_on_runs_first_in_order_each_task_once() {
    let t = file(
        r#"{"tasks": [
          {"label": "all", "command": "true", "dependsOn": ["gen", "lib"]},
          {"label": "gen", "command": "true"},
          {"label": "lib", "command": "true", "dependsOn": "gen"}]}"#,
    );
    let labels: Vec<String> = tasks::order(&t, "all", Os::Linux)
        .unwrap()
        .into_iter()
        .map(|s| s.label)
        .collect();
    assert_eq!(labels, ["gen", "lib", "all"]);
}

#[test]
fn an_unknown_task_and_a_cycle_are_named() {
    let t = file(
        r#"{"tasks": [
          {"label": "a", "command": "true", "dependsOn": "b"},
          {"label": "b", "command": "true", "dependsOn": "a"},
          {"label": "c", "command": "true", "dependsOn": "nope"}]}"#,
    );
    let e = tasks::order(&t, "a", Os::Linux).unwrap_err();
    assert!(e.message().contains("a → b → a"), "{e}");
    let e = tasks::order(&t, "c", Os::Linux).unwrap_err();
    assert!(e.message().contains("nope"), "{e}");
}

#[test]
fn a_background_task_without_an_end_pattern_is_refused() {
    let t = file(r#"{"tasks": [{"label": "watch", "command": "tsc -w", "isBackground": true}]}"#);
    let e = tasks::order(&t, "watch", Os::Linux).unwrap_err();
    assert!(
        e.message().contains("watch") && e.message().contains("isBackground"),
        "{e}"
    );
}

#[test]
fn the_platform_section_replaces_the_base_fields() {
    let t = file(
        r#"{"tasks": [{"label": "b", "type": "process", "command": "make",
                       "linux": {"command": "gmake"}, "osx": {"command": "bsdmake"}}]}"#,
    );
    assert_eq!(tasks::order(&t, "b", Os::Linux).unwrap()[0].argv, ["gmake"]);
    assert_eq!(
        tasks::order(&t, "b", Os::Macos).unwrap()[0].argv,
        ["bsdmake"]
    );
}

#[test]
fn the_default_build_task_is_the_build_group_s_default() {
    let t = file(
        r#"{"tasks": [
          {"label": "test", "command": "true", "group": "test"},
          {"label": "build", "command": "true", "group": "build"},
          {"label": "release", "command": "true", "group": {"kind": "build", "isDefault": true}}]}"#,
    );
    assert_eq!(tasks::default_build_task(&t).as_deref(), Some("release"));
    let none = file(r#"{"tasks": [{"label": "build", "command": "true", "group": "build"}]}"#);
    assert_eq!(tasks::default_build_task(&none), None);
}

fn step(label: &str, script: &str, cwd: &Path) -> Step {
    Step {
        label: label.into(),
        argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
        cwd: cwd.to_path_buf(),
        env: vec![("DRGNX_TASK_TEST".into(), "1".into())],
        background: None,
    }
}

#[test]
fn the_steps_run_in_order_and_the_first_failure_stops_the_rest() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let env: Vec<(std::ffi::OsString, std::ffi::OsString)> =
            vec![("PATH".into(), "/usr/bin:/bin".into())];
        let ok = vec![
            step("one", "echo one >> log", d.path()),
            step("two", "echo \"two $DRGNX_TASK_TEST\" >> log", d.path()),
        ];
        tasks::run(&ok, &env).await.unwrap();
        assert_eq!(
            eitri::fs::read_to_string_async(d.path().join("log"))
                .await
                .unwrap(),
            "one\ntwo 1\n"
        );
        let bad = vec![
            step("make", "echo 'error: no rule' >&2; exit 2", d.path()),
            step("after", "echo after >> log", d.path()),
        ];
        let e = tasks::run(&bad, &env).await.unwrap_err();
        assert!(
            e.message().contains("make")
                && e.message().contains("exit 2")
                && e.message().contains("no rule"),
            "{e}"
        );
        assert!(
            !eitri::fs::read_to_string_async(d.path().join("log"))
                .await
                .unwrap()
                .contains("after")
        );
    })
}

#[test]
fn a_pre_launch_task_comes_from_the_roots_tasks_json() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        eitri::fs::create_dir(b, d.path().join(".vscode")).unwrap();
        eitri::fs::write(
            b,
            d.path().join(".vscode/tasks.json"),
            r#"{"tasks": [{"label": "build", "type": "process", "command": "/bin/sh",
                        "args": ["-c", "echo built > out"], "options": {"cwd": "${workspaceFolder}/sub"}}]}"#,
        )
        .unwrap();
        eitri::fs::create_dir(b, d.path().join("sub")).unwrap();
        let steps = tasks::before_launch(
            b,
            d.path(),
            &json!({"preLaunchTask": "build"}),
            Os::Linux,
            &|s| Ok(s.replace("${workspaceFolder}", &d.path().to_string_lossy())),
        )
        .unwrap();
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].cwd, d.path().join("sub"));
        // no preLaunchTask, nothing to run; one that names no task in a missing file: an error naming it
        assert!(
            tasks::before_launch(b, d.path(), &json!({}), Os::Linux, &|s| Ok(s.into()))
                .unwrap()
                .is_empty()
        );
        let e = tasks::before_launch(
            b,
            Path::new("/nonexistent"),
            &json!({"preLaunchTask": "x"}),
            Os::Linux,
            &|s| Ok(s.into()),
        )
        .unwrap_err();
        assert!(
            e.message().contains("tasks.json") && e.message().contains('x'),
            "{e}"
        );
    })
    .unwrap();
}

#[test]
fn a_post_debug_task_comes_from_the_same_file() {
    saman::entry(|b| {
    let d = tempfile::tempdir().unwrap();
    eitri::fs::create_dir(b, d.path().join(".vscode")).unwrap();
    eitri::fs::write(b,
        d.path().join(".vscode/tasks.json"),
        r#"{"tasks": [{"label": "clean", "type": "process", "command": "rm", "args": ["-f", "out"]}]}"#,
    )
    .unwrap();
    let config = json!({"preLaunchTask": "nope", "postDebugTask": "clean"});
    let steps = tasks::after_debug(b, d.path(), &config, Os::Linux, &|s| Ok(s.into())).unwrap();
    assert_eq!(steps[0].argv, ["rm", "-f", "out"]);
    // a background postDebugTask would be ended at once: refused
    eitri::fs::write(b,
        d.path().join(".vscode/tasks.json"),
        r#"{"tasks": [{"label": "clean", "command": "w", "isBackground": true,
                       "problemMatcher": {"background": {"beginsPattern": "a", "endsPattern": "b"}}}]}"#,
    )
    .unwrap();
    let e = tasks::after_debug(b, d.path(), &config, Os::Linux, &|s| Ok(s.into())).unwrap_err();
    assert!(
        e.message().contains("postDebugTask") && e.message().contains("isBackground"),
        "{e}"
    );
}).unwrap();
}

/// An opened tab: its connection, folder, argv and environment.
type Open = (u64, String, Vec<String>, Vec<(String, String)>);

/// Terminals that record what they open and end each with the next of EXITS, the tab's text TEXT.
struct Tabs {
    opened: std::sync::Mutex<Vec<Open>>,
    exits: std::sync::Mutex<Vec<Option<i32>>>,
    text: String,
}

impl super::Terminals for Tabs {
    fn open(
        &self,
        conn: u64,
        cwd: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
    ) -> super::BoxFut<'_, villa::Result<super::Opened>> {
        let mut o = saman::lock(&self.opened);
        o.push((conn, cwd, args, env));
        let n = o.len();
        Box::pin(async move {
            Ok(super::Opened {
                term: format!("t{n}"),
                view: format!("term:t{n}"),
                pid: 1,
                editor: None,
            })
        })
    }

    fn run_task(&self, term: String) -> super::BoxFut<'_, (Option<i32>, String)> {
        let code = saman::lock(&self.exits).remove(0);
        let text = if code == Some(0) {
            String::new()
        } else {
            format!("{term}: {}", self.text)
        };
        Box::pin(async move { (code, text) })
    }
}

#[test]
fn in_a_tab_each_step_runs_wrapped_and_a_failure_says_its_status_and_text() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let tabs = Tabs {
            opened: Default::default(),
            exits: std::sync::Mutex::new(vec![Some(0), Some(2)]),
            text: "error: no rule\nEnter closes this tab.".into(),
        };
        let steps = vec![
            step("gen", "echo gen", d.path()),
            step("make", "make", d.path()),
            step("after", "echo after", d.path()),
        ];
        let shown = std::sync::Mutex::new(vec![]);
        let e = tasks::run_in(&steps, &tabs, 7, &|s, o| {
            saman::lock(&shown).push((s.label.clone(), o.term.clone()))
        })
        .await
        .unwrap_err();
        assert_eq!(
            *saman::lock(&shown),
            [
                ("gen".to_owned(), "t1".to_owned()),
                ("make".into(), "t2".into())
            ],
            "each tab shown as it opens"
        );
        assert!(
            e.message().contains("task make failed (exit 2)")
                && e.message().contains("t2: error: no rule"),
            "{e}"
        );
        assert!(
            !e.message().contains("Enter closes"),
            "the tab's own line is not the task's: {e}"
        );
        let opened = saman::lock(&tabs.opened);
        assert_eq!(opened.len(), 2, "the first failure stops the rest");
        let (conn, cwd, args, env) = &opened[0];
        assert_eq!(*conn, 7);
        assert_eq!(cwd, &d.path().to_string_lossy());
        assert_eq!(
            &args[..2],
            ["/bin/sh", "-c"],
            "the step runs in the tab's wrapper"
        );
        assert_eq!(
            &args[3..],
            ["drgnx-task", "/bin/sh", "-c", "echo gen"],
            "its argv as is"
        );
        assert_eq!(env, &[("DRGNX_TASK_TEST".to_owned(), "1".to_owned())]);
        // the wrapper marks the end with the status (OSC 133 D) and keeps a failed tab open
        assert!(
            args[2].contains("133;D;%d") && args[2].contains("read"),
            "{}",
            args[2]
        );
    })
}

#[test]
fn a_tab_that_goes_without_a_status_fails_the_start() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let tabs = Tabs {
            opened: Default::default(),
            exits: std::sync::Mutex::new(vec![None]),
            text: String::new(),
        };
        let e = tasks::run_in(&[step("b", "true", d.path())], &tabs, 1, &|_, _| {})
            .await
            .unwrap_err();
        assert!(
            e.message().contains("task b") && e.message().contains("closed"),
            "{e}"
        );
    })
}

/// A background task's problem matcher: its own `background` patterns, or a named one drgnx knows.
#[test]
fn a_background_task_needs_an_end_pattern_and_a_known_matcher() {
    let t = file(
        r#"{"tasks": [
          {"label": "watch", "command": "w", "isBackground": true,
           "problemMatcher": {"owner": "x", "pattern": {"regexp": "^e"},
                              "background": {"activeBegin": true, "beginsPattern": "^start", "endsPattern": {"regexp": "^ready (\\d+)"}}}},
          {"label": "tsc", "command": "tsc -w", "isBackground": true, "problemMatcher": ["$tsc-watch"]},
          {"label": "plain", "command": "w", "isBackground": true, "problemMatcher": "$tsc"},
          {"label": "other", "command": "w", "isBackground": true, "problemMatcher": "$esbuild-watch"},
          {"label": "bad", "command": "w", "isBackground": true,
           "problemMatcher": {"background": {"endsPattern": "(?<=x)y"}}}
        ]}"#,
    );
    let w = tasks::order(&t, "watch", Os::Linux).unwrap();
    let bg = w[0].background.as_ref().unwrap();
    assert!(bg.active_begin);
    assert!(bg.ends.is_match("ready 3"));
    assert!(!bg.ends.is_match("start"));
    let w = tasks::order(&t, "tsc", Os::Linux).unwrap();
    let bg = w[0].background.as_ref().unwrap();
    assert!(
        bg.ends
            .is_match("[12:00:01 PM] Found 0 errors. Watching for file changes.")
    );
    let e = tasks::order(&t, "plain", Os::Linux).unwrap_err();
    assert!(
        e.message().contains("plain") && e.message().contains("endsPattern"),
        "{e}"
    );
    let e = tasks::order(&t, "other", Os::Linux).unwrap_err();
    assert!(e.message().contains("$esbuild-watch"), "{e}");
    let e = tasks::order(&t, "bad", Os::Linux).unwrap_err();
    assert!(
        e.message().contains("bad") && e.message().contains("endsPattern"),
        "{e}"
    );
}

/// The wait that only ends a hung run: the tests wait for lines and for files the script and the test make for each other,
/// so how long that takes is the machine's. A passing run never reaches it.
const HANG: std::time::Duration = std::time::Duration::from_secs(60);

fn watch(label: &str, script: &str, cwd: &Path, begins: Option<&str>, ends: &str) -> Step {
    Step {
        background: Some(tasks::Background {
            active_begin: begins.is_none(),
            begins: begins.map(|b| regex::Regex::new(b).unwrap()),
            ends: regex::Regex::new(ends).unwrap(),
        }),
        ..step(label, script, cwd)
    }
}

/// The start waits for the end pattern (after the begin pattern), then goes on while the task runs; the watch's
/// later lines reach its listener, and dropping it ends the task's whole process group.
#[test]
fn a_background_task_lets_the_start_go_at_its_end_pattern_and_ends_with_its_watch() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let env: Vec<(std::ffi::OsString, std::ffi::OsString)> =
            vec![("PATH".into(), "/usr/bin:/bin".into())];
        // the order is the files', not a clock's: the pid file is written after `go`, just before the end line, so a start
        // that went early finds none; the last line comes after `go2`, which the test makes once it listens
        let script = "echo 'done early'; echo 'starting'; echo 'oops' >&2; : > ready; \
                  while [ ! -e go ]; do sleep 0.01; done; echo $$ > pid; echo 'done 1'; \
                  while [ ! -e go2 ]; do sleep 0.01; done; echo 'later' ; exec sleep 600";
        let steps = vec![
            watch("w", script, d.path(), Some("^starting"), "^done"),
            step("after", "test -s pid && echo after >> log", d.path()),
        ];
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let run = crate::clock::timeout(HANG, tasks::run(&steps, &env));
        let release = async {
            let ready = d.path().join("ready");
            crate::clock::timeout(HANG, async {
                while !eitri::fs::present_async(&ready).await {
                    crate::clock::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("the script never reached its wait");
            // the start waits for the end pattern: nothing after it has run
            assert!(
                !eitri::fs::present_async(d.path().join("log")).await,
                "the start went before the end pattern"
            );
            eitri::fs::write_async(d.path().join("go"), "")
                .await
                .unwrap();
        };
        let (watches, ()) = tokio::join!(run, release);
        let watches = watches.expect("the start went at the end pattern").unwrap();
        assert_eq!(
            eitri::fs::read_to_string_async(d.path().join("log"))
                .await
                .unwrap(),
            "after\n"
        );
        assert_eq!(watches.len(), 1);
        watches[0].listen(Box::new(move |line: &str| {
            annall::done(tx.send(line.to_owned()), "tx send");
        }));
        eitri::fs::write_async(d.path().join("go2"), "")
            .await
            .unwrap();
        let line = crate::clock::timeout(HANG, rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(line, "later");
        let pid: i32 = eitri::fs::read_to_string_async(d.path().join("pid"))
            .await
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // SAFETY: kill(2) with signal 0 only asks whether the process exists.
        assert_eq!(unsafe { libc::kill(pid, 0) }, 0);
        drop(watches);
        let gone = crate::clock::timeout(HANG, async {
            // SAFETY: as above.
            while unsafe { libc::kill(pid, 0) } == 0 {
                crate::clock::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(gone.is_ok(), "the task outlived its watch");
    })
}

/// A background task that ends before its end pattern stops the start with its status and output (stderr too).
#[test]
fn a_background_task_that_ends_first_fails_the_start() {
    saman::block_on_current(async move {
        let d = tempfile::tempdir().unwrap();
        let env: Vec<(std::ffi::OsString, std::ffi::OsString)> =
            vec![("PATH".into(), "/usr/bin:/bin".into())];
        let steps = vec![watch(
            "w",
            "echo 'cannot find tsconfig' >&2; exit 3",
            d.path(),
            None,
            "^ready",
        )];
        let e = tasks::run(&steps, &env).await.unwrap_err();
        assert!(
            e.message().contains("w")
                && e.message().contains("exit 3")
                && e.message().contains("cannot find tsconfig")
                && e.message().contains("ready"),
            "{e}"
        );
    })
}

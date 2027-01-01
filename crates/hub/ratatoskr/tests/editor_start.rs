//! test-pattern: sandbox (D): a copy of the `drgnx` program in a temp folder, with `drgnx-editor` beside it and an empty
//! environment but a temp HOME. The program replaces itself with the editor, or says that the build has none.

use std::path::{Path, PathBuf};

/// A temp folder under the target folder, with a copy of `drgnx` in it: the program looks beside its own file, so a
/// link would not do.
fn folder(b: &saman::Blocking) -> (tempfile::TempDir, PathBuf) {
    let d = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let program = d.path().join("drgnx");
    eitri::fs::copy(b, env!("CARGO_BIN_EXE_drgnx"), &program).unwrap();
    (d, program)
}

fn run(
    b: &saman::Blocking,
    home: &Path,
    program: &Path,
    args: &[&str],
) -> (Option<i32>, String, String) {
    let out = holl::proc::Command::new(program)
        .args(args)
        .env_clear()
        .env(stig::HOME_VAR, home)
        .current_dir(home)
        .output(b)
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn a_file_starts_the_editor_beside_the_program() {
    saman::entry(|b| {
        let (d, program) = folder(b);
        eitri::fs::symlink(b, "/bin/sh", d.path().join("drgnx-editor")).unwrap();
        let script = d.path().join("s.sh");
        eitri::fs::write(b, &script, "echo \"$0 $@\"\nexit 7\n").unwrap();
        let script = script.to_str().unwrap();
        let (code, out, err) = run(b, d.path(), &program, &[script, "a", "b"]);
        assert_eq!(code, Some(7), "{out}\n{err}");
        assert_eq!(
            out,
            format!("{script} a b --announce-window --detach-output\n"),
            "{err}"
        );
    })
    .unwrap();
}

#[test]
fn a_build_with_no_editor_says_so() {
    saman::entry(|b| {
        let (d, program) = folder(b);
        let (code, out, err) = run(b, d.path(), &program, &["notes.txt"]);
        assert_eq!(code, Some(1), "{out}\n{err}");
        assert!(err.contains("drgnx: this build has no editor"), "{err}");
    })
    .unwrap();
}

/// The session of the process that reads FILE's line of `/proc/PID/stat`.
fn session(stat: &str) -> String {
    let after = stat.rsplit_once(')').map_or(stat, |(_, rest)| rest);
    after
        .split_whitespace()
        .nth(3)
        .unwrap_or_default()
        .to_owned()
}

/// A `drgnx-editor` that is `/bin/sh` and a script of BODY; the folder, the program and the script's path.
fn fake(b: &saman::Blocking, body: &str) -> (tempfile::TempDir, PathBuf, String) {
    let (d, program) = folder(b);
    eitri::fs::symlink(b, "/bin/sh", d.path().join("drgnx-editor")).unwrap();
    let script = d.path().join("s.sh");
    eitri::fs::write(b, &script, body).unwrap();
    let script = script.to_str().unwrap().to_owned();
    (d, program, script)
}

#[test]
fn drgnx_returns_when_the_window_is_open_and_the_editor_has_its_own_session() {
    saman::entry(|b| {
        let (d, program, script) = fake(
            b,
            "cut -d' ' -f6 /proc/$$/stat > session\necho 'drgnx: window open'\nsleep 5\nexit 9\n",
        );
        let (code, out, err) = run(b, d.path(), &program, &[&script]);
        assert_eq!(code, Some(0), "drgnx waited for the editor: {out}\n{err}");
        assert_eq!(out, "", "{err}");
        let editor = eitri::read_string(b, &d.path().join("session"), 64).unwrap();
        let stat = crate::support::platform::proc(format!("{}/stat", std::process::id()));
        let mine = eitri::read_string(b, &stat, 4096).unwrap();
        assert_ne!(editor.trim(), session(&mine));
    })
    .unwrap();
}

#[test]
fn an_error_before_the_window_reaches_the_terminal_with_its_code() {
    saman::entry(|b| {
        let (d, program, script) = fake(b, "echo boom >&2\nexit 7\n");
        let (code, out, err) = run(b, d.path(), &program, &[&script]);
        assert_eq!(code, Some(7), "{out}\n{err}");
        assert!(err.contains("boom"), "{err}");
    })
    .unwrap();
}

#[test]
fn wait_keeps_the_terminal_until_the_editor_ends() {
    saman::entry(|b| {
        let (d, program, script) = fake(
            b,
            "echo \"args: $@\" >&2\necho 'drgnx: window open'\nsleep 1\necho late >&2\nexit 9\n",
        );
        let (code, out, err) = run(b, d.path(), &program, &["--wait", &script]);
        assert_eq!(code, Some(9), "{out}\n{err}");
        assert!(err.contains("late"), "{err}");
        // the editor is not told to drop the terminal
        assert!(err.contains("args: --announce-window --wait\n"), "{err}");
    })
    .unwrap();
}

#[test]
fn a_scene_stays_in_the_foreground() {
    saman::entry(|b| {
        let (d, program, _) = fake(b, "");
        eitri::fs::write(b, d.path().join("scene"), "echo \"$0 $#\"\nexit 5\n").unwrap();
        let (code, out, err) = run(b, d.path(), &program, &["scene"]);
        assert_eq!(code, Some(5), "{out}\n{err}");
        assert_eq!(out, "scene 0\n", "{err}");
    })
    .unwrap();
}

#[test]
fn an_editor_that_a_signal_ends_is_said_with_the_shells_code() {
    saman::entry(|b| {
        let (d, program, script) = fake(b, "kill -TERM $$\n");
        let (code, out, err) = run(b, d.path(), &program, &[&script]);
        assert_eq!(code, Some(128 + 15), "{out}\n{err}");
        assert!(
            err.contains("drgnx: the editor was ended by signal 15"),
            "{err}"
        );
    })
    .unwrap();
}

/// The fake editor stops `drgnx` while it writes, so that everything waits in the pipes at once: more than one read of
/// `drgnx` (4,096 bytes), and less than what [`run`] keeps of a stderr (`draugr::spawn::STDERR_TAIL_CHARS`).
#[test]
fn all_that_the_editor_wrote_before_its_window_reaches_the_terminal() {
    saman::entry(|b| {
        let (d, program, script) = fake(
            b,
            "kill -STOP $PPID\nhead -c 7000 /dev/zero | tr '\\0' x >&2\necho END >&2\n\
             echo 'drgnx: window open'\nkill -CONT $PPID\nsleep 5\n",
        );
        let (code, out, err) = run(b, d.path(), &program, &[&script]);
        assert_eq!(code, Some(0), "{out}\n{err}");
        assert_eq!(err.len(), 7000 + "END\n".len(), "{out}");
        assert!(err.ends_with("END\n"));
    })
    .unwrap();
}

/// Proves: Ctrl+C in the terminal reaches the editor of `drgnx --wait`: it is in the session and group of `drgnx`.
#[test]
fn wait_leaves_the_editor_in_the_group_of_drgnx() {
    saman::entry(|b| {
        let (d, program, script) = fake(
            b,
            "cut -d' ' -f5,6 /proc/$$/stat > editor\ncut -d' ' -f5,6 /proc/$PPID/stat > waiter\n",
        );
        let (code, out, err) = run(b, d.path(), &program, &["--wait", &script]);
        assert_eq!(code, Some(0), "{out}\n{err}");
        let ids = |name: &str| eitri::read_string(b, &d.path().join(name), 64).unwrap();
        assert_eq!(ids("editor"), ids("waiter"), "group and session");
    })
    .unwrap();
}

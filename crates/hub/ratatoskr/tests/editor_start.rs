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
        assert_eq!(out, format!("{script} a b\n"), "{err}");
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

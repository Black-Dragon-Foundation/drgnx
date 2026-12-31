//! The login shell's variables for the user's git, with a test script as `$SHELL`: never the user's own files.
//!
//! test-pattern: real process (D). The one wait is the limit of a shell that hangs.

use super::*;
use crate::git::{As, LOCAL, git};
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// A program at PATH with the shell lines BODY.
fn program(b: &saman::Blocking, path: &Path, body: &str) {
    eitri::fs::create_dir_all(b, path.parent().unwrap()).unwrap();
    let mut f = eitri::create_exclusive(b, path, 0o755).unwrap();
    f.write_all(format!("#!/bin/sh\n{body}\n").as_bytes())
        .unwrap();
}

/// A shell environment whose `$SHELL` is a script that runs STARTUP and then what it is asked (`-l -i -c SCRIPT`), as a
/// login shell runs its startup files first.
fn shell(b: &saman::Blocking, dir: &Path, startup: &str) -> ShellEnv {
    let at = dir.join("login-shell");
    let body =
        format!("[ \"$1 $2 $3\" = '-l -i -c' ] || exit 64\n{startup}\nexec /bin/sh -c \"$4\"");
    program(b, &at, &body);
    let env = ShellEnv::default();
    env.replace(vec![
        ("SHELL".to_owned(), at.to_string_lossy().into_owned()),
        (
            stig::HOME_VAR.to_owned(),
            dir.to_string_lossy().into_owned(),
        ),
    ]);
    env
}

fn value<'a>(env: &'a UserEnv, name: &str) -> Option<&'a str> {
    env.vars()
        .iter()
        .find(|(k, _)| k == name)
        .and_then(|(_, v)| v.to_str())
}

/// A repository in DIR whose pre-commit hook calls a program that is only in `DIR/bin`.
fn repository(b: &saman::Blocking, dir: &Path, env: &UserEnv) -> PathBuf {
    program(b, &dir.join("bin/only-the-user-has-this"), "exit 0");
    let root = dir.join("repo");
    eitri::fs::create_dir_all(b, &root).unwrap();
    let init = ["init", "-q", "-b", "main"];
    git(
        b,
        &root,
        As::User(env.clone()),
        &init,
        None,
        Some(LOCAL),
        None,
    )
    .unwrap();
    program(
        b,
        &root.join(".git/hooks/pre-commit"),
        "only-the-user-has-this",
    );
    root
}

fn commit(b: &saman::Blocking, root: &Path, env: &UserEnv) -> Result<(), String> {
    let args = [
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@t",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--allow-empty",
        "-q",
        "-m",
        "x",
    ];
    git(
        b,
        root,
        As::User(env.clone()),
        &args,
        None,
        Some(LOCAL),
        None,
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

fn path_line(dir: &Path) -> String {
    format!("export PATH=\"{}:$PATH\"", dir.join("bin").display())
}

/// The hook finds the program, also when the startup file prints, and a value with a line break is whole.
#[test]
fn a_hook_finds_a_program_that_only_the_startup_file_names() {
    saman::entry(|b| {
        let tmp = tempfile::tempdir().unwrap();
        let startup = format!(
            "echo welcome\nprintf 'no newline'\n{}\nexport TWO_LINES='a\nb'\nexport MY_TOKEN=s GIT_DIR=/nowhere",
            path_line(tmp.path())
        );
        let env = UserEnv::read(b, &shell(b, tmp.path(), &startup), tmp.path(), None);
        assert_eq!(env.unread(), None);
        assert_eq!(value(&env, "TWO_LINES"), Some("a\nb"));
        // the names that `env/set` refuses, and the ones that point git elsewhere
        assert_eq!(value(&env, "MY_TOKEN"), None);
        assert_eq!(value(&env, "GIT_DIR"), None);
        let root = repository(b, tmp.path(), &env);
        commit(b, &root, &env).unwrap();
    })
    .unwrap();
}

/// A startup file that gives one folder its own programs, as mise does: the hook of the repository in that folder finds
/// them.
#[test]
fn a_hook_finds_a_program_that_only_its_folder_has() {
    saman::entry(|b| {
        let tmp = tempfile::tempdir().unwrap();
        let startup = format!(
            "case \"$(pwd)\" in */repo) {};; esac",
            path_line(tmp.path())
        );
        let shell = shell(b, tmp.path(), &startup);
        let elsewhere = UserEnv::read(b, &shell, tmp.path(), None);
        let root = repository(b, tmp.path(), &elsewhere);
        assert!(commit(b, &root, &elsewhere).is_err());
        let env = UserEnv::read(b, &shell, &root, None);
        commit(b, &root, &env).unwrap();
    })
    .unwrap();
}

/// A shell that fails or hangs: git runs with the hub's own environment, and its error says why the variables are not
/// there.
#[test]
fn a_git_error_says_that_the_login_shell_was_not_read() {
    saman::entry(|b| {
        for (name, startup, why) in [
            ("fails", "exit 3", "3"),
            ("hangs", "exec sleep 1000", "did not answer"),
        ] {
            let tmp = tempfile::tempdir().unwrap();
            let shell = shell(b, tmp.path(), startup);
            let env = UserEnv::read_within(b, &shell, tmp.path(), None, Duration::from_millis(500));
            let said = env.unread().unwrap_or_default().to_owned();
            assert!(said.contains(why), "{name}: {said}");
            let root = repository(b, tmp.path(), &env);
            let e = commit(b, &root, &env).unwrap_err();
            for part in [
                "only-the-user-has-this",
                "login shell's variables were not read",
                why,
            ] {
                assert!(e.contains(part), "{name}: no {part}: {e}");
            }
        }
    })
    .unwrap();
}

/// A cancel that is set ends the read at once.
#[test]
fn a_cancelled_read_does_not_wait_for_the_shell() {
    saman::entry(|b| {
        let tmp = tempfile::tempdir().unwrap();
        let stop = Stop::new().unwrap();
        stop.stop();
        let env = UserEnv::read(
            b,
            &shell(b, tmp.path(), "exec sleep 1000"),
            tmp.path(),
            Some(&stop),
        );
        assert!(env.unread().unwrap_or_default().contains("stopped"));
    })
    .unwrap();
}

/// git stops at a `GIT_CONFIG_COUNT` whose keys are not all there: the group goes to git whole or not at all.
#[test]
fn the_git_config_of_the_shell_is_taken_whole_or_not_at_all() {
    saman::entry(|b| {
        let group = ["GIT_CONFIG_COUNT", "GIT_CONFIG_KEY_0", "GIT_CONFIG_VALUE_0"];
        for (count, whole) in [(1, true), (2, false)] {
            let tmp = tempfile::tempdir().unwrap();
            let startup = format!(
                "export GIT_CONFIG_COUNT={count} GIT_CONFIG_KEY_0=user.name GIT_CONFIG_VALUE_0=n"
            );
            let env = UserEnv::read(b, &shell(b, tmp.path(), &startup), tmp.path(), None);
            assert_eq!(env.unread(), None);
            for name in group {
                assert_eq!(value(&env, name).is_some(), whole, "{count}: {name}");
            }
            repository(b, tmp.path(), &env);
        }
    })
    .unwrap();
}

/// The hub's own read takes the `PATH` and nothing else: a secret under a harmless name reaches no child.
#[test]
fn the_hubs_own_read_takes_the_path_and_nothing_else() {
    saman::entry(|b| {
        let tmp = tempfile::tempdir().unwrap();
        let startup = format!(
            "export DATABASE_URL=postgres://u:hunter2@h/d GITHUB_PAT=hunter2\n{}",
            path_line(tmp.path())
        );
        let base = shell(b, tmp.path(), &startup);
        let own = ShellEnv::default();
        let changed = set_from_login(b, &base, &own, tmp.path(), None, WITHIN, &[]).unwrap();
        let taken: Vec<String> = own.overlay().into_iter().map(|(k, _)| k).collect();
        assert!(changed);
        assert_eq!(taken, ["PATH"]);
        let child = own.vars_os();
        assert!(
            child
                .iter()
                .all(|(k, _)| k != "DATABASE_URL" && k != "GITHUB_PAT")
        );
    })
    .unwrap();
}

/// A shell that printed its variables is not waited for, also when it does not end.
#[test]
fn a_shell_that_does_not_end_after_its_variables_is_not_waited_for() {
    saman::entry(|b| {
        let tmp = tempfile::tempdir().unwrap();
        let at = tmp.path().join("login-shell");
        // the file is there only when somebody waited: the read ends the shell before it
        let waited = tmp.path().join("waited");
        let body = format!("/bin/sh -c \"$4\"\nsleep 20\n: >'{}'", waited.display());
        program(b, &at, &body);
        let env = ShellEnv::default();
        env.replace(vec![(
            "SHELL".to_owned(),
            at.to_string_lossy().into_owned(),
        )]);
        let env = UserEnv::read_within(b, &env, tmp.path(), None, Duration::from_secs(60));
        assert_eq!(env.unread(), None);
        assert!(!eitri::fs::present(b, &waited), "the read waited");
    })
    .unwrap();
}

/// The agent socket of the login shell is the one that the user's git signs and pushes with.
#[test]
fn the_ssh_agent_socket_of_the_shell_reaches_git() {
    saman::entry(|b| {
        let tmp = tempfile::tempdir().unwrap();
        let shell = shell(b, tmp.path(), "export SSH_AUTH_SOCK=/nowhere/agent.sock");
        let env = UserEnv::read(b, &shell, tmp.path(), None);
        assert_eq!(value(&env, "SSH_AUTH_SOCK"), Some("/nowhere/agent.sock"));
    })
    .unwrap();
}

/// What a startup file starts and leaves in the shell's group is ended with the read: a read comes with each command.
#[test]
fn a_program_that_a_startup_file_leaves_is_ended() {
    saman::entry(|b| {
        let tmp = tempfile::tempdir().unwrap();
        let at = tmp.path().join("pid");
        let startup = format!(
            "sleep 1000 </dev/null >/dev/null 2>&1 &\necho $! >'{}'",
            at.display()
        );
        let env = UserEnv::read(b, &shell(b, tmp.path(), &startup), tmp.path(), None);
        assert_eq!(env.unread(), None);
        let pid: i32 = eitri::fs::read_to_string(b, &at)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let ended = draugr::exit::ends(pid, Some(Duration::from_secs(5))).unwrap();
        if !ended {
            // SAFETY: kill(2) takes plain integers; the process is the one that this test's script started.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        assert!(ended, "the program still runs");
    })
    .unwrap();
}

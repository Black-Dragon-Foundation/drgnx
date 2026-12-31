use super::*;

/// Run the shell SCRIPT in DIR (a fresh repository's git config names its author), panicking on failure.
pub(super) fn sh(b: &saman::Blocking, dir: &Path, script: &str) {
    let out = crate::proc::Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE")
        .output(b)
        .unwrap();
    assert!(
        out.status.success(),
        "{script}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A repository in a new folder of TMP called NAME with one commit of a.txt and b.txt.
pub(super) fn repo(b: &saman::Blocking, tmp: &Path, name: &str) -> PathBuf {
    let d = tmp.join(name);
    eitri::fs::create_dir_all(b, &d).unwrap();
    sh(
        b,
        &d,
        "git init -q -b main && git config user.name t && git config user.email t@example.com \
         && git config commit.gpgsign false && printf 'one\\n' > a.txt && printf 'two\\n' > b.txt \
         && git add . && git commit -q -m init",
    );
    d
}

/// [D] A commit with nothing staged is git's refusal, its text the error; the message goes on stdin, and the
/// repository's own pre-commit hook runs (the user's commit, unlike draugr's reads, keeps the hooks).
#[test]
fn commit_takes_the_message_on_stdin_and_runs_the_hooks() {
    saman::entry(|b| {
    let tmp = tempfile::tempdir().unwrap();
    let r = repo(b, tmp.path(), "app");
    let none = run::git(b,
        &r,
        user(b),
        &["commit", "-q", "-F", "-"],
        Some(b"nothing"),
        Some(LOCAL),
        None,
    );
    assert!(none.is_err());
    sh(b,
        &r,
        "printf '#!/bin/sh\\necho ran > .git/hook-ran\\n' > .git/hooks/pre-commit && chmod +x .git/hooks/pre-commit \
         && printf 'x\\n' >> a.txt && git add a.txt",
    );
    run::git(b,
        &r,
        user(b),
        &["commit", "-q", "-F", "-"],
        Some("subject\n\nbody".as_bytes()),
        Some(LOCAL),
        None,
    )
    .unwrap();
    assert!(eitri::fs::present(b, r.join(".git/hook-ran")), "the pre-commit hook ran");
    let log = run::git(b,
        &r,
        As::Reader,
        &["log", "-1", "--format=%B"],
        None,
        Some(LOCAL),
        None,
    )
    .unwrap();
    assert_eq!(String::from_utf8_lossy(&log).trim(), "subject\n\nbody");
}).unwrap();
}

/// [D] A git that outlives its deadline is stopped with its group and says so; a cancelled one says `stopped`.
#[test]
fn deadline_and_cancel_stop_a_hung_git() {
    saman::entry(|b| {
        let tmp = tempfile::tempdir().unwrap();
        let mut c = crate::proc::Command::new("/bin/sh");
        c.args(["-c", "sleep 30"]);
        // the deadline stopped it: the command would run 30 s, and the error says it was cut at the deadline
        let e = run::run(
            b,
            c,
            tmp.path(),
            None,
            Some(Duration::from_millis(200)),
            None,
        )
        .unwrap_err();
        assert!(e.message().contains("longer than"), "{e}");
        // a cancel already set: the run stops at its first look instead of running the 30 s
        let cancel = run::Stop::new().unwrap();
        cancel.stop();
        let mut c = crate::proc::Command::new("/bin/sh");
        c.args(["-c", "sleep 30"]);
        assert_eq!(
            run::run(b, c, tmp.path(), None, None, Some(&cancel))
                .unwrap_err()
                .kind(),
            villa::Kind::Cancelled
        );
    })
    .unwrap();
}

/// [D] The branch picker's list: local branches first (the current one marked), then remote ones without
/// `origin/HEAD`.
#[test]
fn branches_local_then_remote() {
    let out = "refs/heads/main\x001700\x00*\nrefs/remotes/origin/HEAD\x001700\x00 \n\
               refs/remotes/origin/main\x001600\x00 \nrefs/heads/dev\x001500\x00 \n";
    let b = parse_branches(out.as_bytes());
    let names: Vec<(&str, bool, bool)> = b
        .iter()
        .map(|b| (b.name.as_str(), b.remote, b.current))
        .collect();
    assert_eq!(
        names,
        [
            ("main", false, true),
            ("dev", false, false),
            ("origin/main", true, false)
        ]
    );
}

/// [D] A commit answers its sha, with the message on stdin and `all` staging first.
#[test]
fn commit_answers_the_sha_of_the_commit_it_made() {
    saman::block_on_current(async move {
        let tmp = tempfile::tempdir().unwrap();
        let at = tmp.path().to_owned();
        let r = crate::clock::blocking(move |b| {
            let r = repo(b, &at, "app");
            sh(b, &r, "printf 'edited\\n' > a.txt");
            r
        })
        .await
        .unwrap();
        let p: Commit = serde_json::from_value(serde_json::json!({
            "root": r.to_string_lossy(), "message": "edit a", "all": true
        }))
        .unwrap();
        let at = tmp.path().to_owned();
        let shell = crate::clock::blocking(move |b| login(b, &at, "exec /bin/sh -c \"$4\""))
            .await
            .unwrap();
        let done = commit_quiet(&shell, &r, &p).await.unwrap();
        let at = r.clone();
        let head = crate::clock::blocking(move |b| {
            run::git(
                b,
                &at,
                As::Reader,
                &["rev-parse", "HEAD"],
                None,
                Some(LOCAL),
                None,
            )
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(done.sha, String::from_utf8_lossy(&head).trim());
    })
}

/// A shell environment with no login shell to read: git runs with the test's own environment.
pub(super) fn no_login() -> stofn::shell_env::ShellEnv {
    let shell = stofn::shell_env::ShellEnv::default();
    shell.replace(vec![("SHELL".to_owned(), "/nonexistent/sh".to_owned())]);
    shell
}

fn user(b: &saman::Blocking) -> As {
    As::User(stofn::user_env::UserEnv::read(
        b,
        &no_login(),
        Path::new("/"),
        None,
    ))
}

/// A shell environment whose `$SHELL` is a script of the lines BODY, in DIR.
fn login(b: &saman::Blocking, dir: &Path, body: &str) -> stofn::shell_env::ShellEnv {
    let at = dir.join("login-shell");
    let mut f = eitri::create_exclusive(b, &at, 0o755).unwrap();
    std::io::Write::write_all(&mut f, format!("#!/bin/sh\n{body}\n").as_bytes()).unwrap();
    let shell = stofn::shell_env::ShellEnv::default();
    shell.replace(vec![(
        "SHELL".to_owned(),
        at.to_string_lossy().into_owned(),
    )]);
    shell
}

/// A repository with one changed file, and a commit of every change.
async fn changed(tmp: &Path) -> (PathBuf, Commit) {
    let at = tmp.to_owned();
    let r = crate::clock::blocking(move |b| {
        let r = repo(b, &at, "app");
        sh(b, &r, "printf 'edited\\n' > a.txt");
        r
    })
    .await
    .unwrap();
    let p: Commit = serde_json::from_value(serde_json::json!({
        "root": r.to_string_lossy(), "message": "edit a", "all": true
    }))
    .unwrap();
    (r, p)
}

/// A shell that ends without saying its variables cannot be asked: the commit is made, and the answer says so.
#[test]
fn a_commit_of_a_shell_that_cannot_be_asked_says_so() {
    saman::block_on_current(async move {
        let tmp = tempfile::tempdir().unwrap();
        let (r, p) = changed(tmp.path()).await;
        let at = tmp.path().to_owned();
        let asked = tmp.path().join("asked");
        let body = format!("pwd >'{}'\nexit 0", asked.display());
        let shell = crate::clock::blocking(move |b| login(b, &at, &body))
            .await
            .unwrap();
        let done = commit_quiet(&shell, &r, &p).await.unwrap();
        let said = serde_json::to_value(&done).unwrap();
        let notice = said["notice"].as_str().unwrap_or_default();
        assert!(notice.contains("login shell"), "{said}");
        // the shell is asked in the repository: a folder can have variables of its own
        let folder = crate::clock::blocking(move |b| eitri::fs::read_to_string(b, &asked).unwrap())
            .await
            .unwrap();
        assert_eq!(Path::new(folder.trim_end()), r);
    })
}

/// A repository whose branch `main` has a merge of `side` that stopped on a conflict in a.txt.
fn conflicted(b: &saman::Blocking, tmp: &Path) -> PathBuf {
    let r = repo(b, tmp, "app");
    sh(
        b,
        &r,
        "git checkout -q -b side && printf 'side\\n' > a.txt && git commit -q -am side \
         && git checkout -q main && printf 'main\\n' > a.txt && git commit -q -am main \
         && ! git merge -q side",
    );
    r
}

/// What git says in R.
async fn says(r: &Path, args: &'static [&'static str]) -> String {
    let r = r.to_owned();
    let out =
        crate::clock::blocking(move |b| run::git(b, &r, As::Reader, args, None, Some(LOCAL), None))
            .await
            .unwrap()
            .unwrap();
    String::from_utf8_lossy(&out).into_owned()
}

// Proves: a commit of every change is refused while a file has a conflict: the refusal names it, no commit is made and
// the file keeps its conflict.
#[test]
fn a_commit_of_all_is_refused_while_a_file_has_a_conflict() {
    saman::block_on_current(async move {
        let tmp = tempfile::tempdir().unwrap();
        let at = tmp.path().to_owned();
        let (r, shell) = crate::clock::blocking(move |b| {
            (conflicted(b, &at), login(b, &at, "exec /bin/sh -c \"$4\""))
        })
        .await
        .unwrap();
        let p: Commit = serde_json::from_value(serde_json::json!({
            "root": r.to_string_lossy(), "message": "m", "all": true
        }))
        .unwrap();
        let head = says(&r, &["rev-parse", "HEAD"]).await;
        let e = commit_quiet(&shell, &r, &p).await.unwrap_err();
        assert!(e.message.contains("conflict: a.txt"), "{}", e.message);
        assert_eq!(says(&r, &["rev-parse", "HEAD"]).await, head);
        let open = says(&r, &["diff", "--name-only", "--diff-filter=U"]).await;
        assert_eq!(open.trim(), "a.txt", "the file was marked as resolved");
    })
}

// Proves: the undo of a merge commit is refused, and the merge commit stays the last one.
#[test]
fn the_undo_of_a_merge_commit_is_refused() {
    saman::block_on_current(async move {
        let tmp = tempfile::tempdir().unwrap();
        let at = tmp.path().to_owned();
        let (r, shell) = crate::clock::blocking(move |b| {
            let r = conflicted(b, &at);
            sh(
                b,
                &r,
                "printf 'both\\n' > a.txt && git commit -q -am merged",
            );
            (r, login(b, &at, "exec /bin/sh -c \"$4\""))
        })
        .await
        .unwrap();
        let p: Root =
            serde_json::from_value(serde_json::json!({ "root": r.to_string_lossy() })).unwrap();
        let head = says(&r, &["rev-parse", "HEAD"]).await;
        let e = undo_commit(&shell, p).await.unwrap_err();
        assert!(e.message.contains("is a merge"), "{}", e.message);
        assert_eq!(says(&r, &["rev-parse", "HEAD"]).await, head);
    })
}

/// A shell that does not start: nothing is staged and nothing is committed.
#[test]
fn a_commit_is_refused_before_anything_when_the_shell_does_not_start() {
    saman::block_on_current(async move {
        let tmp = tempfile::tempdir().unwrap();
        let (r, p) = changed(tmp.path()).await;
        let e = commit_quiet(&no_login(), &r, &p).await.unwrap_err();
        assert!(e.message.contains("login shell"), "{}", e.message);
        let staged = crate::clock::blocking(move |b| {
            run::git(
                b,
                &r,
                As::Reader,
                &["diff", "--cached", "--name-only"],
                None,
                Some(LOCAL),
                None,
            )
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(String::from_utf8_lossy(&staged), "");
    })
}

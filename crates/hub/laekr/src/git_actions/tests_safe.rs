//! What a command of the user's repository must not do: touch a file that was not named, leave a lock, lose what was
//! staged, or write other bytes than the file has.

use super::tests::{repo, sh};
use super::views::Checkout;
use super::*;
use serde_json::{Value, json};

/// A shell that answers with no variables of its own.
fn shell(b: &saman::Blocking, dir: &Path) -> ShellEnv {
    let at = dir.join("plain-shell");
    let mut f = eitri::create_exclusive(b, &at, 0o755).unwrap();
    std::io::Write::write_all(&mut f, b"#!/bin/sh\nexec /bin/sh \"$@\"\n").unwrap();
    let shell = ShellEnv::default();
    let name = at.to_string_lossy().into_owned();
    shell.replace(vec![("SHELL".to_owned(), name)]);
    shell
}

fn params<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

/// The output of git ARGS in R.
fn said(b: &saman::Blocking, r: &Path, args: &[&str]) -> String {
    let out = run::git(b, r, As::Reader, args, None, Some(LOCAL), None).unwrap();
    String::from_utf8_lossy(&out).trim_end().to_owned()
}

async fn ask(r: &Path, args: &'static [&'static str]) -> String {
    let r = r.to_owned();
    crate::clock::blocking(move |b| said(b, &r, args))
        .await
        .unwrap()
}

/// A repository in TMP after SCRIPT, and a shell for its commands.
async fn made(tmp: &Path, script: &'static str) -> (PathBuf, ShellEnv) {
    let at = tmp.to_owned();
    crate::clock::blocking(move |b| {
        let r = repo(b, &at, "app");
        sh(b, &r, script);
        (r, shell(b, &at))
    })
    .await
    .unwrap()
}

/// Catches: a name with `[`, `*` or a leading `:` that git reads as a pattern, so another file is staged or lost.
#[test]
fn a_name_with_pattern_letters_touches_only_its_file() {
    saman::block_on_current(async move {
        let tmp = tempfile::tempdir().unwrap();
        let script = "for f in '[id].tsx' d.tsx '*.md' a.md ':x' x; do printf 'old\\n' > \"./$f\"; done \
                      && git add . && git commit -q -m names \
                      && for f in '[id].tsx' d.tsx '*.md' a.md ':x' x; do printf 'new\\n' > \"./$f\"; done";
        let (r, shell) = made(tmp.path(), script).await;
        let named = json!({"root": r, "paths": ["[id].tsx", "*.md", ":x"]});
        stage(&shell, params(named.clone())).await.unwrap();
        let staged = ask(&r, &["diff", "--cached", "--name-only"]).await;
        assert_eq!(staged, "*.md\n:x\n[id].tsx");
        unstage(&shell, params(named.clone())).await.unwrap();
        assert_eq!(ask(&r, &["diff", "--cached", "--name-only"]).await, "");
        discard(&shell, params(named)).await.unwrap();
        let left = ask(&r, &["diff", "--name-only"]).await;
        assert_eq!(left, "a.md\nd.tsx\nx");
    })
}

/// Proves: the history comes a page at a time and a commit made between two pages moves no row; a file's text comes
/// in bounded ranges; a side that does not exist has no text.
#[test]
fn the_history_comes_in_pages_and_a_text_in_ranges() {
    saman::block_on_current(async move {
        let tmp = tempfile::tempdir().unwrap();
        let script = "head -c 600000 /dev/zero | tr '\\0' a > big && git add . \
                      && for i in 1 2 3 4 5; do git commit -q --allow-empty -m c$i; done";
        let (r, _) = made(tmp.path(), script).await;
        let page = |more: Value| {
            let mut p = json!({"root": r, "limit": 2});
            if !more.is_null() {
                p["cursor"] = more;
            }
            log(params(p))
        };
        let first = page(Value::Null).await.unwrap();
        ask(&r, &["rev-parse", "HEAD"]).await;
        let at = r.clone();
        crate::clock::blocking(move |b| sh(b, &at, "git commit -q --allow-empty -m later"))
            .await
            .unwrap();
        let second = page(json!(first.next)).await.unwrap();
        let subjects =
            |l: &Log| -> Vec<String> { l.commits.iter().map(|c| c.subject.clone()).collect() };
        assert_eq!(subjects(&first), ["c5", "c4"]);
        assert_eq!(subjects(&second), ["c3", "c2"]);

        let index = json!({"root": r, "path": "big", "side": "index"});
        let text = blob_text(params(index)).await.unwrap();
        assert_eq!(text.bytes, Some(600_000));
        assert_eq!(text.text.map(|t| t.len()), Some(1 << 18));
        assert_eq!(text.next_byte, Some(1 << 18));
        let theirs = json!({"root": r, "path": "big", "side": "theirs"});
        assert_eq!(blob_text(params(theirs)).await.unwrap(), Blob::default());
    })
}

/// Catches: the names of many files that do not fit on a command line.
#[test]
fn ten_thousand_long_names_are_staged() {
    saman::block_on_current(async move {
        let tmp = tempfile::tempdir().unwrap();
        let (r, shell) = made(tmp.path(), "true").await;
        let names: Vec<String> = (0..10_000).map(|i| format!("{i:0>230}")).collect();
        let (at, files) = (r.clone(), names.clone());
        crate::clock::blocking(move |b| {
            for name in files {
                eitri::fs::write(b, at.join(name), "x\n").unwrap();
            }
        })
        .await
        .unwrap();
        stage(&shell, params(json!({"root": r, "paths": names})))
            .await
            .unwrap();
        let staged = ask(&r, &["diff", "--cached", "--name-only"]).await;
        assert_eq!(staged.lines().count(), 10_000);
    })
}

/// Catches: a command that writes and is killed because it takes long (a large tree, a slow disk, a slow hook).
#[test]
fn a_switch_that_takes_long_ends_well() {
    saman::block_on_current(async move {
        let tmp = tempfile::tempdir().unwrap();
        let script = "git branch other && printf '#!/bin/sh\\nsleep 11\\n' > .git/hooks/post-checkout \
                      && chmod +x .git/hooks/post-checkout";
        let (r, shell) = made(tmp.path(), script).await;
        let p = json!({"root": r, "branch": "other", "create": false});
        checkout(&shell, params(p)).await.unwrap();
        assert_eq!(ask(&r, &["branch", "--show-current"]).await, "other");
    })
}

/// Catches: a stop that kills git before it can take its lock away.
#[test]
fn a_stopped_command_leaves_no_lock() {
    saman::entry(|b| {
        let tmp = tempfile::tempdir().unwrap();
        let r = repo(b, tmp.path(), "app");
        sh(
            b,
            &r,
            "git config filter.slow.clean 'touch .git/in-filter; sleep 30; cat' \
             && printf 'slow filter=slow\\n' > .gitattributes && printf 'x\\n' > slow",
        );
        let cancel = Arc::new(run::Stop::new().unwrap());
        let (at, stop, env) = (r.clone(), cancel.clone(), shell(b, tmp.path()));
        let running = saman::spawn_thread("test-add", move |b| {
            let env = UserEnv::read(b, &env, &at, None);
            let args = ["add", "slow"];
            run::git(b, &at, As::User(env), &args, None, None, Some(&stop))
        })
        .unwrap();
        let marker = r.join(".git/in-filter");
        skuld::wait_until("git in its filter", 20, || {
            eitri::fs::present(b, &marker).then_some(())
        });
        cancel.stop();
        let ended = saman::join(b, running).unwrap();
        assert_eq!(ended.unwrap_err().kind(), villa::Kind::Cancelled);
        assert!(!eitri::fs::present(b, r.join(".git/index.lock")));
    })
    .unwrap();
}

/// Catches: the login shell started again for each click, so that a slow startup file is paid each time.
#[test]
fn commands_close_in_time_read_the_login_shell_once() {
    saman::block_on_current(async move {
        let tmp = tempfile::tempdir().unwrap();
        let (r, _) = made(tmp.path(), "printf 'x\\n' >> a.txt").await;
        let dir = tmp.path().to_owned();
        let (shell, log) = crate::clock::blocking(move |b| {
            let (at, log) = (dir.join("counted-shell"), dir.join("reads"));
            let script = format!(
                "#!/bin/sh\necho x >> '{}'\nexec /bin/sh \"$@\"\n",
                log.display()
            );
            let mut f = eitri::create_exclusive(b, &at, 0o755).unwrap();
            std::io::Write::write_all(&mut f, script.as_bytes()).unwrap();
            let shell = ShellEnv::default();
            let name = at.to_string_lossy().into_owned();
            shell.replace(vec![("SHELL".to_owned(), name)]);
            (shell, log)
        })
        .await
        .unwrap();
        let p = json!({"root": r, "paths": ["a.txt"]});
        stage(&shell, params(p.clone())).await.unwrap();
        unstage(&shell, params(p)).await.unwrap();
        let reads = eitri::fs::read_to_string_async(&log).await.unwrap();
        assert_eq!(reads.lines().count(), 1, "{reads}");
    })
}

/// Catches: a hunk staged by its first line only, after the text moved.
#[test]
fn a_hunk_that_changed_since_it_was_shown_is_refused() {
    saman::entry(|b| {
        let tmp = tempfile::tempdir().unwrap();
        let r = repo(b, tmp.path(), "app");
        sh(
            b,
            &r,
            "printf 'a\\nb\\n' > t && git add t && git commit -q -m t",
        );
        let before = said(b, &r, &["ls-files", "-s", "t"]);
        let got = checkout_of(&r).stage_hunk(b, "t", "a\nC\n", 2, ("b\n", "B\n"));
        assert!(got.is_err(), "{got:?}");
        assert_eq!(said(b, &r, &["ls-files", "-s", "t"]), before);
    })
    .unwrap();
}

/// Catches: "commit all" that a hook refuses and that leaves everything staged.
#[test]
fn a_refused_commit_of_all_keeps_what_was_staged() {
    saman::block_on_current(async move {
        let tmp = tempfile::tempdir().unwrap();
        let script = "printf 'x\\n' >> a.txt && printf 'x\\n' >> b.txt && printf 'n\\n' > new \
                      && printf '#!/bin/sh\\nexit 1\\n' > .git/hooks/pre-commit && chmod +x .git/hooks/pre-commit";
        let (r, shell) = made(tmp.path(), script).await;
        let p = json!({"root": r, "message": "m", "all": true});
        assert!(commit(&shell, params(p)).await.is_err());
        assert_eq!(ask(&r, &["diff", "--cached", "--name-only"]).await, "");
        assert_eq!(ask(&r, &["ls-files", "new"]).await, "");
    })
}

/// Catches: "commit all" from a list that did not show what is staged, which takes every change and each new file.
#[test]
fn a_commit_of_all_is_refused_while_something_is_staged() {
    saman::block_on_current(async move {
        let tmp = tempfile::tempdir().unwrap();
        let script = "printf 'x\\n' >> a.txt && printf 'x\\n' >> b.txt && git add b.txt && printf 'n\\n' > new";
        let (r, shell) = made(tmp.path(), script).await;
        let head = ask(&r, &["rev-parse", "HEAD"]).await;
        let p = json!({"root": r, "message": "m", "all": true});
        let e = commit(&shell, params(p)).await.unwrap_err();
        assert!(e.message.contains("staged now"), "{}", e.message);
        assert_eq!(ask(&r, &["rev-parse", "HEAD"]).await, head);
        assert_eq!(ask(&r, &["diff", "--cached", "--name-only"]).await, "b.txt");
        assert_eq!(ask(&r, &["ls-files", "new"]).await, "");
    })
}

/// The repository in DIR, as the text commands see it.
fn checkout_of(dir: &Path) -> Checkout {
    Checkout::new(dir, &dir.join(".git"), None)
}

/// Catches: a hunk staged in a file that is not UTF-8, which rewrites bytes far from the hunk.
#[test]
fn a_hunk_of_a_file_that_is_not_utf8_is_refused() {
    saman::entry(|b| {
        let tmp = tempfile::tempdir().unwrap();
        let r = repo(b, tmp.path(), "app");
        sh(
            b,
            &r,
            "printf 'caf\\351\\nb\\n' > l.txt && git add l.txt && git commit -q -m latin",
        );
        let before = said(b, &r, &["ls-files", "-s", "l.txt"]);
        let text = "caf\u{fffd}\nB\n";
        let got = checkout_of(&r).stage_hunk(b, "l.txt", text, 2, ("b\n", "B\n"));
        assert!(got.is_err(), "{got:?}");
        assert_eq!(said(b, &r, &["ls-files", "-s", "l.txt"]), before);
    })
    .unwrap();
}

/// Catches: a hunk staged in a file in conflict, which settles the conflict with the base's text.
#[test]
fn a_hunk_of_a_file_in_conflict_is_refused() {
    saman::entry(|b| {
        let tmp = tempfile::tempdir().unwrap();
        let r = repo(b, tmp.path(), "app");
        sh(
            b,
            &r,
            "git switch -q -c side && printf 'side\\n' > a.txt && git commit -q -am side && git switch -q main \
             && printf 'main\\n' > a.txt && git commit -q -am main && ! git merge -q side",
        );
        let before = said(b, &r, &["ls-files", "-u"]);
        let got = checkout_of(&r).stage_hunk(b, "a.txt", "both\n", 1, ("main\n", "both\n"));
        assert!(got.is_err(), "{got:?}");
        assert_eq!(said(b, &r, &["ls-files", "-u"]), before);
    })
    .unwrap();
}

/// Catches: a new script that loses its executable bit when a hunk of it is staged.
#[test]
fn a_new_script_keeps_its_mode() {
    saman::entry(|b| {
        let tmp = tempfile::tempdir().unwrap();
        let r = repo(b, tmp.path(), "app");
        sh(b, &r, "printf '#!/bin/sh\\n' > run.sh && chmod +x run.sh");
        assert!(
            checkout_of(&r)
                .stage_hunk(b, "run.sh", "#!/bin/sh\n", 1, ("", "#!/bin/sh\n"))
                .unwrap()
        );
        let entry = said(b, &r, &["ls-files", "-s", "run.sh"]);
        assert!(entry.starts_with("100755 "), "{entry}");
    })
    .unwrap();
}

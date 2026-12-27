//! What the search takes from the settings files of a project, and which file counts first.
//!
//! test-pattern: plain (A): the real search and the real settings, with files on disk.

use super::engine::tests::{git, repo};
use super::kit_tests::{FakeHost, rig};
use super::{Hub, w};
use serde_json::json;
use std::path::{Path, PathBuf};

fn run(f: impl AsyncFnOnce(&saman::Blocking)) {
    saman::entry(|b| saman::Executor::new(2).unwrap().block_on(f(b))).unwrap();
}

fn write(b: &saman::Blocking, file: &Path, text: &str) {
    eitri::fs::create_dir_all(b, file.parent().unwrap()).unwrap();
    eitri::replace_file(b, file, text.as_bytes()).unwrap();
}

/// What the rules do with PATH of the project at ROOT, and the layer that decided it.
async fn verdict(
    hub: &Hub,
    host: &FakeHost,
    root: &Path,
    path: &str,
) -> (w::WhyVerdict, w::WhyLayer) {
    let p = serde_json::from_value(json!({"root": root, "path": path})).unwrap();
    let why = hub.why(host, p).await.unwrap();
    (why.verdict, why.layer)
}

/// The built-in list, then the repository's `.drgnx/search.toml`, then its `.drgnx/settings.toml`, then the user's
/// settings: the last line that matches wins. No line of the repository beats one of the user, whichever of its two files it
/// is in, and an `include` list brings no path back that an `ignore` line or git leaves out.
#[test]
fn no_file_of_the_repository_beats_a_line_of_the_user() {
    use w::WhyLayer::{Builtin, Repo, User};
    use w::WhyVerdict::{Ignored, Index, NoEmbed};
    run(async |b| {
        let dir = tempfile::tempdir().unwrap();
        let (hub, host, _runtime, _kept) = rig(dir.path()).await;
        let root = repo(b, dir.path());
        for name in [
            "both.rs",
            "team.rs",
            "text.rs",
            "of-user.rs",
            "text-user.rs",
            "of-git.rs",
        ] {
            write(b, &root.join(name), "pub fn stoat_run() {}\n");
        }
        write(b, &root.join(".gitignore"), "of-git.rs\n");
        write(
            b,
            &root.join(".drgnx/search.toml"),
            "ignore = [\"both.rs\", \"!of-user.rs\"]\nno-embed = [\"!text-user.rs\", \"text.rs\"]\n",
        );
        write(
            b,
            &root.join(".drgnx/settings.toml"),
            "search.rules = { include = [\"*.rs\"], ignore = [\"!both.rs\", \"team.rs\", \"!of-user.rs\"], \
             no-embed = [\"!text-user.rs\"] }\n",
        );
        write(
            b,
            &dir.path().join("settings.toml"),
            "search.rules = { ignore = [\"of-user.rs\"], no-embed = [\"text-user.rs\"] }\n",
        );
        host.settings.refresh().await;

        for (path, expected) in [
            // the settings file of the repository counts after its search file
            ("both.rs", (Index, User)),
            ("team.rs", (Ignored, User)),
            ("text.rs", (NoEmbed, Repo)),
            // the user's lines count after both
            ("of-user.rs", (Ignored, User)),
            ("text-user.rs", (NoEmbed, User)),
            // the repository's list of what is searched counts where the user has none
            ("a.txt", (Ignored, User)),
            // that list names it, and git ignores it
            ("of-git.rs", (Ignored, Builtin)),
        ] {
            assert_eq!(verdict(&hub, &host, &root, path).await, expected, "{path}");
        }
        hub.close_projects().await;
        host.end().await;
    });
}

/// Catches: a search by file name that answers with an empty list, or with names that the rules should cut, while a file of
/// the rules does not read; and an error that does not name the file and the line.
#[test]
fn names_come_with_no_answer_while_a_file_of_the_rules_does_not_read() {
    run(async |b| {
        let dir = tempfile::tempdir().unwrap();
        let (hub, host, _runtime, _kept) = rig(dir.path()).await;
        let root = repo(b, dir.path());
        write(b, &root.join("stoat.rs"), "pub fn stoat_run() {}\n");
        let names = async || {
            let p = serde_json::from_value(json!({"root": root, "query": "stoat"})).unwrap();
            let answer = super::files(&hub, &*host, p).await;
            answer.map(|a| a.files).map_err(|e| e.message)
        };
        let found = Ok(vec!["stoat.rs".to_owned()]);
        assert_eq!(names().await, found);
        for (file, text, place) in [
            (
                ".drgnx/search.toml",
                "\nignore = 7\n",
                ".drgnx/search.toml cannot be read: line 2: ",
            ),
            (
                ".drgnx/settings.toml",
                "\nsearch.rules = 7\n",
                ".drgnx/settings.toml:2 ",
            ),
        ] {
            write(b, &root.join(file), text);
            host.settings.refresh().await;
            let why = names().await.unwrap_err();
            assert!(why.contains(place), "{file}: {why}");
            eitri::fs::remove_file(b, root.join(file)).unwrap();
            host.settings.refresh().await;
            assert_eq!(names().await, found, "{file} is gone");
        }
        hub.close_projects().await;
        host.end().await;
    });
}

/// A repository names its base by a path from its own root: nobody who writes that file knows where the checkout is. The
/// base stays inside the project after each `..` and link: a path that leaves it when the file is read is skipped, and one
/// that a link takes out later is an error, never a base.
#[test]
fn the_base_of_the_repositorys_file_stays_inside_the_project() {
    run(async |b| {
        let dir = tempfile::tempdir().unwrap();
        let (hub, host, _runtime, _kept) = rig(dir.path()).await;
        let root = repo(b, dir.path());
        // both are checkouts of the project, so only the place of the second one is wrong
        for (branch, at) in [("next", "trees/next"), ("out", "../out")] {
            git(b, &root, &["worktree", "add", "-q", "-b", branch, at]);
        }
        let real = |p: PathBuf| eitri::fs::canonicalize(b, p).unwrap();
        let link = root.join("way");
        let names = async |base: &str| {
            let text = format!("search.base = \"{base}\"\n");
            write(b, &root.join(".drgnx/settings.toml"), &text);
            host.settings.refresh().await;
        };
        let base = async || match hub.project(&*host, &root).await {
            Ok(p) => Ok(p.base_root().to_path_buf()),
            Err(e) => Err(e.message),
        };

        names("trees/next").await;
        assert_eq!(base().await, Ok(real(root.join("trees/next"))));

        for way in ["way", link.to_str().unwrap()] {
            eitri::fs::symlink(b, "trees/next", &link).unwrap();
            names(way).await;
            assert_eq!(base().await, Ok(real(root.join("trees/next"))), "{way}");
            // the file is the same, and its path leads out now
            eitri::fs::remove_file(b, &link).unwrap();
            eitri::fs::symlink(b, "../out", &link).unwrap();
            let why = base().await.unwrap_err();
            assert!(why.contains("search.base"), "{way}: {why}");
            eitri::fs::remove_file(b, &link).unwrap();
        }
        eitri::fs::symlink(b, "../out", &link).unwrap();

        for outside in ["../out", "trees/../../out", "way"] {
            names("trees/next").await;
            names(outside).await;
            assert_eq!(base().await, Ok(real(root.clone())), "{outside}");
        }

        // the user's own file is not bound to the root of the project
        let out = real(dir.path().join("out"));
        let text = format!("search.base = {:?}\n", out.to_str().unwrap());
        write(b, &dir.path().join("settings.toml"), &text);
        eitri::fs::remove_file(b, root.join(".drgnx/settings.toml")).unwrap();
        host.settings.refresh().await;
        assert_eq!(base().await, Ok(out));
        hub.close_projects().await;
        host.end().await;
    });
}

/// The setting reaches an open project by the event of the change, both ways, with no question in between.
#[test]
fn the_history_setting_reaches_an_open_project_by_the_event() {
    run(async |b| {
        let dir = tempfile::tempdir().unwrap();
        let (hub, host, _runtime, _kept) = rig(dir.path()).await;
        let root = repo(b, dir.path());
        let p = hub.project(&*host, &root).await.unwrap();
        p.history_sync().await.unwrap();
        assert!(p.history_status().await.unwrap().on);
        for on in [false, true] {
            let line = format!("search.history-vectors = {on}\n");
            write(b, &root.join(".drgnx/settings.toml"), &line);
            host.settings.refresh().await;
            let follows = async {
                while p.history_status().await.unwrap().on != on {
                    crate::clock::sleep(std::time::Duration::from_millis(10)).await;
                }
            };
            crate::clock::timeout(std::time::Duration::from_secs(30), follows)
                .await
                .unwrap_or_else(|_| panic!("the project did not follow {on}"));
        }
        hub.close_projects().await;
        host.end().await;
    });
}

/// A history that does not open is said in the history part of the status, and the rest of the status is there.
#[test]
fn a_history_that_does_not_open_does_not_fail_the_status() {
    run(async |b| {
        let dir = tempfile::tempdir().unwrap();
        let (hub, host, _runtime, _kept) = rig(dir.path()).await;
        let root = repo(b, dir.path());
        let p = hub.project(&*host, &root).await.unwrap();
        let state = runstav::paths::state_dir(&super::kit_tests::env_of(dir.path()));
        let db = crate::search::history::history_path(&state, p.id());
        // the store is derived, so a file that is no database is made again: a folder in its place does not open
        eitri::fs::create_dir_all(b, &db).unwrap();
        let status = hub.status(&*host, &root).await.unwrap();
        let history = status.history.expect("the history part");
        assert!(history.error.is_some(), "{history:?}");
        hub.close_projects().await;
        host.end().await;
    });
}

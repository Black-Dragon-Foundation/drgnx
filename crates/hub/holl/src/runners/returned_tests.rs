//! A runner's returned changes as the hub's edit history records them (`leidangr::runners::returned`'s other rows are
//! in that crate: they need no history).

use super::returned::{Back, Writes, take_back};
use forseti::RunnerTrust;
use hofr::{JobRef, Nonce};
use std::path::{Path, PathBuf};

/// A job folder, the user's tree (README and src/a.rs) and the runner's copy changed as CHANGE did, its returned
/// patch (sleipnir's own) in the folder.
fn returned(b: &saman::Blocking, change: impl Fn(&Path)) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let (tree, base, copy, job) = (
        t.path().join("tree"),
        t.path().join("base"),
        t.path().join("copy"),
        t.path().join("job"),
    );
    for d in [&tree, &base, &copy] {
        eitri::fs::create_dir_all(b, d.join("src")).unwrap();
        eitri::fs::write(b, d.join("README"), "one\n").unwrap();
        eitri::fs::write(b, d.join("src/a.rs"), "fn a() {}\n").unwrap();
    }
    eitri::fs::create_dir(b, &job).unwrap();
    change(&copy);
    let c = sleipnir::sync::returned::changes(b, &base, &copy, &["**".to_string()]).unwrap();
    eitri::fs::write(b, super::queue::returned_file(&job, "patch", ""), c.patch).unwrap();
    (t, tree, job)
}

fn back(tree: &Path) -> Back {
    Back {
        writes: vec!["**".into()],
        worktree: Some(tree.to_path_buf()),
        from: JobRef {
            job: "xj".into(),
            attempt: 1,
            nonce: Nonce([1; 16]),
        },
        runner: "desk".into(),
        trust: RunnerTrust::Mine,
    }
}

/// [D]22b: an applied patch is one version of the project's history, the starting session's, with every file it
/// wrote, recorded before the files change.
#[test]
fn an_applied_patch_is_one_history_version() {
    saman::entry(|b| {
        let (t, tree, job) = returned(b, |c| {
            eitri::fs::write(b, c.join("README"), "one\ntwo\n").unwrap();
            eitri::fs::write(b, c.join("src/b.rs"), "fn b() {}\n").unwrap();
        });
        let git = |args: &[&str]| {
            let ok = crate::proc::Command::new("git")
                .args([
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .current_dir(&tree)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output(b)
                .unwrap()
                .status
                .success();
            assert!(ok, "git {args:?}");
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "base"]);
        let svc = laekr::streams::Service::open(
            b,
            &t.path().join("streams"),
            straumr::Bus::new(straumr::Limits::default()),
        )
        .unwrap();
        // the one await: a runtime of the test's own
        saman::Executor::new(2)
            .unwrap()
            .block_on(svc.open_project(&tree, "main"))
            .unwrap();
        let record = |at: &Path, w: &Writes| {
            let (root, w) = (at.to_path_buf(), w.to_vec());
            svc.call_sync(b, move |b, st| {
                laekr::streams::returned::record_returned(
                    b,
                    st,
                    &laekr::streams::sessions::repo_branch(b, &root, "main"),
                    &root,
                    &w,
                    Some("s1"),
                    "desk",
                )
            })
            .and_then(|r| r)
            .map(|_| ())
            .map_err(|e| crate::runners::returned::Unrecorded::Failed(e.to_string()))
        };
        let lines = take_back(b, &job, &back(&tree), false, &record);
        assert_eq!(lines, vec!["runner desk's changes were applied to 2 files"]);
        let at = tree.to_path_buf();
        let (texts, returned) = svc
            .call_sync(b, move |b, st| -> villa::Result<_> {
                let s = st.trunk(&laekr::streams::sessions::repo_branch(b, &at, "main"))?;
                let text = |st: &mut spor::Store, p: &str| {
                    st.text(b, s, Path::new(p))
                        .map(|t| t.map(|b| String::from_utf8_lossy(&b).into_owned()))
                };
                let texts = (text(st, "README")?, text(st, "src/b.rs")?);
                let mut returned = Vec::new();
                for take in st.takes(b, s)? {
                    if take.cause.step.as_deref() == Some("returned") {
                        let mut paths = Vec::new();
                        for h in st.take_hunks(b, s, take.index)? {
                            paths.push(h.path.to_string_lossy().into_owned());
                        }
                        paths.sort();
                        paths.dedup();
                        returned.push((take.cause.session.clone(), paths));
                    }
                }
                Ok((texts, returned))
            })
            .unwrap()
            .unwrap();
        assert_eq!(texts.0.as_deref(), Some("one\ntwo\n"));
        assert_eq!(texts.1.as_deref(), Some("fn b() {}\n"));
        assert_eq!(
            returned,
            [(
                Some("s1".to_owned()),
                vec!["README".to_owned(), "src/b.rs".to_owned()]
            )],
            "one take of both files, the starting session's"
        );
    })
    .unwrap();
}

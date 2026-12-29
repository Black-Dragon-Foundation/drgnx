//! The history's views against a real store in a temporary folder: a session's writes through the port, then who wrote
//! what, the hunks of a record, why a line is there and the revert of one hunk.

use super::*;
use einherjar::history::{EditHistory, Landing};
use spor::Cause;
use std::sync::Arc;

fn run<F: std::future::Future>(f: F) -> F::Output {
    saman::Executor::new(2).unwrap().block_on(f)
}

struct Fx {
    _dir: tempfile::TempDir,
    root: PathBuf,
    svc: Arc<Service>,
}

fn cause(step: &str) -> Cause {
    Cause {
        session: Some("a1".into()),
        step: Some(step.into()),
        ..Cause::default()
    }
}

/// A checkout on branch `main`, and the service with the session `a1`'s two writes of `b.txt`: `one\n`, then `one\ntwo\n`.
async fn fx() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("work");
    eitri::fs::create_dir_all_async(&root).await.unwrap();
    let at = dir.path().join("streams");
    let svc = Arc::new(
        crate::clock::blocking(move |b| {
            Service::open(b, &at, straumr::Bus::new(straumr::Limits::default()))
        })
        .await
        .unwrap()
        .unwrap(),
    );
    svc.open_project(&root, "main").await.unwrap();
    // the session's port blocks (the store's thread answers it): its writes go in one blocking hop
    let (s2, r2) = (svc.clone(), root.clone());
    crate::clock::blocking(move |b| {
        let tree = super::super::Sessions::new(s2, Arc::new(|_| false))
            .of_tree(b, &r2)
            .expect("a checkout the editor opened");
        let landed = Landing::landed();
        tree.on_agent_write(b, "b.txt", b"one\n", "a1", cause("1"), &landed)
            .unwrap();
        tree.on_agent_write(b, "b.txt", b"one\ntwo\n", "a1", cause("2"), &landed)
            .unwrap();
    })
    .await
    .unwrap();
    Fx {
        _dir: dir,
        root,
        svc,
    }
}

/// A run of one take is one span: the author is the agent, the record is the take, the cause names session and step.
#[test]
fn blame_names_the_take_and_the_agent_of_each_run() {
    run(async {
        let f = fx().await;
        let spans = on(&f.svc, |b, st| {
            let s = st.trunk(&crate::streams::repo_branch_in(st, "main"))?;
            spans_of(b, st, s, Path::new("b.txt"), 0..100)
        })
        .await
        .unwrap();
        assert_eq!(spans.len(), 2, "one span for each take: {spans:?}");
        assert_eq!((spans[0].start, spans[0].end), (0, 4));
        assert_eq!((spans[1].start, spans[1].end), (4, 8));
        assert_ne!(spans[0].record, spans[1].record);
        assert_eq!(spans[0].step.as_deref(), Some("1"));
        assert_eq!(spans[1].step.as_deref(), Some("2"));
        assert_eq!(spans[1].session.as_deref(), Some("a1"));
        assert_eq!(
            spans[1].author,
            Some(json!({"kind": "agent", "session": "a1"}))
        );
    })
}

/// The hunks of a session's records, and the record and hunk that wrote a line.
#[test]
fn hunks_and_provenance_name_the_record_that_wrote_a_line() {
    run(async {
        let f = fx().await;
        let hunks = on(&f.svc, |b, st| {
            let main = crate::streams::repo_branch_in(st, "main");
            hunks_of(b, st, &main, None, Some("a1"))
        })
        .await
        .unwrap();
        assert_eq!(hunks.len(), 2, "{hunks:?}");
        assert_eq!(hunks[1].cause.step.as_deref(), Some("2"));
        assert_eq!(
            (
                hunks[1].start_line,
                hunks[1].end_line,
                hunks[1].text.as_str()
            ),
            (2, 2, "two\n")
        );
        assert_eq!(hunks[1].state, w::HunkState::Live);
        let at = on(&f.svc, |b, st| {
            let main = crate::streams::repo_branch_in(st, "main");
            hunk_at(b, st, &main, Path::new("b.txt"), 2)
        })
        .await
        .unwrap();
        let index = usize::try_from(hunks[1].index).unwrap();
        assert_eq!(at, Some((hunks[1].op, index)));
        let none = on(&f.svc, |b, st| {
            let main = crate::streams::repo_branch_in(st, "main");
            hunk_at(b, st, &main, Path::new("b.txt"), 9)
        })
        .await
        .unwrap();
        assert_eq!(none, None, "a line past the text has no record");
    })
}

/// Reverting a hunk puts the old text back in the stream and in the file, refuses a file the history does not hold as it
/// is, and a hunk reverted already answers undone.
#[test]
fn reverting_a_hunk_writes_the_file_and_a_second_time_is_undone() {
    run(async {
        let f = fx().await;
        let (root, r2) = (f.root.clone(), f.root.clone());
        let hunks = on(&f.svc, |b, st| {
            let main = crate::streams::repo_branch_in(st, "main");
            hunks_of(b, st, &main, None, Some("a1"))
        })
        .await
        .unwrap();
        let (op, index) = (
            usize::try_from(hunks[1].op).unwrap(),
            usize::try_from(hunks[1].index).unwrap(),
        );
        // the disk does not hold what the history holds: stale, nothing written
        eitri::fs::write_async(root.join("b.txt"), "other\n")
            .await
            .unwrap();
        let stale = on(&f.svc, move |b, st| {
            let main = crate::streams::repo_branch_in(st, "main");
            revert_in(
                b,
                st,
                &bru::Top::of(b, &r2),
                &r2.join("journals"),
                &main,
                HunkAt {
                    op,
                    rel: Path::new("b.txt"),
                    index,
                },
            )
            .map(|_| ())
        })
        .await;
        assert!(
            stale.unwrap_err().message.contains("stale"),
            "a file the history does not hold is refused"
        );
        eitri::fs::write_async(root.join("b.txt"), "one\ntwo\n")
            .await
            .unwrap();
        let r3 = root.clone();
        let done = on(&f.svc, move |b, st| {
            let main = crate::streams::repo_branch_in(st, "main");
            revert_in(
                b,
                st,
                &bru::Top::of(b, &r3),
                &r3.join("journals"),
                &main,
                HunkAt {
                    op,
                    rel: Path::new("b.txt"),
                    index,
                },
            )
        })
        .await
        .unwrap();
        assert!(matches!(done, Outcome::Applied(_)));
        assert_eq!(
            eitri::fs::read_to_string_async(root.join("b.txt"))
                .await
                .unwrap(),
            "one\n"
        );
        let r4 = root.clone();
        let again = on(&f.svc, move |b, st| {
            let main = crate::streams::repo_branch_in(st, "main");
            revert_in(
                b,
                st,
                &bru::Top::of(b, &r4),
                &r4.join("journals"),
                &main,
                HunkAt {
                    op,
                    rel: Path::new("b.txt"),
                    index,
                },
            )
        })
        .await
        .unwrap();
        assert!(matches!(again, Outcome::Undone(_)), "undone already");
    })
}

/// A file an editor holds with unsaved text (the disk is not the stream's text, and the document has a journal): the undo
/// is made in the stream, the disk is left as it is and the answer says in-buffer.
#[test]
fn a_file_an_editor_holds_is_reverted_in_the_stream_and_not_on_disk() {
    run(async {
        let f = fx().await;
        let hunks = on(&f.svc, |b, st| {
            let main = crate::streams::repo_branch_in(st, "main");
            hunks_of(b, st, &main, None, Some("a1"))
        })
        .await
        .unwrap();
        let (op, index) = (
            usize::try_from(hunks[1].op).unwrap(),
            usize::try_from(hunks[1].index).unwrap(),
        );
        let journals = f.root.join("journals");
        let doc = on(&f.svc, |b, st| {
            let s = st.trunk(&crate::streams::repo_branch_in(st, "main"))?;
            Ok(st.paths(b, s)?.get(Path::new("b.txt")).copied())
        })
        .await
        .unwrap()
        .expect("the document of b.txt");
        eitri::fs::create_dir_all_async(journals.join(format!("{:016x}", doc.0)))
            .await
            .unwrap();
        eitri::fs::write_async(f.root.join("b.txt"), "other\n")
            .await
            .unwrap();
        let (r, j) = (f.root.clone(), journals.clone());
        let out = on(&f.svc, move |b, st| {
            let main = crate::streams::repo_branch_in(st, "main");
            revert_in(
                b,
                st,
                &bru::Top::of(b, &r),
                &j,
                &main,
                HunkAt {
                    op,
                    rel: Path::new("b.txt"),
                    index,
                },
            )
        })
        .await
        .unwrap();
        assert!(matches!(out, Outcome::InBuffer(_)), "in the stream only");
        assert_eq!(
            eitri::fs::read_to_string_async(f.root.join("b.txt"))
                .await
                .unwrap(),
            "other\n",
            "the disk is the editor's to save"
        );
        let text = on(&f.svc, |b, st| {
            let s = st.trunk(&crate::streams::repo_branch_in(st, "main"))?;
            Ok(st.text(b, s, Path::new("b.txt"))?.unwrap_or_default())
        })
        .await
        .unwrap();
        assert_eq!(text, b"one\n", "the stream has the old text back");
    })
}

/// Another project beside `f`'s, opened on `branch`: its session `a2` has the file `b.txt` change from `mine\n` to
/// `mine\nagent\n`.
async fn beside(f: &Fx, branch: &str) -> PathBuf {
    let root = f._dir.path().join("second");
    eitri::fs::create_dir_all_async(&root).await.unwrap();
    let head = root.join(".git");
    eitri::fs::create_dir_all_async(&head).await.unwrap();
    eitri::fs::write_async(head.join("HEAD"), format!("ref: refs/heads/{branch}\n"))
        .await
        .unwrap();
    eitri::fs::write_async(root.join("b.txt"), "mine\n")
        .await
        .unwrap();
    f.svc.open_project(&root, branch).await.unwrap();
    let (s2, r2) = (f.svc.clone(), root.clone());
    crate::clock::blocking(move |b| {
        let tree = super::super::Sessions::new(s2, Arc::new(|_| false))
            .of_tree(b, &r2)
            .expect("a checkout the editor opened");
        let cause = Cause {
            session: Some("a2".into()),
            step: Some("2".into()),
            ..Cause::default()
        };
        let landed = Landing::landed();
        tree.on_agent_write(b, "b.txt", b"mine\nagent\n", "a2", cause, &landed)
            .unwrap();
        eitri::fs::write(b, r2.join("b.txt"), "mine\nagent\n").unwrap();
    })
    .await
    .unwrap();
    root
}

/// "Keep mine" of a revert in one project writes no text of another project on the same branch name.
#[test]
fn keep_mine_in_one_project_gives_no_text_of_another() {
    run(async {
        let f = fx().await;
        beside(&f, "main").await;
        let svc = f.svc.clone();
        let kept = crate::clock::blocking(move |b| crate::streams::revert::kept(b, &svc, "a2", 1))
            .await
            .unwrap()
            .unwrap();
        let file = kept.get(Path::new("b.txt")).expect("the file of the step");
        assert_eq!(
            (file.now.as_str(), file.after.as_str()),
            ("mine\nagent\n", "mine\n")
        );
    })
}

/// A hunk reverted in one project writes no text of another project on the same branch name.
#[test]
fn a_hunk_reverted_in_one_project_gives_no_text_of_another() {
    run(async {
        let f = fx().await;
        let root = beside(&f, "main").await;
        let there = root.clone();
        let hunks = on(&f.svc, move |b, st| {
            // each repository has its own trunk: the hunks are of the one beside
            let main = crate::streams::sessions::repo_branch(b, &there, "main");
            hunks_of(b, st, &main, None, Some("a2"))
        })
        .await
        .unwrap();
        let (op, index) = (
            usize::try_from(hunks[0].op).unwrap(),
            usize::try_from(hunks[0].index).unwrap(),
        );
        let r2 = root.clone();
        let done = on(&f.svc, move |b, st| {
            let at = HunkAt {
                op,
                rel: Path::new("b.txt"),
                index,
            };
            let main = crate::streams::sessions::repo_branch(b, &r2, "main");
            revert_in(
                b,
                st,
                &bru::Top::of(b, &r2),
                &r2.join("journals"),
                &main,
                at,
            )
        })
        .await
        .unwrap();
        assert!(matches!(done, Outcome::Applied(_)));
        let text = eitri::fs::read_to_string_async(root.join("b.txt"))
            .await
            .unwrap();
        assert_eq!(text, "mine\n");
    })
}

/// A take in one project does not see the branches of another project.
#[test]
fn a_take_in_one_project_gives_no_text_of_another() {
    run(async {
        let f = fx().await;
        // the project of `fx` is on `main`, the other one on `side`
        let root = beside(&f, "side").await;
        let r2 = f.root.clone();
        let got = on(&f.svc, move |b, st| {
            crate::streams::branches::compare(b, st, &r2, "main", "side")
        })
        .await;
        let err = got.expect_err("no branch `side` in this project");
        assert!(err.message.contains("no such branch"), "{root:?}: {err:?}");
    })
}

/// git ignores the file, so the tree before the call cannot say what it held: the file is not removed and made again,
/// and a hunk's revert asks.
#[test]
fn a_hunk_revert_of_an_ignored_file_asks() {
    run(async {
        let f = fx().await;
        let checkpoints = tempfile::tempdir().unwrap();
        let (svc, root) = (f.svc.clone(), f.root.clone());
        let at = checkpoints.path().to_path_buf();
        crate::clock::blocking(move |b| {
            eitri::fs::write(b, root.join(".gitignore"), "x.log\n").unwrap();
            let tree = super::super::Sessions::new(svc, Arc::new(|_| false))
                .of_tree(b, &root)
                .expect("a checkout the editor opened");
            let landed = Landing::landed();
            tree.on_agent_write(b, "x.log", b"one\n", "a3", of_a3("1"), &landed)
                .unwrap();
            eitri::fs::write(b, root.join("x.log"), "one\n").unwrap();
            let start = einherjar::history::Start {
                mark: tree.mark(b, &of_a3("2")).unwrap(),
                tree: crate::snapshot::write_tree_before(
                    b,
                    &crate::snapshot::Checkpoints::unguarded(at.clone()),
                    &root,
                    "a3",
                )
                .unwrap(),
                checkpoints: at,
                before_run: true,
            };
            eitri::fs::write(b, root.join("x.log"), "one\ntwo\n").unwrap();
            let named = ["x.log".to_string()];
            let step = einherjar::history::StepClaim {
                named: &named,
                plain_git: false,
                reports: &[],
                sid: "a3",
                cause: of_a3("2"),
                end: 0.0,
                start: Some(&start),
            };
            tree.claim(b, step).unwrap();
        })
        .await
        .unwrap();
        let hunks = on(&f.svc, |b, st| {
            let main = crate::streams::repo_branch_in(st, "main");
            hunks_of(b, st, &main, None, Some("a3"))
        })
        .await
        .unwrap();
        let hunk = hunks.last().expect("the hunk of the claim");
        let (op, index) = (
            usize::try_from(hunk.op).unwrap(),
            usize::try_from(hunk.index).unwrap(),
        );
        let root = f.root.clone();
        let done = on(&f.svc, move |b, st| {
            let at = HunkAt {
                op,
                rel: Path::new("x.log"),
                index,
            };
            let main = crate::streams::sessions::repo_branch(b, &root, "main");
            let top = bru::Top::of(b, &root);
            revert_in(b, st, &top, &root.join("journals"), &main, at)
        })
        .await
        .unwrap();
        assert!(matches!(done, Outcome::Conflict(_)), "it must ask");
        let text = eitri::fs::read_to_string_async(f.root.join("x.log"))
            .await
            .unwrap();
        assert_eq!(text, "one\ntwo\n");
    })
}

fn of_a3(step: &str) -> Cause {
    Cause {
        session: Some("a3".into()),
        step: Some(step.into()),
        ..Cause::default()
    }
}

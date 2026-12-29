//! Fork, compare and take against a real store in a temporary folder: two checkouts on two branches, a session writing in
//! each, then the seeds of a fork, the hunks that differ and the hunks a take puts across.

use super::*;
use crate::streams::Service;
use einherjar::history::{EditHistory, Landing};
use serde_json::json;
use spor::Cause;
use std::path::PathBuf;
use std::sync::Arc;

fn run<F: std::future::Future>(f: F) -> F::Output {
    saman::Executor::new(2).unwrap().block_on(f)
}

struct Fx {
    _dir: tempfile::TempDir,
    main: PathBuf,
    fork: PathBuf,
    svc: Arc<Service>,
}

fn cause(sid: &str, step: &str) -> Cause {
    Cause {
        session: Some(sid.into()),
        step: Some(step.into()),
        ..Cause::default()
    }
}

/// Two checkouts, `main` and `fork`, as the editor opened them.
async fn fx() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let (main, fork) = (dir.path().join("main"), dir.path().join("fork"));
    eitri::fs::create_dir_all_async(&main).await.unwrap();
    eitri::fs::create_dir_all_async(&fork).await.unwrap();
    // `fork` is a worktree of the repository of `main`
    let linked = main.join(".git/worktrees/fork");
    eitri::fs::create_dir_all_async(&linked).await.unwrap();
    eitri::fs::write_async(linked.join("commondir"), "../..\n")
        .await
        .unwrap();
    eitri::fs::write_async(fork.join(".git"), format!("gitdir: {}\n", linked.display()))
        .await
        .unwrap();
    let at = dir.path().join("streams");
    let svc = Arc::new(
        crate::clock::blocking(move |b| {
            Service::open(b, &at, straumr::Bus::new(straumr::Limits::default()))
        })
        .await
        .unwrap()
        .unwrap(),
    );
    svc.open_project(&main, "main").await.unwrap();
    svc.open_project(&fork, "fork").await.unwrap();
    Fx {
        _dir: dir,
        main,
        fork,
        svc,
    }
}

impl Fx {
    /// Session `sid` writes `rel` in the checkout `root`: the take, then the file (one blocking hop: the port blocks).
    async fn write(&self, root: &Path, sid: &str, rel: &str, text: &str, step: &str) {
        let svc = self.svc.clone();
        let (root, sid, rel, text, step) = (
            root.to_owned(),
            sid.to_owned(),
            rel.to_owned(),
            text.to_owned(),
            step.to_owned(),
        );
        crate::clock::blocking(move |b| {
            let tree = crate::streams::Sessions::new(svc, Arc::new(|_| false))
                .of_tree(b, &root)
                .expect("a checkout the editor opened");
            let (cause, landed) = (cause(&sid, &step), Landing::landed());
            tree.on_agent_write(b, &rel, text.as_bytes(), &sid, cause, &landed)
                .unwrap();
            eitri::fs::write(b, root.join(&rel), text).unwrap();
        })
        .await
        .unwrap();
    }

    async fn on<T: Send + 'static>(
        &self,
        f: impl FnOnce(&saman::Blocking, &mut Store) -> villa::Result<T> + Send + 'static,
    ) -> T {
        self.svc.call(f).await.unwrap().unwrap()
    }

    /// `main` as the source agent `s1` left it (`b.txt` one line, then two) and `fork` as the fork's agent `f1` wrote it
    /// after the cut at `s1`'s step 1.
    async fn two(&self) {
        self.write(&self.main, "s1", "b.txt", "one\n", "1").await;
        self.write(&self.main, "s1", "b.txt", "one\ntwo\n", "2")
            .await;
        let seeded = self
            .on(|b, st| {
                let key = |st: &Store, name| crate::streams::repo_branch_in(st, name);
                let (main, fork) = (key(st, "main"), key(st, "fork"));
                seed_fork(b, st, &main, "s1", 1, &fork, Path::new("/no-tree"))
            })
            .await;
        assert_eq!(seeded, 1, "the cut holds b.txt");
        eitri::fs::write_async(self.fork.join("b.txt"), "one\n")
            .await
            .unwrap();
        self.write(&self.fork, "f1", "b.txt", "one\nthree\n", "1")
            .await;
    }
}

/// Compare names, per hunk, the offsets in both texts, both texts, and who wrote the other branch's text in which take, the
/// session and the step of that take.
#[test]
fn compare_names_the_author_and_take_of_each_hunk() {
    run(async {
        let f = fx().await;
        f.two().await;
        let c = f
            .on({
                let root = f.main.clone();
                move |b, st| compare(b, st, &root, "main", "fork")
            })
            .await;
        assert_eq!(c.files.len(), 1, "{c:?}");
        assert_eq!(c.files[0].path, "b.txt");
        let [h] = &c.files[0].hunks[..] else {
            panic!("one hunk: {c:?}")
        };
        assert_eq!(
            (h.ours_start, h.ours_end, h.theirs_start, h.theirs_end),
            (4, 8, 4, 10)
        );
        assert_eq!(
            (h.ours_text.as_str(), h.theirs_text.as_str()),
            ("two\n", "three\n")
        );
        assert_eq!(h.author, Some(json!({"kind": "agent", "session": "f1"})));
        assert_eq!(h.session.as_deref(), Some("f1"));
        assert_eq!(h.step.as_deref(), Some("1"));
        assert!(h.record.is_some(), "{h:?}");
        let back = f
            .on({
                let root = f.main.clone();
                move |b, st| compare(b, st, &root, "fork", "main")
            })
            .await;
        let h = &back.files[0].hunks[0];
        assert_eq!(h.theirs_text, "two\n");
        assert_eq!(h.author, Some(json!({"kind": "agent", "session": "s1"})));
        assert_eq!(h.step.as_deref(), Some("2"));
        // a branch with no stream is no branch to compare
        let root = f.main.clone();
        let refused = f
            .svc
            .call(move |b, st| compare(b, st, &root, "main", "nowhere"))
            .await
            .unwrap()
            .expect_err("no such branch");
        assert!(refused.to_string().contains("no such branch"), "{refused}");
    })
}

/// A fork holds the texts the source had at the cut, written by no take (blame leaves them out), and the cut before the
/// session's first take holds nothing.
#[test]
fn a_fork_starts_with_the_sources_texts_at_the_cut() {
    run(async {
        let f = fx().await;
        f.write(&f.main, "s1", "b.txt", "one\n", "1").await;
        f.write(&f.main, "s1", "b.txt", "one\ntwo\n", "2").await;
        let seeded = f
            .on(|b, st| {
                let main = crate::streams::repo_branch_in(st, "main");
                let cut = |name: &str| spor::RepoBranch {
                    repo: main.repo.clone(),
                    name: name.to_owned(),
                };
                let none_there = Path::new("/no-tree");
                let one = seed_fork(b, st, &main, "s1", 1, &cut("cut1"), none_there)?;
                let two = seed_fork(b, st, &main, "s1", 2, &cut("cut2"), none_there)?;
                let none = seed_fork(b, st, &main, "s1", 0, &cut("cut0"), none_there)?;
                Ok((one, two, none))
            })
            .await;
        assert_eq!(seeded, (1, 1, 0));
        let texts = f
            .on(|b, st| {
                let mut out = Vec::new();
                for branch in ["cut1", "cut2", "cut0"] {
                    let s = st.trunk(&crate::streams::repo_branch_in(st, branch))?;
                    out.push(
                        st.text(b, s, Path::new("b.txt"))?
                            .map(|t| String::from_utf8_lossy(&t).into_owned()),
                    );
                }
                Ok(out)
            })
            .await;
        assert_eq!(
            texts,
            [
                Some("one\n".to_owned()),
                Some("one\ntwo\n".to_owned()),
                None
            ]
        );
        // no take of the session wrote the seeds: the compare of a branch with its seed has no author to name
        let c = f
            .on({
                let root = f.main.clone();
                move |b, st| compare(b, st, &root, "cut2", "main")
            })
            .await;
        assert!(c.files.is_empty(), "{c:?}");
    })
}

fn hunk(start: i64, end: i64) -> w::TakeHunk {
    w::TakeHunk {
        path: "b.txt".into(),
        theirs_start: start,
        theirs_end: end,
    }
}

/// A take puts a whole hunk of the other branch in this one as the user's take; part of a hunk is refused, and a file whose
/// disk differs from its stream is never overwritten.
#[test]
fn take_puts_whole_hunks_across_and_never_over_a_changed_disk() {
    run(async {
        let f = fx().await;
        f.two().await;
        let root = f.main.clone();
        let before = f
            .on(|b, st| {
                let s = st.trunk(&crate::streams::repo_branch_in(st, "main"))?;
                st.list_len(b, s)
            })
            .await;
        let r = root.clone();
        let part = f
            .svc
            .call(move |b, st| take(b, st, &r, "fork", "main", &[hunk(4, 9)], "take:fork"))
            .await
            .unwrap();
        let part = part.err().expect("part of a hunk is refused");
        assert!(!part.to_string().contains("stale"), "{part}");
        // the disk does not hold what the stream holds: stale, nothing taken
        eitri::fs::write_async(root.join("b.txt"), "mine\n")
            .await
            .unwrap();
        let r = root.clone();
        let stale = f
            .svc
            .call(move |b, st| take(b, st, &r, "fork", "main", &[hunk(4, 10)], "take:fork"))
            .await
            .unwrap();
        let stale = stale.err().expect("a changed disk is refused");
        assert!(stale.to_string().contains("stale"), "{stale}");
        let same = f
            .on(|b, st| {
                let s = st.trunk(&crate::streams::repo_branch_in(st, "main"))?;
                st.list_len(b, s)
            })
            .await;
        assert_eq!(same, before, "a refused take wrote nothing");
        eitri::fs::write_async(root.join("b.txt"), "one\ntwo\n")
            .await
            .unwrap();
        let r = root.clone();
        let taken = f
            .on(move |b, st| take(b, st, &r, "fork", "main", &[hunk(4, 10)], "take:fork"))
            .await;
        assert_eq!(
            taken.files,
            [("b.txt".to_owned(), "one\nthree\n".to_owned())]
        );
        assert_eq!(usize::try_from(taken.op).unwrap(), before);
        let (text, takes) = f
            .on(|b, st| {
                let s = st.trunk(&crate::streams::repo_branch_in(st, "main"))?;
                let text = st.text(b, s, Path::new("b.txt"))?.unwrap_or_default();
                Ok((String::from_utf8_lossy(&text).into_owned(), st.takes(b, s)?))
            })
            .await;
        assert_eq!(text, "one\nthree\n");
        let last = takes.last().expect("the take");
        assert_eq!(last.index, before);
        assert_eq!(last.cause.step.as_deref(), Some("take:fork"));
    })
}

/// The row the intake writes when an editor's journal contradicts the store's text of a document.
fn mark(
    b: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    path: &str,
    root: &Path,
) -> villa::Result<()> {
    let doc = st.paths(b, s)?[Path::new(path)];
    st.take(
        b,
        s,
        &[],
        &Cause::default(),
        spor::TakeFrom::JournalChecked {
            root: root.to_path_buf(),
            doc,
            upto: skra::JournalPos::default(),
            bad: vec![skra::BadRecord {
                segment: 0,
                offset: 0,
                why: skra::BadWhy::Diverged,
            }],
        },
    )?;
    Ok(())
}

/// A file whose text the hub does not know is named, never left out without a word and never given: compare answers for
/// the other files, a take of them goes on, a take of that file is refused, and the files of the branch are written without
/// it.
#[test]
fn a_file_whose_text_is_not_known_is_named_by_the_branch_operations() {
    run(async {
        let f = fx().await;
        f.two().await;
        f.write(&f.main, "s1", "a.txt", "alpha\n", "3").await;
        let root = f.main.clone();
        f.on(move |b, st| {
            let s = st.trunk(&crate::streams::repo_branch_in(st, "main"))?;
            mark(b, st, s, "b.txt", &root)
        })
        .await;
        let c = f
            .on({
                let root = f.main.clone();
                move |b, st| compare(b, st, &root, "main", "fork")
            })
            .await;
        assert_eq!(c.unknown, ["b.txt"]);
        let files: Vec<&str> = c.files.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(files, ["a.txt"]);
        let to = f.fork.clone();
        let refused = f
            .svc
            .call(move |b, st| take(b, st, &to, "main", "fork", &[hunk(4, 8)], "take:main"))
            .await
            .unwrap()
            .err()
            .expect("the take needs that very file");
        assert!(refused.to_string().contains("b.txt"), "{refused}");
        let out = tempfile::tempdir().unwrap();
        let to = out.path().to_path_buf();
        let written = f
            .on(move |b, st| {
                let s = st.trunk(&crate::streams::repo_branch_in(st, "main"))?;
                bru::materialise(b, st, s, &to)
            })
            .await;
        assert_eq!(written.unknown, [PathBuf::from("b.txt")]);
        assert_eq!(written.files, 1);
    });
}

/// A save does not help where the hub keeps no history of the file: the refusal of a take says what does.
#[test]
fn a_take_of_a_saved_private_file_does_not_ask_for_a_save() {
    run(async {
        let f = fx().await;
        f.two().await;
        for unsaved in [false, true] {
            let (root, to) = (f.main.clone(), f.fork.clone());
            let refused = f
                .svc
                .call(move |b, st| {
                    let s = st.trunk(&crate::streams::repo_branch_in(st, "main"))?;
                    let doc = st.paths(b, s)?[Path::new("b.txt")];
                    let row = spor::JournalBase {
                        segment: 0,
                        offset: 0,
                        hash: [0; 32],
                        stream: s,
                        stream_doc: doc,
                        anchor: None,
                        why: Some(spor::WITHHELD.to_owned()),
                        unsaved,
                        rel: Some(PathBuf::from("b.txt")),
                        replaces: None,
                    };
                    st.put_journal_base(&root, doc, &row)?;
                    take(b, st, &to, "main", "fork", &[hunk(4, 8)], "take:main")
                })
                .await
                .unwrap()
                .err()
                .expect("the hub does not have the text")
                .to_string();
            assert_eq!(refused.contains("Copy the lines"), !unsaved, "{refused}");
            assert_eq!(refused.contains("Save it"), unsaved, "{refused}");
        }
    });
}

/// A saved private file has all of its text on the disk: a new branch starts without it. While some of the typing is in
/// no file, no branch starts.
#[test]
fn a_fork_leaves_a_saved_private_file_out() {
    run(async {
        let f = fx().await;
        f.write(&f.main, "s1", "a.txt", "held\n", "1").await;
        f.write(&f.main, "s1", "b.txt", "one\n", "1").await;
        for unsaved in [false, true] {
            let root = f.main.clone();
            let got = f
                .svc
                .call(move |b, st| {
                    let main = crate::streams::repo_branch_in(st, "main");
                    let s = st.trunk(&main)?;
                    let doc = st.paths(b, s)?[Path::new("a.txt")];
                    let row = spor::JournalBase {
                        segment: 0,
                        offset: 0,
                        hash: [0; 32],
                        stream: s,
                        stream_doc: doc,
                        anchor: None,
                        why: Some(spor::WITHHELD.to_owned()),
                        unsaved,
                        rel: Some(PathBuf::from("a.txt")),
                        replaces: None,
                    };
                    st.put_journal_base(&root, doc, &row)?;
                    let new = spor::RepoBranch {
                        repo: main.repo.clone(),
                        name: format!("cut-{unsaved}"),
                    };
                    seed_fork(b, st, &main, "s1", 1, &new, Path::new("/no-tree"))
                })
                .await
                .unwrap();
            match unsaved {
                false => {
                    assert_eq!(got.ok(), Some(1), "b.txt alone");
                    let told = f.svc.call(|_b, st| st.effects()).await.unwrap().unwrap();
                    let told: Vec<String> = told
                        .into_iter()
                        .filter(|e| e.kind == "notice")
                        .map(|e| e.payload)
                        .collect();
                    assert!(
                        told.iter().any(|t| t.contains("a.txt")
                            && t.contains("keeps no copy")
                            && t.contains("does not have the file")),
                        "{told:?}"
                    );
                }
                true => {
                    let why = got.err().map(|e| e.to_string()).unwrap_or_default();
                    assert!(why.contains("does not know"), "{why}");
                }
            }
        }
    });
}

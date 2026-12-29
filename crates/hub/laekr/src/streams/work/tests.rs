//! The agent's edited files against a real store in a temporary folder: the session's writes through the port, then the
//! counts, the diffs and the files at a step that `work/files`, `work/hunks` and `work/file-at` answer.

use super::*;
use crate::streams::Service;
use crate::streams::edit::{By, whole_text_events};
use crate::streams::revert::user_writer;
use einherjar::history::{EditHistory, Landing};
use spor::{Cause, TakeFrom};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn run<F: std::future::Future>(f: F) -> F::Output {
    saman::Executor::new(2).unwrap().block_on(f)
}

struct Fx {
    _dir: tempfile::TempDir,
    root: PathBuf,
    svc: Arc<Service>,
    /// What the base commit holds.
    base: BTreeMap<String, String>,
}

fn cause(step: &str) -> Cause {
    Cause {
        session: Some("s1".into()),
        step: Some(step.into()),
        ..Cause::default()
    }
}

/// A checkout on `main` whose disk holds `files` (the base commit's files too), and the service over it.
async fn fx(files: &[(&str, &str)]) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("work");
    eitri::fs::create_dir_all_async(&root).await.unwrap();
    for (p, t) in files {
        let f = root.join(p);
        eitri::fs::create_dir_all_async(f.parent().unwrap())
            .await
            .unwrap();
        eitri::fs::write_async(f, t).await.unwrap();
    }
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
    Fx {
        _dir: dir,
        root,
        svc,
        base: files
            .iter()
            .map(|(p, t)| ((*p).to_owned(), (*t).to_owned()))
            .collect(),
    }
}

impl Fx {
    /// The agent `s1` writes `rel` at step `step`: the file on disk and the take, as the handler serves it.
    /// One blocking hop: the port blocks (the store's thread answers it).
    async fn write(&self, rel: &str, text: &str, step: &str) {
        let (svc, root) = (self.svc.clone(), self.root.clone());
        let (rel, text, step) = (rel.to_owned(), text.to_owned(), step.to_owned());
        crate::clock::blocking(move |b| {
            let tree = crate::streams::Sessions::new(svc, Arc::new(|_| false))
                .of_tree(b, &root)
                .expect("a checkout the editor opened");
            let landed = Landing::landed();
            tree.on_agent_write(b, &rel, text.as_bytes(), "s1", cause(&step), &landed)
                .unwrap();
            let p = root.join(&rel);
            eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
            eitri::fs::write(b, p, text).unwrap();
        })
        .await
        .unwrap();
    }

    async fn on<T: Send + 'static>(
        &self,
        f: impl FnOnce(&saman::Blocking, &mut Store, &BTreeMap<String, String>) -> villa::Result<T>
        + Send
        + 'static,
    ) -> T {
        let base = self.base.clone();
        self.svc
            .call(move |b, st| f(b, st, &base))
            .await
            .unwrap()
            .unwrap()
    }
}

fn counts(v: Vec<Edit>) -> Vec<(String, u32, u32, bool)> {
    v.into_iter()
        .map(|c| (c.path, c.plus, c.minus, c.untracked))
        .collect()
}

/// The counts are what git's numstat says of the file against the base, a file that did not change is not listed, the diff
/// of one file is its hunks against the base, and a file at a step is the text after that step's take.
#[test]
fn work_files_and_hunks_read_the_agents_stream() {
    run(async {
        let f = fx(&[("a.txt", "one\ntwo\nthree\n"), ("same.txt", "x\n")]).await;
        f.write("a.txt", "one\n2\nthree\nfour\n", "1").await;
        f.write("a.txt", "one\n2\nthree\nfour\nfive\n", "2").await;
        let (edits, diff) = f
            .on(|b, st, base| {
                let in_base = |p: &str| base.contains_key(p);
                let main = crate::streams::repo_branch_in(st, "main");
                Ok((
                    own_edits(b, st, &main, "s1", &in_base)?,
                    own_diff(b, st, &main, "s1", "a.txt")?,
                ))
            })
            .await;
        assert_eq!(counts(edits), [("a.txt".to_string(), 3, 1, false)]);
        assert!(diff.starts_with("diff --git a/a.txt b/a.txt\n"), "{diff}");
        assert!(diff.contains("-two\n+2\n"), "{diff}");
        assert!(diff.contains("+five\n"), "{diff}");
        let at = |rel: &'static str, seq: u64| {
            f.on(move |b, st, base| {
                let from_base = || base.get(rel).map(|t| t.clone().into_bytes());
                let main = crate::streams::repo_branch_in(st, "main");
                file_at(b, st, &main, "s1", rel, seq, &from_base)
            })
        };
        assert_eq!(
            at("a.txt", 1).await,
            Some((b"one\n2\nthree\nfour\n".to_vec(), 1))
        );
        assert_eq!(at("a.txt", 1000).await.map(|a| a.1), Some(2));
        // a file nothing touched is the base's, at the newest step
        assert_eq!(at("same.txt", 5).await, Some((b"x\n".to_vec(), 2)));
        assert_eq!(at("none.txt", 5).await, None);
        // before the session's first take: the base's file, step 0
        assert_eq!(
            at("a.txt", 0).await,
            Some((b"one\ntwo\nthree\n".to_vec(), 0))
        );
    })
}

/// A tree shared with the user: their uncommitted change and their untracked file are never the session's edits, and a
/// file you both changed shows only the session's lines (yours stay context).
#[test]
fn a_shared_tree_lists_only_the_sessions_own_lines() {
    run(async {
        // yours before the session: the disk holds a changed line (the base commit has `one\ntwo\n`) and an untracked file
        let f = fx(&[("a.txt", "one\ntwo\nmine\n"), ("NOTES.txt", "new\n")]).await;
        let mut base = f.base.clone();
        base.insert("a.txt".into(), "one\ntwo\n".into());
        base.remove("NOTES.txt");
        let b2 = base.clone();
        f.write("a.txt", "one\ntwo\nmine\nagent\n", "1").await;
        let (edits, diff, notes) = f
            .svc
            .call(move |b, st| -> villa::Result<_> {
                let in_base = |p: &str| b2.contains_key(p);
                let main = crate::streams::repo_branch_in(st, "main");
                Ok((
                    own_edits(b, st, &main, "s1", &in_base)?,
                    own_diff(b, st, &main, "s1", "a.txt")?,
                    own_diff(b, st, &main, "s1", "NOTES.txt")?,
                ))
            })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(counts(edits), [("a.txt".to_string(), 1, 0, false)]);
        assert!(
            diff.contains("+agent\n") && diff.contains(" mine\n"),
            "{diff}"
        );
        assert!(!diff.contains("+mine"), "{diff}");
        assert!(notes.is_empty(), "{notes}");
    })
}

/// A file the agent made after the base is listed, marked new, and counted by its lines.
#[test]
fn untracked_counts_from_the_stream() {
    run(async {
        let f = fx(&[("a.txt", "one\n")]).await;
        f.write("sub/new.txt", "a\nb\nc\n", "1").await;
        let edits = f
            .on(|b, st, base| {
                let in_base = |p: &str| base.contains_key(p);
                let main = crate::streams::repo_branch_in(st, "main");
                own_edits(b, st, &main, "s1", &in_base)
            })
            .await;
        assert_eq!(counts(edits), [("sub/new.txt".to_string(), 3, 0, true)]);
    })
}

/// The branch against its base counts every writer's text: the session's line and the user's.
#[test]
fn the_branch_against_its_base_counts_whoever_wrote() {
    run(async {
        let f = fx(&[("a.txt", "one\ntwo\n")]).await;
        f.write("a.txt", "one\ntwo\nagent\n", "1").await;
        // the user types a line below it, as the hub writes for the user
        f.svc
            .call(|b, st| -> villa::Result<()> {
                let user = user_writer(st)?;
                let s = st.trunk(&crate::streams::repo_branch_in(st, "main"))?;
                let evs = whole_text_events(
                    b,
                    st,
                    s,
                    By(user, None),
                    Path::new("a.txt"),
                    Some("one\ntwo\nagent\nmine\n"),
                    None,
                )?;
                st.take(b, s, &evs, &Cause::default(), TakeFrom::Tool)?;
                Ok(())
            })
            .await
            .unwrap()
            .unwrap();
        let edits = f
            .on(|b, st, base| {
                let text = |p: &str| base.get(p).cloned();
                {
                    let main = crate::streams::repo_branch_in(st, "main");
                    branch_edits(b, st, &main, &text)
                }
            })
            .await;
        assert_eq!(counts(edits), [("a.txt".to_string(), 2, 0, false)]);
    })
}

/// Shared is text that is not the session's: the user's typing or another session's writes, never the disk's text before
/// the session's first write.
#[test]
fn shared_means_text_that_is_not_the_sessions() {
    run(async {
        let f = fx(&[("a.txt", "one\n")]).await;
        f.write("a.txt", "one\ntwo\n", "1").await;
        let own = f
            .on(|b, st, _| {
                let main = crate::streams::repo_branch_in(st, "main");
                shared(b, st, &main, "s1")
            })
            .await;
        assert!(!own, "the agent alone wrote there");
        f.svc
            .call(|b, st| -> villa::Result<()> {
                let user = user_writer(st)?;
                let s = st.trunk(&crate::streams::repo_branch_in(st, "main"))?;
                let evs = whole_text_events(
                    b,
                    st,
                    s,
                    By(user, None),
                    Path::new("a.txt"),
                    Some("one\ntwo\nmine\n"),
                    None,
                )?;
                st.take(b, s, &evs, &Cause::default(), TakeFrom::Tool)?;
                Ok(())
            })
            .await
            .unwrap()
            .unwrap();
        assert!(
            f.on(|b, st, _| {
                let main = crate::streams::repo_branch_in(st, "main");
                shared(b, st, &main, "s1")
            })
            .await
        );
        assert!(
            f.on(|b, st, _| {
                let main = crate::streams::repo_branch_in(st, "main");
                shared(b, st, &main, "s2")
            })
            .await
        );
    })
}

/// An editor's buffer of a file is the trunk's text with its version and who wrote each line: the user's typing is in the
/// text, the agent's lines are the agent's (a line the user typed on too is the user's), and a file the trunk lacks is none.
#[test]
fn a_buffer_is_the_trunks_text_and_authors() {
    use crate::project::LineRange;
    run(async {
        let f = fx(&[("a.txt", "one\ntwo\n")]).await;
        f.write("a.txt", "one\ntwo\nthree\n", "1").await;
        let first = f
            .on(|b, st, _| {
                let main = crate::streams::repo_branch_in(st, "main");
                buffer_of(b, st, &main, "a.txt")
            })
            .await
            .expect("the trunk holds a.txt");
        assert_eq!(first.text, "one\ntwo\nthree\n");
        assert!(first.version > 0, "the trunk took the agent's write");
        assert_eq!(
            first.by,
            [("agent:s1".to_string(), vec![LineRange { start: 3, end: 3 }])]
        );
        // the user types on line 1 (the editor's journal is taken into the trunk)
        f.svc
            .call(|b, st| -> villa::Result<()> {
                let user = user_writer(st)?;
                let s = st.trunk(&crate::streams::repo_branch_in(st, "main"))?;
                let evs = whole_text_events(
                    b,
                    st,
                    s,
                    By(user, None),
                    Path::new("a.txt"),
                    Some("one!\ntwo\nthree\n"),
                    None,
                )?;
                st.take(b, s, &evs, &Cause::default(), TakeFrom::Tool)?;
                Ok(())
            })
            .await
            .unwrap()
            .unwrap();
        let second = f
            .on(|b, st, _| {
                let main = crate::streams::repo_branch_in(st, "main");
                buffer_of(b, st, &main, "a.txt")
            })
            .await
            .expect("still there");
        assert_eq!(second.text, "one!\ntwo\nthree\n");
        assert!(second.version > first.version, "a take moves the version");
        let keys: Vec<&str> = second.by.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["agent:s1", "user"]);
        assert!(
            f.on(|b, st, _| {
                let main = crate::streams::repo_branch_in(st, "main");
                buffer_of(b, st, &main, "nothing.txt")
            })
            .await
            .is_none()
        );
    })
}

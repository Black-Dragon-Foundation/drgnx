//! The session overlays on a real streams service in a temporary folder: an edit goes into the fork and not to the disk, two
//! sessions have two overlays, a rebase applies the overlay on the disk's new text, a commit that the disk refuses keeps the
//! overlay, and the end of a session keeps its overlay. Nothing is a stand-in: the store and the files are real.
//!
//! test-pattern: real store (D). One service for each test; nothing sleeps.

use super::*;
use hefill::apply::Target;
use hefill::handle::Handle;
use spor::overlay::text_hash;
use std::path::Path;
use std::sync::Arc;

/// A door that lets every file through.
async fn allow(_: Vec<String>) -> Result<(), String> {
    Ok(())
}

const A: &str = "one\ntwo\nthree\nfour\nfive\n";

fn run<F: std::future::Future>(f: F) -> F::Output {
    saman::Executor::new(2).unwrap().block_on(f)
}

async fn service(dir: &Path) -> Service {
    let dir = dir.to_owned();
    crate::clock::blocking(move |b| {
        Service::open(
            b,
            &dir.join("streams"),
            straumr::Bus::new(straumr::Limits::default()),
        )
        .unwrap()
    })
    .await
    .unwrap()
}

/// A worktree folder with `a.rs` as A, and a seat of the session KEY in it.
async fn seat(svc: &Service, root: &Path, key: &str) -> Seat {
    svc.open_project(root, "main").await.unwrap();
    Seat {
        key: key.to_owned(),
        root: root.to_owned(),
        branch: "main".to_owned(),
        checkout: hefill::handle::Checkout::main(),
        made: Default::default(),
        token: None,
    }
}

async fn disk(root: &Path, rel: &str, text: &str) {
    let (p, t) = (root.join(rel), text.to_owned());
    crate::clock::blocking(move |b| {
        eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
        eitri::replace_file(b, &p, t.as_bytes()).unwrap();
    })
    .await
    .unwrap();
}

async fn on_disk(root: &Path, rel: &str) -> Option<String> {
    let p = root.join(rel);
    crate::clock::blocking(move |b| eitri::fs::read_to_string(b, p).ok())
        .await
        .unwrap()
}

fn line(path: &str, n: u32, new: &str) -> Change {
    Change {
        at: Target::Range {
            path: path.to_owned(),
            start: n,
            end: n,
        },
        new: new.to_owned(),
    }
}

/// The tests' grammars, loaded on a blocking thread (the test's own thread is a runtime's).
async fn set() -> Arc<ParserSet> {
    crate::clock::blocking(|b| Arc::new(muninn::parse_worker::test_set(b)))
        .await
        .unwrap()
}

/// The overlay takes no text of a secret or ignored file, nor of one that nobody can say of: the whole call is refused.
#[test]
fn an_edit_of_a_private_file_leaves_no_text_in_the_overlay() {
    use runstav::methods::files::Privacy;
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        svc.set_hooks(crate::streams::Hooks {
            private: Arc::new(|paths: Vec<PathBuf>| {
                let word = |at: &PathBuf| match at.file_name().and_then(|n| n.to_str()) {
                    Some("ignored.rs") => Privacy::Ignored,
                    Some("unasked.rs") => Privacy::NotKnown,
                    _ => Privacy::Normal,
                };
                Ok(paths.iter().map(word).collect())
            }),
            ..crate::streams::Hooks::default()
        });
        let root = d.path().join("w");
        for name in ["a.rs", "ignored.rs", "unasked.rs"] {
            disk(&root, name, A).await;
        }
        let s = seat(&svc, &root, "ext:claude:1-ab").await;
        for name in ["ignored.rs", "unasked.rs"] {
            let both = vec![line("a.rs", 1, "ONE\n"), line(name, 1, "ONE\n")];
            let refused = svc.overlay_edit(&s, both).await;
            assert!(
                matches!(&refused, Err(e) if e.message().contains(name)),
                "{refused:?}"
            );
        }
        assert_eq!(svc.overlay_files(&s).await.unwrap(), []);
    });
}

/// An edit is in the overlay's text, in the state's base, and not on the disk.
#[test]
fn an_edit_goes_into_the_fork_and_not_to_the_disk() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        disk(&root, "a.rs", A).await;
        let s = seat(&svc, &root, "ext:claude:1-ab").await;
        let out = svc
            .overlay_edit(&s, vec![line("a.rs", 2, "TWO\n")])
            .await
            .unwrap();
        assert_eq!(out.len(), 1);
        assert!(matches!(out[0], Outcome::In { .. }), "{out:?}");
        let files = svc.overlay_files(&s).await.unwrap();
        assert_eq!(
            files,
            [Changed {
                path: "a.rs".into(),
                before: Some(A.to_owned()),
                after: Some("one\nTWO\nthree\nfour\nfive\n".to_owned()),
            }]
        );
        assert_eq!(on_disk(&root, "a.rs").await.as_deref(), Some(A));
        match svc.overlay_state(&s).await.unwrap() {
            OverlayState::Open { changes, base, .. } => {
                assert_eq!(changes, 1);
                assert_eq!(base.get("a.rs"), Some(&text_hash(A)));
            }
            other => panic!("not open: {other:?}"),
        }
    });
}

/// Two sessions in one worktree have two overlays: what one changed, the other does not read.
#[test]
fn a_second_session_has_its_own_overlay_of_the_same_file() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        disk(&root, "a.rs", A).await;
        let mine = seat(&svc, &root, "ext:claude:1-ab").await;
        let theirs = seat(&svc, &root, "ext:claude:2-cd").await;
        svc.overlay_edit(&mine, vec![line("a.rs", 1, "ONE\n")])
            .await
            .unwrap();
        assert_eq!(svc.overlay_files(&mine).await.unwrap().len(), 1);
        assert_eq!(svc.overlay_files(&theirs).await.unwrap(), []);
        svc.overlay_edit(&theirs, vec![line("a.rs", 5, "FIVE\n")])
            .await
            .unwrap();
        let t = svc.overlay_files(&theirs).await.unwrap();
        assert_eq!(
            t[0].after.as_deref(),
            Some("one\ntwo\nthree\nfour\nFIVE\n"),
            "the other session's line is not in this overlay"
        );
    });
}

/// The user saved line 5 while the overlay changed line 1: a rebase gives both. A file whose changes meet the user's on one
/// line is refused, and its overlay text stays.
#[test]
fn rebase_applies_the_overlay_on_the_new_disk_text() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        disk(&root, "a.rs", A).await;
        disk(&root, "b.rs", A).await;
        let s = seat(&svc, &root, "ext:claude:1-ab").await;
        svc.overlay_edit(&s, vec![line("a.rs", 1, "ONE\n"), line("b.rs", 1, "ONE\n")])
            .await
            .unwrap();
        let user_a = "one\ntwo\nthree\nfour\nFIVE\n";
        let user_b = "UNO\ntwo\nthree\nfour\nfive\n";
        disk(&root, "a.rs", user_a).await;
        disk(&root, "b.rs", user_b).await;
        let r = svc.overlay_rebase(&s).await.unwrap();
        assert_eq!(r.conflicts, ["b.rs"]);
        let files = svc.overlay_files(&s).await.unwrap();
        let of = |p: &str| files.iter().find(|c| c.path == p).unwrap().clone();
        assert_eq!(of("a.rs").before.as_deref(), Some(user_a));
        assert_eq!(
            of("a.rs").after.as_deref(),
            Some("ONE\ntwo\nthree\nfour\nFIVE\n")
        );
        assert_eq!(
            of("b.rs").after.as_deref(),
            Some("ONE\ntwo\nthree\nfour\nfive\n"),
            "a refused file keeps its overlay text"
        );
        match svc.overlay_state(&s).await.unwrap() {
            OverlayState::Diverged { files, .. } => assert_eq!(files, ["b.rs"]),
            other => panic!("a conflict leaves the overlay diverged: {other:?}"),
        }
    });
}

/// The whole path of a change: edit, check, the user's save, a refused commit that keeps the overlay and diverges it, a
/// rebase, a new check, and the commit that writes the files and ends the overlay.
#[test]
fn a_commit_that_the_disk_refuses_keeps_the_overlay_and_a_rebase_lets_it_through() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        disk(&root, "a.rs", "fn a() {}\n\nfn b() {}\n").await;
        let s = seat(&svc, &root, "ext:claude:1-ab").await;
        svc.overlay_edit(&s, vec![line("a.rs", 1, "fn a2() {}\n")])
            .await
            .unwrap();
        let v = svc
            .overlay_check(
                &s,
                set().await,
                Commands::default(),
                Default::default(),
                None,
            )
            .await
            .unwrap();
        assert!(!v.token.is_empty());
        assert!(matches!(
            svc.overlay_state(&s).await.unwrap(),
            OverlayState::Checked { .. }
        ));
        // the user saves the file between check and commit
        disk(&root, "a.rs", "fn a() {}\n\nfn b_by_the_user() {}\n").await;
        let refused = svc
            .overlay_commit(
                &s,
                v.token.clone(),
                None,
                answered(Default::default()),
                allow,
            )
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(
            refused,
            Refusal::DiskDiffers {
                files: vec!["a.rs".to_owned()]
            }
        );
        assert_eq!(
            on_disk(&root, "a.rs").await.as_deref(),
            Some("fn a() {}\n\nfn b_by_the_user() {}\n")
        );
        assert!(matches!(
            svc.overlay_state(&s).await.unwrap(),
            OverlayState::Diverged { .. }
        ));
        assert_eq!(svc.overlay_files(&s).await.unwrap().len(), 1, "kept");
        // rebase, check again, commit
        assert!(svc.overlay_rebase(&s).await.unwrap().conflicts.is_empty());
        let v = svc
            .overlay_check(
                &s,
                set().await,
                Commands::default(),
                Default::default(),
                None,
            )
            .await
            .unwrap();
        let done = svc
            .overlay_commit(&s, v.token, None, answered(Default::default()), allow)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(done.files, ["a.rs"]);
        assert_eq!(done.git, GitDone::NotAsked);
        assert_eq!(
            on_disk(&root, "a.rs").await.as_deref(),
            Some("fn a2() {}\n\nfn b_by_the_user() {}\n")
        );
        // the overlay is over: the key has none now (its row keeps `Ended { Committed }`, which no lookup of a live one finds)
        assert_eq!(svc.overlay_state(&s).await.unwrap(), OverlayState::Empty);
        assert!(svc.overlay_files(&s).await.unwrap().is_empty());
    });
}

/// A git commit that fails after the write: the files are on the disk, the answer names them and says that they are not
/// committed (a typed reason, not a free text), and the overlay is over. The folder is no git repository, so git refuses.
#[test]
fn a_git_commit_that_fails_after_the_write_names_the_files_as_not_committed() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        disk(&root, "a.rs", "fn a() {}\n").await;
        let s = seat(&svc, &root, "ext:claude:1-ab").await;
        svc.overlay_edit(&s, vec![line("a.rs", 1, "fn a2() {}\n")])
            .await
            .unwrap();
        let v = svc
            .overlay_check(
                &s,
                set().await,
                Commands::default(),
                Default::default(),
                None,
            )
            .await
            .unwrap();
        let refused = svc
            .overlay_commit(
                &s,
                v.token,
                Some(("message".to_owned(), plain_login(d.path()).await)),
                answered(Default::default()),
                allow,
            )
            .await
            .unwrap()
            .unwrap_err();
        match &refused {
            Refusal::GitFailed { files, why } => {
                assert_eq!(files, &["a.rs".to_owned()]);
                assert!(!why.is_empty());
            }
            other => panic!("not a git failure: {other:?}"),
        }
        assert!(
            refused.to_string().contains("not committed (a.rs)"),
            "{refused}"
        );
        assert_eq!(
            on_disk(&root, "a.rs").await.as_deref(),
            Some("fn a2() {}\n")
        );
        // the overlay is over: the key has none now
        assert_eq!(svc.overlay_state(&s).await.unwrap(), OverlayState::Empty);
    });
}

/// A session that ends with an open overlay is named with its files, and the overlay stays as it was; a session with no
/// overlay is named nowhere.
#[test]
fn a_session_that_ends_with_an_open_overlay_names_it_and_keeps_it() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        disk(&root, "a.rs", A).await;
        let s = seat(&svc, &root, "ext:claude:1-ab").await;
        svc.overlay_edit(&s, vec![line("a.rs", 3, "THREE\n")])
            .await
            .unwrap();
        assert_eq!(
            svc.overlay_session_gone("ext:claude:2-cd").await.unwrap(),
            []
        );
        let left = svc.overlay_session_gone("ext:claude:1-ab").await.unwrap();
        assert_eq!(
            left,
            [Left {
                key: "ext:claude:1-ab".to_owned(),
                root: root.clone(),
                files: vec!["a.rs".to_owned()],
            }]
        );
        assert!(matches!(
            svc.overlay_state(&s).await.unwrap(),
            OverlayState::Open { .. }
        ));
        let files = svc.overlay_files(&s).await.unwrap();
        assert_eq!(
            files[0].after.as_deref(),
            Some("one\ntwo\nTHREE\nfour\nfive\n")
        );
    });
}

/// A handle has the hash of the text that the session reads: an edit in the overlay takes it, and refuses the handle of the
/// disk's lines.
#[test]
fn a_handle_given_for_an_overlay_file_is_accepted_by_an_edit_in_that_overlay() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        disk(&root, "a.rs", A).await;
        let s = seat(&svc, &root, "ext:claude:1-ab").await;
        // the overlay's lines 2 and 3 are not the disk's
        svc.overlay_edit(&s, vec![line("a.rs", 2, "TWO\nTWO-B\n")])
            .await
            .unwrap();
        let o = svc.overlay_texts(&s.key, &root).await.unwrap();
        let ranges = vec![("a.rs".to_owned(), 2, 3)];
        let given = muninn::workbench::hashes_of(&root, &o, ranges.clone()).await;
        let from_disk = muninn::workbench::hashes_of(&root, &[], ranges).await;
        let at = |hash: &String| Handle {
            path: "a.rs".to_owned(),
            symbol: None,
            start: 2,
            end: 3,
            hash: hash.clone(),
        };
        let key = ("a.rs".to_owned(), 2, 3);
        assert_ne!(given[&key], from_disk[&key]);
        let stale = Change {
            at: Target::Handle(at(&from_disk[&key])),
            new: "X\n".to_owned(),
        };
        let out = svc.overlay_edit(&s, vec![stale]).await.unwrap();
        assert!(matches!(out[0], Outcome::Refused { .. }), "{out:?}");
        let fresh = Change {
            at: Target::Handle(at(&given[&key])),
            new: "X\n".to_owned(),
        };
        let out = svc.overlay_edit(&s, vec![fresh]).await.unwrap();
        assert!(matches!(out[0], Outcome::In { .. }), "{out:?}");
    });
}

/// `check` names a changed file of which the editor has unsaved text, and `commit` writes nothing and keeps the overlay.
#[test]
fn unsaved_text_is_named_by_check_and_stops_commit_with_the_overlay_kept() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        disk(&root, "a.rs", A).await;
        let s = seat(&svc, &root, "ext:claude:1-ab").await;
        svc.overlay_edit(&s, vec![line("a.rs", 2, "TWO\n")])
            .await
            .unwrap();
        let typed = muninn::host::EditorTexts {
            texts: vec![("a.rs".to_owned(), Arc::from(&b"typed\n"[..]))],
            unplaced: Vec::new(),
            unknown: Vec::new(),
        };
        let v = svc
            .overlay_check(&s, set().await, Commands::default(), typed.clone(), None)
            .await
            .unwrap();
        assert_eq!(v.unsaved, ["a.rs"]);
        let out = svc
            .overlay_commit(&s, v.token, None, answered(typed), allow)
            .await
            .unwrap();
        assert!(matches!(out, Err(Refusal::Unsaved { .. })), "{out:?}");
        assert_eq!(on_disk(&root, "a.rs").await.as_deref(), Some(A));
        assert_eq!(svc.overlay_files(&s).await.unwrap().len(), 1);
    });
}

/// A read of the editor's texts that does not end holds `change` and `tx` no longer than the limit of a search, and then
/// the call fails: it never goes on as if the editor had nothing.
#[test]
fn a_call_that_writes_waits_for_the_editors_texts_no_longer_than_a_query() {
    crate::clock::on_virtual(async {
        let asked = crate::clock::spawn("test:editor", async {
            serve::unsaved_within(std::future::pending()).await.is_err()
        });
        let limit = muninn::host::EDITOR_WAIT;
        crate::clock::advance(limit - std::time::Duration::from_millis(1)).await;
        assert!(!asked.is_finished(), "the limit is not over");
        crate::clock::advance(std::time::Duration::from_millis(1)).await;
        assert!(asked.is_finished(), "the limit is over");
        assert!(asked.await.unwrap(), "an error");
    });
}

/// While a commit writes, a change of the same session is refused and says why; a hub that starts again finds the overlay
/// open, so a new check reads the disk.
#[test]
fn a_change_during_a_commit_is_refused_and_a_restart_opens_the_overlay() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        disk(&root, "a.rs", A).await;
        let s = seat(&svc, &root, "ext:claude:1-ab").await;
        svc.overlay_edit(&s, vec![line("a.rs", 2, "TWO\n")])
            .await
            .unwrap();
        let v = svc
            .overlay_check(
                &s,
                set().await,
                check::Commands::default(),
                Default::default(),
                None,
            )
            .await
            .unwrap();
        let (at, token) = (s.clone(), v.token.clone());
        svc.call(move |_, st| {
            let stream = find(st, &at)?.expect("the overlay");
            st.overlay_event(stream, &OverlayEvent::CommitStarted { token })
        })
        .await
        .unwrap()
        .unwrap();
        let e = svc
            .overlay_edit(&s, vec![line("a.rs", 3, "THREE\n")])
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("a commit of this overlay is running"), "{e}");
        let again = svc
            .overlay_commit(&s, v.token, None, answered(Default::default()), allow)
            .await
            .unwrap();
        assert_eq!(again, Err(Refusal::Running));
        for only in [None, Some(vec!["a.rs".to_owned()])] {
            let e = svc.overlay_discard(&s, only).await.unwrap_err().to_string();
            assert!(e.contains("a commit of this overlay is running"), "{e}");
        }
        crate::clock::blocking(move |b| svc.stop(b)).await.unwrap();
        let svc = service(d.path()).await;
        assert_eq!(svc.overlay_state(&s).await.unwrap().word(), "open");
    })
}

async fn check_of(svc: &Service, s: &Seat, paths: &[&str]) -> Verdict {
    let only = paths.iter().map(|p| (*p).to_owned()).collect();
    svc.overlay_check(
        s,
        set().await,
        Commands::default(),
        Default::default(),
        Some(only),
    )
    .await
    .unwrap()
}

async fn commit_of(svc: &Service, s: &Seat, token: &str) -> Result<Committed, Refusal> {
    svc.overlay_commit(
        s,
        token.to_owned(),
        None,
        answered(Default::default()),
        allow,
    )
    .await
    .unwrap()
}

async fn held(svc: &Service, s: &Seat) -> Vec<String> {
    let files = svc.overlay_files(s).await.unwrap();
    files.into_iter().map(|c| c.path).collect()
}

/// A seat with `a.rs` and `b.rs` as A on the disk and line 1 of each changed in the overlay.
async fn two_changed(svc: &Service, root: &Path) -> Seat {
    disk(root, "a.rs", A).await;
    disk(root, "b.rs", A).await;
    let s = seat(svc, root, "ext:claude:1-ab").await;
    svc.overlay_edit(&s, vec![line("a.rs", 1, "ONE\n"), line("b.rs", 1, "ONE\n")])
        .await
        .unwrap();
    s
}

const CHANGED: &str = "ONE\ntwo\nthree\nfour\nfive\n";

/// A token writes the files of its check and no other; a change of another file does not make it stale, a change of one
/// of its files does.
#[test]
fn a_token_of_some_files_writes_only_them_and_another_files_change_keeps_it() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        let s = two_changed(&svc, &root).await;
        let v = check_of(&svc, &s, &["a.rs"]).await;
        svc.overlay_edit(&s, vec![line("b.rs", 2, "TWO\n")])
            .await
            .unwrap();
        let done = commit_of(&svc, &s, &v.token).await.unwrap();
        assert_eq!(done.files, ["a.rs"]);
        assert_eq!(on_disk(&root, "a.rs").await.as_deref(), Some(CHANGED));
        assert_eq!(on_disk(&root, "b.rs").await.as_deref(), Some(A));
        assert_eq!(held(&svc, &s).await, ["b.rs"]);
        // the second part, from its own check
        let v = check_of(&svc, &s, &["b.rs"]).await;
        svc.overlay_edit(&s, vec![line("b.rs", 3, "THREE\n")])
            .await
            .unwrap();
        assert_eq!(
            commit_of(&svc, &s, &v.token).await,
            Err(Refusal::StaleToken)
        );
        let v = check_of(&svc, &s, &["b.rs"]).await;
        assert_eq!(commit_of(&svc, &s, &v.token).await.unwrap().files, ["b.rs"]);
        assert_eq!(svc.overlay_state(&s).await.unwrap(), OverlayState::Empty);
    });
}

#[test]
fn a_disk_change_under_one_file_does_not_stop_the_commit_of_another() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        let s = two_changed(&svc, &root).await;
        let a = check_of(&svc, &s, &["a.rs"]).await;
        disk(&root, "a.rs", "by the user\n").await;
        assert!(matches!(
            commit_of(&svc, &s, &a.token).await,
            Err(Refusal::DiskDiffers { .. })
        ));
        let b = check_of(&svc, &s, &["b.rs"]).await;
        assert_eq!(commit_of(&svc, &s, &b.token).await.unwrap().files, ["b.rs"]);
        assert_eq!(svc.overlay_state(&s).await.unwrap().word(), "diverged");
        assert_eq!(held(&svc, &s).await, ["a.rs"]);
    });
}

#[test]
fn a_commit_of_a_part_that_writes_nothing_leaves_the_overlay_open() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        let s = two_changed(&svc, &root).await;
        let v = check_of(&svc, &s, &["a.rs"]).await;
        let typed = muninn::host::EditorTexts {
            texts: vec![("a.rs".to_owned(), Arc::from(&b"typed\n"[..]))],
            unplaced: Vec::new(),
            unknown: Vec::new(),
        };
        let out = svc
            .overlay_commit(&s, v.token, None, answered(typed), allow)
            .await
            .unwrap();
        assert!(matches!(out, Err(Refusal::Unsaved { .. })), "{out:?}");
        assert_eq!(svc.overlay_state(&s).await.unwrap().word(), "open");
        assert_eq!(held(&svc, &s).await, ["a.rs", "b.rs"]);
    });
}

/// The check of a part judges the disk with those files only: a call of a function that another file of the overlay
/// adds is not defined after this commit.
#[test]
fn a_check_of_a_part_does_not_see_the_other_files_of_the_overlay() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        disk(&root, "a.rs", "fn run() {\n}\n").await;
        disk(&root, "b.rs", "fn other() {}\n").await;
        let s = seat(&svc, &root, "ext:claude:1-ab").await;
        svc.overlay_edit(
            &s,
            vec![
                line("a.rs", 2, "    helper();\n}\n"),
                line("b.rs", 1, "fn helper() {}\n"),
            ],
        )
        .await
        .unwrap();
        let both = check_of(&svc, &s, &["a.rs", "b.rs"]).await;
        assert_eq!(both.problems, [], "{both:?}");
        let one = check_of(&svc, &s, &["a.rs"]).await;
        assert_eq!(
            one.problems,
            [check::Problem::Unresolved {
                path: "a.rs".into(),
                line: 2,
                name: "helper".into(),
            }],
            "{one:?}"
        );
    });
}

#[test]
fn a_path_the_overlay_does_not_hold_is_refused_and_a_discard_of_a_part_keeps_the_rest() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        let s = two_changed(&svc, &root).await;
        let names = |of: &[&str]| Some(of.iter().map(|p| (*p).to_owned()).collect::<Vec<_>>());
        let e = svc
            .overlay_check(
                &s,
                set().await,
                Commands::default(),
                Default::default(),
                names(&["a.rs", "nope.rs"]),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("does not hold nope.rs"), "{e}");
        let e = svc
            .overlay_discard(&s, names(&["nope.rs"]))
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("does not hold nope.rs"), "{e}");
        assert_eq!(held(&svc, &s).await, ["a.rs", "b.rs"]);
        assert_eq!(
            svc.overlay_discard(&s, names(&["a.rs"])).await.unwrap(),
            ["a.rs"]
        );
        assert_eq!(held(&svc, &s).await, ["b.rs"]);
        assert_eq!(svc.overlay_discard(&s, None).await.unwrap(), ["b.rs"]);
        assert_eq!(svc.overlay_state(&s).await.unwrap(), OverlayState::Empty);
    });
}

/// The job pack and the project's presets hold the commands that the runners run: a commit that makes or changes one, or
/// that names one through a link, needs the `code.ci-config` answer. A removal and a move are the same paths.
#[test]
fn a_commit_of_the_job_pack_needs_the_card_however_it_was_written() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        disk(&root, "a.rs", A).await;
        disk(&root, ".drgnx/presets/mine.toml", A).await;
        let made = Change {
            at: Target::NewFile {
                path: ".drgnx/jobs.toml".to_owned(),
            },
            new: "jobs = 1\n".to_owned(),
        };
        let cases = [
            (made, true),
            (line(".drgnx/presets/mine.toml", 1, "ONE\n"), true),
            (line("a.rs", 1, "ONE\n"), false),
        ];
        for (i, (change, want)) in cases.into_iter().enumerate() {
            let s = seat(&svc, &root, &format!("ext:claude:{i}-ab")).await;
            svc.overlay_edit(&s, vec![change]).await.unwrap();
            let files: Vec<String> = svc
                .overlay_files(&s)
                .await
                .unwrap()
                .into_iter()
                .map(|c| c.path)
                .collect();
            assert_eq!(files.len(), 1);
            assert_eq!(needs_card(&root, files.clone()).await, want, "{files:?}");
        }
        disk(&root, ".cargo/config.toml", A).await;
        disk(&root, "rust-toolchain.toml", A).await;
        let at = root.clone();
        crate::clock::blocking(move |b| {
            eitri::fs::symlink(b, ".drgnx/jobs.toml", at.join("alias")).unwrap();
            eitri::fs::symlink(b, ".drgnx", at.join("folder")).unwrap();
            eitri::fs::symlink(b, ".cargo/config.toml", at.join("cfg")).unwrap();
            eitri::fs::symlink(b, ".cargo", at.join("linked")).unwrap();
            eitri::fs::symlink(b, "rust-toolchain.toml", at.join("tc")).unwrap();
            eitri::replace_file(b, &at.join(".drgnx/jobs.toml"), b"jobs = 1\n").unwrap();
        })
        .await
        .unwrap();
        for p in [
            "alias",
            "folder/jobs.toml",
            ".drgnx/jobs.toml",
            ".cargo/config.toml",
            "cfg",
            "linked/config.toml",
            "rust-toolchain.toml",
            "sub/rust-toolchain",
            "tc",
        ] {
            assert!(needs_card(&root, vec![p.to_owned()]).await, "{p}");
        }
    });
}

async fn needs_card(root: &Path, files: Vec<String>) -> bool {
    let root = root.to_owned();
    crate::clock::blocking(move |b| super::door::ci_config(b, &root, &files))
        .await
        .unwrap()
}

mod paths;
mod places;
mod review;
mod states;
mod write_now;

/// A shell environment with no login shell to read: git runs with the test's own environment.
fn no_login() -> stofn::shell_env::ShellEnv {
    let shell = stofn::shell_env::ShellEnv::default();
    shell.replace(vec![("SHELL".to_owned(), "/nonexistent/sh".to_owned())]);
    shell
}

/// The unsaved texts of the editor, as the hub answers for them.
fn answered(
    texts: muninn::host::EditorTexts,
) -> std::future::Ready<villa::Result<muninn::host::EditorTexts>> {
    std::future::ready(Ok(texts))
}

/// A shell environment whose login shell is read and adds nothing: a script in DIR.
async fn plain_login(dir: &Path) -> stofn::shell_env::ShellEnv {
    login(dir, "exec /bin/sh -c \"$4\"").await
}

/// A shell environment whose `$SHELL` is a script of the lines BODY, in DIR.
async fn login(dir: &Path, body: &str) -> stofn::shell_env::ShellEnv {
    let body = format!("#!/bin/sh\n{body}\n");
    let at = dir.join("login-shell");
    let (script, path) = (at.clone(), at.to_string_lossy().into_owned());
    crate::clock::blocking(move |b| {
        use std::io::Write as _;
        let mut f = eitri::create_exclusive(b, &script, 0o755).unwrap();
        f.write_all(body.as_bytes()).unwrap();
    })
    .await
    .unwrap();
    let shell = stofn::shell_env::ShellEnv::default();
    shell.replace(vec![("SHELL".to_owned(), path)]);
    shell
}

/// A git commit needs the user's environment: when the login shell cannot be read, nothing is written at all.
#[test]
fn a_commit_with_a_message_writes_nothing_when_the_login_shell_is_not_read() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        disk(&root, "a.rs", "fn a() {}\n").await;
        let s = seat(&svc, &root, "ext:claude:1-ab").await;
        svc.overlay_edit(&s, vec![line("a.rs", 1, "fn a2() {}\n")])
            .await
            .unwrap();
        let v = svc
            .overlay_check(
                &s,
                set().await,
                Commands::default(),
                Default::default(),
                None,
            )
            .await
            .unwrap();
        let message = Some(("message".to_owned(), no_login()));
        let refused = svc
            .overlay_commit(&s, v.token, message, answered(Default::default()), allow)
            .await
            .unwrap()
            .unwrap_err();
        match &refused {
            Refusal::Denied(why) => assert!(why.contains("login shell"), "{why}"),
            other => panic!("not refused before the write: {other:?}"),
        }
        assert_eq!(on_disk(&root, "a.rs").await.as_deref(), Some("fn a() {}\n"));
        assert_eq!(svc.overlay_files(&s).await.unwrap().len(), 1);
    });
}

/// The editor's text is asked for after the login shell is read: what the user typed meanwhile stops the write.
#[test]
fn a_text_typed_while_the_shell_is_read_stops_the_write() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        disk(&root, "a.rs", A).await;
        let s = seat(&svc, &root, "ext:claude:1-ab").await;
        svc.overlay_edit(&s, vec![line("a.rs", 2, "TWO\n")])
            .await
            .unwrap();
        let v = svc
            .overlay_check(
                &s,
                set().await,
                Commands::default(),
                Default::default(),
                None,
            )
            .await
            .unwrap();
        let read = format!("pwd >'{}'", d.path().join("read").display());
        let body = format!("{read}\nexec /bin/sh -c \"$4\"");
        let message = Some(("message".to_owned(), login(d.path(), &body).await));
        let dir = d.path().to_owned();
        let typed = async move {
            let after_the_read = on_disk(&dir, "read").await.is_some();
            let texts = after_the_read.then(|| ("a.rs".to_owned(), Arc::from(&b"typed\n"[..])));
            Ok(muninn::host::EditorTexts {
                texts: texts.into_iter().collect(),
                unplaced: Vec::new(),
                unknown: Vec::new(),
            })
        };
        let out = svc
            .overlay_commit(&s, v.token, message, typed, allow)
            .await
            .unwrap();
        assert!(matches!(out, Err(Refusal::Unsaved { .. })), "{out:?}");
        assert_eq!(on_disk(&root, "a.rs").await.as_deref(), Some(A));
        // the shell was asked in the repository: a folder can have variables of its own
        let folder = on_disk(d.path(), "read").await.unwrap();
        assert_eq!(Path::new(folder.trim_end()), root);
    });
}

/// A shell that ends without saying its variables cannot be asked: the commit is made with the hub's own, and the
/// answer says so.
#[test]
fn a_shell_that_cannot_be_asked_commits_and_says_so() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        disk(&root, "a.rs", "fn a() {}\n").await;
        let at = root.clone();
        crate::clock::blocking(move |b| {
            for args in [
                &["init", "-q"][..],
                &["config", "user.name", "t"],
                &["config", "user.email", "t@example.invalid"],
                &["config", "commit.gpgsign", "false"],
            ] {
                let st = stofn::proc::Command::new("git")
                    .arg("-C")
                    .arg(&at)
                    .args(args)
                    .status(b)
                    .unwrap();
                assert!(st.success(), "git {args:?}");
            }
        })
        .await
        .unwrap();
        let s = seat(&svc, &root, "ext:claude:1-ab").await;
        svc.overlay_edit(&s, vec![line("a.rs", 1, "fn a2() {}\n")])
            .await
            .unwrap();
        let v = svc
            .overlay_check(
                &s,
                set().await,
                Commands::default(),
                Default::default(),
                None,
            )
            .await
            .unwrap();
        let message = Some(("message".to_owned(), login(d.path(), "exit 0").await));
        let done = svc
            .overlay_commit(&s, v.token, message, answered(Default::default()), allow)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(done.git, GitDone::Made(_)), "{done:?}");
        let notice = done.notice.unwrap_or_default();
        assert!(notice.contains("login shell"), "{notice}");
    });
}

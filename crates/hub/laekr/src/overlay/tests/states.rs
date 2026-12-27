//! What each call answers in each state of an overlay: no refusal is an internal sentence, and `check` names the files
//! that the disk changed, with the next step, before it gives a token.
//!
//! test-pattern: real store (D). One service for each world; nothing sleeps.

use super::*;
use runstav::methods::workbench::OP_ARGS;

/// The two files of [`two_changed`] as the user saves them: a change that meets the overlay's (line 1), and one that
/// does not (line 5).
const MEETS: &str = "USER\ntwo\nthree\nfour\nfive\n";
const APART: &str = "one\ntwo\nthree\nfour\nUSER\n";

async fn try_check(svc: &Service, s: &Seat, only: Option<&[&str]>) -> Result<String, String> {
    let only = only.map(|o| o.iter().map(|p| (*p).to_owned()).collect());
    svc.overlay_check(
        s,
        set().await,
        Commands::default(),
        Default::default(),
        only,
    )
    .await
    .map(|v| v.token)
    .map_err(|e| e.to_string())
}

/// A check of a file that the disk changed gives no token: it names the file and the step that goes on. The other files
/// are checked and committed with `paths`.
#[test]
fn check_names_the_files_that_the_disk_changed_and_the_next_step() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        let s = two_changed(&svc, &root).await;
        disk(&root, "a.rs", APART).await;
        let e = try_check(&svc, &s, None).await.unwrap_err();
        for word in ["a.rs", "`tx rebase`", "[\"b.rs\"]"] {
            assert!(e.contains(word), "{word}: {e}");
        }
        let token = try_check(&svc, &s, Some(&["b.rs"])).await.unwrap();
        assert_eq!(commit_of(&svc, &s, &token).await.unwrap().files, ["b.rs"]);
        assert!(svc.overlay_rebase(&s).await.unwrap().conflicts.is_empty());
        let token = try_check(&svc, &s, None).await.unwrap();
        assert_eq!(commit_of(&svc, &s, &token).await.unwrap().files, ["a.rs"]);
    });
}

/// A change of the disk on the same lines: before and after the rebase the check names the file and says to discard it
/// and make the change again; the file with no conflict is checked and committed by itself.
#[test]
fn a_diverged_overlay_commits_the_files_with_no_conflict_and_says_the_way_on_for_the_rest() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        let s = two_changed(&svc, &root).await;
        disk(&root, "a.rs", MEETS).await;
        for rebased in [false, true] {
            if rebased {
                let r = svc.overlay_rebase(&s).await.unwrap();
                assert_eq!(r.conflicts, ["a.rs"]);
            }
            for only in [None, Some(["a.rs"].as_slice())] {
                let e = try_check(&svc, &s, only).await.unwrap_err();
                for word in ["a.rs", "`tx discard` with `paths` [\"a.rs\"]", "again"] {
                    assert!(e.contains(word), "{rebased} {word}: {e}");
                }
                assert!(!e.contains("an overlay that is"), "{e}");
            }
        }
        let token = try_check(&svc, &s, Some(&["b.rs"])).await.unwrap();
        assert_eq!(commit_of(&svc, &s, &token).await.unwrap().files, ["b.rs"]);
        assert_eq!(on_disk(&root, "a.rs").await.as_deref(), Some(MEETS));
    });
}

/// The states that a call of an agent can find.
const STATES: [&str; 6] = [
    "empty",
    "open",
    "checked",
    "committing",
    "diverged",
    "ended",
];

/// A seat whose overlay is in STATE, and the token of its check (when it had one).
async fn in_state(svc: &Service, root: &Path, state: &str) -> (Seat, String) {
    if state == "empty" {
        disk(root, "a.rs", A).await;
        disk(root, "b.rs", A).await;
        return (seat(svc, root, "ext:claude:1-ab").await, "none".to_owned());
    }
    let s = two_changed(svc, root).await;
    let mut token = "none".to_owned();
    if state != "open" {
        token = try_check(svc, &s, None).await.unwrap();
    }
    match state {
        "open" | "checked" => {}
        "committing" => {
            let (at, token) = (s.clone(), token.clone());
            svc.call(move |_, st| {
                let stream = find(st, &at)?.expect("the overlay");
                st.overlay_event(stream, &OverlayEvent::CommitStarted { token })
            })
            .await
            .unwrap()
            .unwrap();
        }
        "diverged" => {
            disk(root, "a.rs", MEETS).await;
            svc.overlay_rebase(&s).await.unwrap();
        }
        "ended" => {
            svc.overlay_discard(&s, None).await.unwrap();
        }
        other => panic!("{other}"),
    }
    let now = svc.overlay_state(&s).await.unwrap().word();
    // an overlay that is over is none: the next call finds an empty one
    assert_eq!(now, if state == "ended" { "empty" } else { state });
    (s, token)
}

/// What OP answers in STATE: none when it goes on, else the words that its refusal holds.
fn words(state: &str, op: &str) -> Option<&'static str> {
    const RUNNING: &str = "a commit of this overlay is running";
    match (state, op) {
        ("committing", "commit") => Some("is running"),
        ("committing", "status") => None,
        ("committing", _) => Some(RUNNING),
        ("diverged", "check") => Some("`tx discard` with `paths`"),
        ("diverged", "commit") => Some("check"),
        ("empty" | "ended" | "open", "commit") => Some("check"),
        (
            "empty" | "open" | "checked" | "diverged" | "ended",
            "edit" | "patch" | "replace" | "rename" | "imports" | "signature" | "move" | "check"
            | "commit" | "discard" | "rebase" | "status",
        ) => None,
        _ => panic!("{state} x {op}: say here what the call answers, in words"),
    }
}

/// Every op of `change` and `tx` in every state: it goes on, or it refuses with words that say what to do. A new op, or
/// a new state, has no row in [`words`] and fails here.
#[test]
fn every_op_in_every_state_goes_on_or_refuses_with_words() {
    run(async {
        for state in STATES {
            for row in OP_ARGS.iter().filter(|a| a.tool != "code") {
                let d = tempfile::tempdir().unwrap();
                let svc = service(d.path()).await;
                let root = d.path().join("w");
                let (s, token) = in_state(&svc, &root, state).await;
                let said = match row.op {
                    // every `change` op writes through the one edit of the overlay
                    "edit" | "patch" | "replace" | "rename" | "imports" | "signature" | "move" => {
                        svc.overlay_edit(&s, vec![line("b.rs", 2, "TWO\n")])
                            .await
                            .err()
                            .map(|e| e.to_string())
                    }
                    "check" => try_check(&svc, &s, None).await.err(),
                    "commit" if state == "checked" => commit_of(&svc, &s, &token)
                        .await
                        .err()
                        .map(|e| e.to_string()),
                    "commit" => commit_of(&svc, &s, "of-no-check")
                        .await
                        .err()
                        .map(|e| e.to_string()),
                    "discard" => svc
                        .overlay_discard(&s, None)
                        .await
                        .err()
                        .map(|e| e.to_string()),
                    "rebase" => svc.overlay_rebase(&s).await.err().map(|e| e.to_string()),
                    "status" => svc.overlay_state(&s).await.err().map(|e| e.to_string()),
                    other => panic!("{other}: a new op: call it here"),
                };
                match (words(state, row.op), said) {
                    (None, None) => {}
                    (Some(word), Some(said)) => {
                        assert!(said.contains(word), "{state} x {}: {said}", row.op);
                        assert!(!said.contains("an overlay that is"), "{said}");
                    }
                    (want, said) => panic!("{state} x {}: wanted {want:?}, got {said:?}", row.op),
                }
            }
        }
    });
}

/// PATH under ROOT made what no one can read as text: bytes that are not UTF-8, or a folder.
async fn unreadable(root: &Path, path: &str, folder: bool) {
    let p = root.join(path);
    crate::clock::blocking(move |b| {
        eitri::fs::remove_file(b, &p).unwrap();
        if folder {
            eitri::fs::create_dir_all(b, &p).unwrap();
        } else {
            eitri::replace_file(b, &p, &[0xff, 0xfe, b'\n']).unwrap();
        }
    })
    .await
    .unwrap();
}

/// One file that cannot be read stops no `check` and no `rebase` of the others: a checked one is named with the way on,
/// and one that is not checked is only left out of the files that can commit now.
#[test]
fn a_file_that_cannot_be_read_does_not_stop_the_others() {
    for folder in [false, true] {
        let d = tempfile::tempdir().unwrap();
        run(async {
            let svc = service(d.path()).await;
            let root = d.path().join("w");
            let s = two_changed(&svc, &root).await;
            unreadable(&root, "b.rs", folder).await;
            try_check(&svc, &s, Some(&["a.rs"])).await.unwrap();
            let e = try_check(&svc, &s, None).await.unwrap_err();
            for word in [
                "b.rs cannot be read",
                "`tx discard` with `paths` [\"b.rs\"]",
            ] {
                assert!(e.contains(word), "{folder} {word}: {e}");
            }
            disk(&root, "a.rs", APART).await;
            let e = try_check(&svc, &s, Some(&["a.rs"])).await.unwrap_err();
            assert!(!e.contains("b.rs"), "{e}");
            let r = svc.overlay_rebase(&s).await.unwrap();
            assert_eq!(r.conflicts, ["b.rs"]);
            let token = try_check(&svc, &s, Some(&["a.rs"])).await.unwrap();
            assert_eq!(commit_of(&svc, &s, &token).await.unwrap().files, ["a.rs"]);
        });
    }
}

/// The words are true for a file that the user removed, for one that the user made where the overlay makes one, and
/// for one that differed and does not now.
#[test]
fn the_refusal_says_what_happened_to_the_file() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        // removed
        let svc = service(&d.path().join("1")).await;
        let root = d.path().join("removed");
        let s = two_changed(&svc, &root).await;
        let p = root.join("a.rs");
        crate::clock::blocking(move |b| eitri::fs::remove_file(b, p).unwrap())
            .await
            .unwrap();
        let e = try_check(&svc, &s, None).await.unwrap_err();
        assert!(e.contains("a.rs: removed on the disk"), "{e}");
        assert!(!e.contains("same lines"), "{e}");

        // made
        let svc = service(&d.path().join("2")).await;
        let root = d.path().join("made");
        disk(&root, "a.rs", A).await;
        let s = seat(&svc, &root, "ext:claude:1-ab").await;
        let new = Change {
            at: Target::NewFile {
                path: "new.rs".to_owned(),
            },
            new: "mine\n".to_owned(),
        };
        svc.overlay_edit(&s, vec![new]).await.unwrap();
        disk(&root, "new.rs", "theirs\n").await;
        let e = try_check(&svc, &s, None).await.unwrap_err();
        assert!(e.contains("new.rs: made on the disk"), "{e}");
        assert!(!e.contains("same lines"), "{e}");

        // back
        let svc = service(&d.path().join("3")).await;
        let root = d.path().join("back");
        let s = two_changed(&svc, &root).await;
        disk(&root, "a.rs", MEETS).await;
        svc.overlay_rebase(&s).await.unwrap();
        disk(&root, "a.rs", A).await;
        let e = try_check(&svc, &s, None).await.unwrap_err();
        for word in ["a.rs", "does not now", "`tx rebase`"] {
            assert!(e.contains(word), "{word}: {e}");
        }
        assert!(!e.contains("merges"), "{e}");
        svc.overlay_rebase(&s).await.unwrap();
        try_check(&svc, &s, None).await.unwrap();
    });
}

/// A commit that the disk refuses where the changes merge says the rebase, in the words of `check`.
#[test]
fn a_refused_commit_of_changes_that_merge_says_the_rebase() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        let s = two_changed(&svc, &root).await;
        let token = try_check(&svc, &s, None).await.unwrap();
        disk(&root, "a.rs", APART).await;
        let Err(Refusal::DiskDiffers { files }) = commit_of(&svc, &s, &token).await else {
            panic!("the commit wrote over the disk's change");
        };
        assert_eq!(files, ["a.rs"]);
        let way = svc.overlay_way_on(&s, &files).await.unwrap().join(". ");
        assert!(
            way.contains("`tx rebase`") && way.contains("merges"),
            "{way}"
        );
        assert_eq!(on_disk(&root, "a.rs").await.as_deref(), Some(APART));
    });
}

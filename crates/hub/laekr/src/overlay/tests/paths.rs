//! An agent's `tx check` and `tx discard` name their files: all agents of one session share one overlay.
//!
//! test-pattern: real store (D). One service for each test; nothing sleeps.

use super::*;
use crate::overlay::check::Verdict;
use crate::overlay::serve::{By, without_paths};
use runstav::methods::workbench::WorkbenchAnswer;
use serde_json::{Value, json};

const KEY: &str = "ext:claude:1-ab";

/// The overlay of one session after agent A changed a.txt and agent B changed b.txt; the seat of B.
async fn two_agents(svc: &Service, root: &Path) -> Seat {
    disk(root, "a.txt", A).await;
    disk(root, "b.txt", A).await;
    let a = seat(svc, root, KEY).await;
    svc.overlay_edit(&a, vec![line("a.txt", 1, "ONE\n")])
        .await
        .unwrap();
    let b = seat(svc, root, KEY).await;
    svc.overlay_edit(&b, vec![line("b.txt", 5, "FIVE\n")])
        .await
        .unwrap();
    b
}

async fn ask(svc: &Service, by: By, s: &Seat, op: &str, args: Value) -> Option<WorkbenchAnswer> {
    without_paths(svc, by, s, "tx", op, &args).await.unwrap()
}

#[test]
fn a_check_with_no_paths_is_refused_and_names_the_files() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        let b = two_agents(&svc, &root).await;
        for args in [json!({}), json!({"paths": null})] {
            let said = ask(&svc, By::Agent, &b, "check", args)
                .await
                .expect("a check with no paths does not run");
            assert!(said.refused, "{}", said.text);
            let call = format!(
                "`tx op=check args={{\"paths\":[YOUR FILES],\"worktree\":{}}}`",
                json!(root.to_string_lossy())
            );
            for part in ["a.txt, b.txt", call.as_str()] {
                assert!(said.text.contains(part), "no {part}: {}", said.text);
            }
        }
        let named = ask(&svc, By::Agent, &b, "check", json!({"paths": ["b.txt"]})).await;
        assert_eq!(named.map(|a| a.text), None);
    });
}

#[test]
fn a_discard_with_no_paths_drops_nothing() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let b = two_agents(&svc, &d.path().join("w")).await;
        let said = ask(&svc, By::Agent, &b, "discard", json!({}))
            .await
            .expect("a discard with no paths does not run");
        assert!(said.refused, "{}", said.text);
        for part in ["a.txt, b.txt", "`tx op=discard args="] {
            assert!(said.text.contains(part), "no {part}: {}", said.text);
        }
        assert_eq!(held(&svc, &b).await, ["a.txt", "b.txt"]);
        let other = ask(&svc, By::Agent, &b, "status", json!({})).await;
        assert_eq!(other.map(|a| a.text), None);
    });
}

/// An empty list is answered before the op runs: the op would take a file that another agent puts in meanwhile.
#[test]
fn an_empty_list_answers_as_before() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        disk(&root, "a.txt", A).await;
        let s = seat(&svc, &root, KEY).await;
        for (op, words) in [
            ("check", Verdict::default().text()),
            (
                "discard",
                "nothing to discard: the overlay is empty".to_owned(),
            ),
        ] {
            let said = ask(&svc, By::Agent, &s, op, json!({}))
                .await
                .expect("an empty list is answered");
            assert_eq!((said.refused, said.text), (false, words), "{op}");
        }
    });
}

#[test]
fn the_editors_call_needs_no_paths() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let b = two_agents(&svc, &d.path().join("w")).await;
        for op in ["check", "discard"] {
            let said = ask(&svc, By::User, &b, op, json!({})).await;
            assert_eq!(said.map(|a| a.text), None, "{op}");
        }
    });
}

#[test]
fn a_commit_writes_only_the_files_of_its_token() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        let b = two_agents(&svc, &root).await;
        let verdict = check_of(&svc, &b, &["b.txt"]).await;
        commit_of(&svc, &b, &verdict.token).await.unwrap();
        assert_eq!(on_disk(&root, "a.txt").await.as_deref(), Some(A));
        assert_eq!(
            on_disk(&root, "b.txt").await.as_deref(),
            Some("one\ntwo\nthree\nfour\nFIVE\n")
        );
        assert_eq!(held(&svc, &b).await, ["a.txt"]);
    });
}

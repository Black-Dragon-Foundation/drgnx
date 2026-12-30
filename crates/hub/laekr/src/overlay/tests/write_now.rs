//! `change` with `commit: true`: what one call may write. The guard reads what the step that edits the overlay saw, so
//! another call's change between that step and the check is never written with it.
//!
//! test-pattern: real store (D). One service for each test; nothing sleeps.

use super::*;
use crate::overlay::serve::{earlier, not_known, plain_of, stands, written_line};

/// A change that puts fewer lines back than it replaced says which lines it replaced.
#[test]
fn the_line_of_a_write_says_what_was_replaced() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        disk(&root, "a.txt", A).await;
        let s = seat(&svc, &root, "ext:claude:1-ab").await;
        let out = svc
            .overlay_edit(
                &s,
                vec![Change {
                    at: Target::Range {
                        path: "a.txt".into(),
                        start: 1,
                        end: 3,
                    },
                    new: "one line\n".to_owned(),
                }],
            )
            .await
            .unwrap();
        let said = plain_of(&out, &s.checkout).expect("one line says it");
        assert!(said.ends_with(" (was 1-3)"), "{said}");
    });
}

/// CHANGES of the session of S, and what the step that wrote them saw.
async fn made(svc: &Service, s: &Seat, changes: Vec<Change>) -> Touched {
    svc.overlay_edit(s, changes).await.unwrap();
    saman::lock(&s.made)
        .take()
        .expect("the call changed a file")
}

/// S, in a call that sends TOKEN.
fn with_token(s: &Seat, token: &str) -> Seat {
    let mut s = s.clone();
    s.token = Some(token.to_owned());
    s
}

#[test]
fn a_call_writes_what_it_changed_and_nothing_that_was_there_before() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        // a text file: no parser judges its lines
        disk(&root, "a.txt", A).await;
        let s = seat(&svc, &root, "ext:claude:1-ab").await;
        let first = made(&svc, &s, vec![line("a.txt", 1, "ONE\n")]).await;
        assert_eq!(earlier(&first), None);
        let verdict = check_of(&svc, &s, &["a.txt"]).await;
        assert_eq!(stands(&first, &verdict), None, "{}", verdict.text());
        // the overlay holds the first change now: a second call may not write it with its own
        let second = made(&svc, &s, vec![line("a.txt", 5, "FIVE\n")]).await;
        let why = earlier(&second).expect("the first change is not this call's");
        assert!(why.contains("a.txt, line 1"), "{why}");
        assert!(why.contains("writes BOTH"), "{why}");
    });
}

#[test]
fn a_token_of_texts_that_another_call_changed_since_lets_nothing_through() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        disk(&root, "a.txt", A).await;
        let a = seat(&svc, &root, "ext:claude:1-ab").await;
        let b = seat(&svc, &root, "ext:claude:1-ab").await;
        made(&svc, &a, vec![line("a.txt", 1, "ONE\n")]).await;
        let verdict = check_of(&svc, &a, &["a.txt"]).await;
        // B comes in before A's correction: the step that edits compares the token, so it sees B's line
        made(&svc, &b, vec![line("a.txt", 5, "FIVE\n")]).await;
        let again = with_token(&a, &verdict.token);
        let fixed = made(&svc, &again, vec![line("a.txt", 1, "one\n")]).await;
        let why = earlier(&fixed).expect("B's line is not A's to write");
        assert!(why.contains("a.txt"), "{why}");
    });
}

#[test]
fn a_correction_writes_the_other_files_of_its_token_and_names_them() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        disk(&root, "a.rs", "fn a() {}\n").await;
        disk(&root, "b.txt", A).await;
        let s = seat(&svc, &root, "ext:claude:1-ab").await;
        made(
            &svc,
            &s,
            vec![line("a.rs", 1, "fn a( {}\n"), line("b.txt", 1, "ONE\n")],
        )
        .await;
        let verdict = check_of(&svc, &s, &["a.rs", "b.txt"]).await;
        let again = with_token(&s, &verdict.token);
        let fixed = made(&svc, &again, vec![line("a.rs", 1, "fn a() { }\n")]).await;
        assert_eq!(earlier(&fixed), None);
        assert_eq!(
            fixed.texts.keys().collect::<Vec<_>>(),
            ["a.rs", "b.txt"],
            "both are written"
        );
        assert_eq!(fixed.also(), ["b.txt"]);
        assert_eq!(
            stands(&fixed, &check_of(&svc, &s, &["a.rs", "b.txt"]).await),
            None
        );
    });
}

#[test]
fn the_line_of_a_write_keeps_what_the_commit_said() {
    let commit = "; git commit 0123abc";
    assert_eq!(
        written_line("a.rs@1-1 CODE", &[], commit),
        "written: a.rs@1-1 CODE; git commit 0123abc"
    );
    let stayed = ". These changed while the commit ran and stay in the overlay: b.rs";
    assert_eq!(
        written_line("a.rs", &[], stayed),
        format!("written: a.rs{stayed}")
    );
    let notice = ". a text that is not in its file is kept in /work/kept";
    assert_eq!(
        written_line("a.rs", &["b.rs"], notice),
        format!("written: a.rs; also written, as the check of the token saw them: b.rs{notice}")
    );
}

/// An error of the hub during a write is not "not written": it says that nobody knows, and how to look.
#[test]
fn an_error_of_the_hub_in_a_write_says_how_to_look() {
    let said = not_known("the disk is busy");
    assert!(said.starts_with("the disk is busy\n"), "{said}");
    assert!(
        said.contains("not known") && said.contains("tx op=status"),
        "{said}"
    );
}

/// An agent that follows the discard of a refusal word for word drops no change of a file that it did not change.
#[test]
fn the_discard_that_a_refusal_proposes_leaves_the_other_files() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        disk(&root, "a.txt", A).await;
        disk(&root, "c.txt", A).await;
        let s = seat(&svc, &root, "ext:claude:1-ab").await;
        made(
            &svc,
            &s,
            vec![line("a.txt", 1, "ONE\n"), line("c.txt", 1, "ONE\n")],
        )
        .await;
        let second = made(&svc, &s, vec![line("a.txt", 5, "FIVE\n")]).await;
        let why = earlier(&second).expect("A's change is not B's");
        let said = why
            .split("`tx op=discard")
            .nth(1)
            .and_then(|rest| rest.split('`').next())
            .expect("the answer proposes a discard");
        let args: serde_json::Value = said
            .strip_prefix(" args=")
            .map_or(serde_json::Value::Null, |json| {
                serde_json::from_str(json).unwrap()
            });
        let only = serde_json::from_value(args["paths"].clone()).unwrap();
        svc.overlay_discard(&s, only).await.unwrap();
        let left: Vec<String> = svc
            .overlay_files(&s)
            .await
            .unwrap()
            .into_iter()
            .map(|c| c.path)
            .collect();
        assert_eq!(left, ["c.txt"], "{why}");
    });
}

#[test]
fn a_change_of_another_call_between_the_edit_and_the_check_is_not_written() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        disk(&root, "a.rs", A).await;
        // two agents of one session share the key, and so the overlay
        let a = seat(&svc, &root, "ext:claude:1-ab").await;
        let b = seat(&svc, &root, "ext:claude:1-ab").await;
        let mine = made(&svc, &a, vec![line("a.rs", 1, "ONE\n")]).await;
        made(&svc, &b, vec![line("a.rs", 5, "FIVE\n")]).await;
        let verdict = check_of(&svc, &a, &["a.rs"]).await;
        let why = stands(&mine, &verdict).expect("the check saw the other call's line");
        assert!(why.starts_with("another call changed a.rs"), "{why}");
        assert_eq!(on_disk(&root, "a.rs").await.as_deref(), Some(A));
    });
}

#[test]
fn a_new_problem_is_not_written_and_its_token_lets_the_correction_through() {
    let d = tempfile::tempdir().unwrap();
    run(async {
        let svc = service(d.path()).await;
        let root = d.path().join("w");
        disk(&root, "a.rs", "fn a() {}\n").await;
        let s = seat(&svc, &root, "ext:claude:1-ab").await;
        let broken = made(&svc, &s, vec![line("a.rs", 1, "fn a( {}\n")]).await;
        let verdict = check_of(&svc, &s, &["a.rs"]).await;
        let why = stands(&broken, &verdict).expect("a new parse error");
        assert!(
            why.contains("parse error") && why.contains(&verdict.token),
            "{why}"
        );
        // the token is of exactly the texts that the overlay holds: the correction may write them
        let again = with_token(&s, &verdict.token);
        let fixed = made(&svc, &again, vec![line("a.rs", 1, "fn a() { }\n")]).await;
        assert_eq!(earlier(&fixed), None);
        // after the correction the old token is of other texts
        let third = made(&svc, &again, vec![line("a.rs", 1, "fn a() {}  \n")]).await;
        assert!(earlier(&third).is_some());
    });
}

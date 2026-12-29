//! `change` with `commit: true`: what one call may write. The guard reads what the step that edits the overlay saw, so
//! another call's change between that step and the check is never written with it.
//!
//! test-pattern: real store (D). One service for each test; nothing sleeps.

use super::*;
use crate::overlay::serve::{earlier, of_token, stands};
use std::collections::BTreeSet;

/// CHANGES of the session of S, and what the step that wrote them saw.
async fn made(svc: &Service, s: &Seat, changes: Vec<Change>) -> Touched {
    svc.overlay_edit(s, changes).await.unwrap();
    saman::lock(&s.made)
        .take()
        .expect("the call changed a file")
}

fn none() -> BTreeSet<String> {
    BTreeSet::new()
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
        assert_eq!(earlier(&first, &none()), None);
        let verdict = check_of(&svc, &s, &["a.txt"]).await;
        assert_eq!(stands(&first, &verdict), None, "{}", verdict.text());
        // the overlay holds the first change now: a second call may not write it with its own
        let second = made(&svc, &s, vec![line("a.txt", 5, "FIVE\n")]).await;
        let why = earlier(&second, &none()).expect("the first change is not this call's");
        assert!(why.contains("a.txt"), "{why}");
        let allowed = BTreeSet::from(["a.txt".to_owned()]);
        assert_eq!(earlier(&second, &allowed), None);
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
        let allowed = of_token(&svc, &s, &verdict.token).await.unwrap();
        assert_eq!(allowed, BTreeSet::from(["a.rs".to_owned()]));
        let fixed = made(&svc, &s, vec![line("a.rs", 1, "fn a() { }\n")]).await;
        assert_eq!(earlier(&fixed, &allowed), None);
        // after the correction the old token is of other texts
        assert_eq!(of_token(&svc, &s, &verdict.token).await.unwrap(), none());
    });
}

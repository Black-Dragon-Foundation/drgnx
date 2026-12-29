//! An ended job is busy in its tree until the reader of the ends has taken its end.

use super::*;

/// A job that ended is still busy in its tree until the reader of the ends (the gates' evidence) has taken its end: a
/// gate that looked between the end and its evidence saw no run and held the merge (round 7, macOS: the evidence
/// landed 0.5 ms after the gate's look).
#[test]
fn an_ended_job_is_busy_in_its_tree_until_its_end_is_taken() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let r = open(b, d.path());
            r.settling();
            let tree = d.path().join("tree");
            eitri::fs::create_dir_all_async(tree.join("sub"))
                .await
                .unwrap();
            let id = run_to_done(&r, &tree.join("sub"), "exit 1").await;
            assert!(
                r.busy_in_tree(&tree).await,
                "its end not taken yet: still busy"
            );
            assert!(
                !r.busy_in_tree(&d.path().join("other")).await,
                "busy only in its own tree"
            );
            r.settled(&id).await.unwrap();
            assert!(!r.busy_in_tree(&tree).await, "its end taken");
            // a reader that lagged asks for the ends that it has not taken
            let missed = run_to_done(&r, &tree, "exit 0").await;
            assert!(r.busy_in_tree(&tree).await);
            let owed = r.owed_ends().await.unwrap();
            assert_eq!(owed.iter().map(|d| &d.id).collect::<Vec<_>>(), [&missed]);
            r.settled(&missed).await.unwrap();
            assert!(!r.busy_in_tree(&tree).await);
        })
    })
    .unwrap();
}

/// A tree named through a link is the tree its jobs ran in: a job's folder is recorded by its true name, and a tree
/// asked about by another (macOS's temporary folders are under `/var`, a link to `/private/var`: the test above was
/// red there) is the same tree.
#[cfg(unix)]
#[test]
fn a_tree_named_through_a_link_is_busy_with_its_jobs() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let r = open(b, d.path());
            r.settling();
            eitri::fs::create_dir_all_async(d.path().join("real/tree"))
                .await
                .unwrap();
            eitri::fs::symlink_async(d.path().join("real"), d.path().join("link"))
                .await
                .unwrap();
            let id = run_to_done(&r, &d.path().join("link/tree"), "exit 1").await;
            assert!(
                r.busy_in_tree(&d.path().join("link/tree")).await,
                "by the link's name"
            );
            assert!(
                r.busy_in_tree(&d.path().join("real/tree")).await,
                "by its true name"
            );
            r.settled(&id).await.unwrap();
            assert!(!r.busy_in_tree(&d.path().join("link/tree")).await);
        })
    })
    .unwrap();
}

/// Without a reader of the ends ([`Runner::settling`] never called) an ended job is busy nowhere.
#[test]
fn without_a_reader_an_ended_job_is_busy_nowhere() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let r = open(b, d.path());
            run_to_done(&r, d.path(), "exit 0").await;
            assert!(!r.busy_in(d.path()).await);
        })
    })
    .unwrap();
}

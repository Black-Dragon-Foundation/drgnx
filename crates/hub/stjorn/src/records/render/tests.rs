//! Mirrors rendered from records: once per change, never a write of the same bytes, every render's digest kept; a
//! decision's mirror.
//! test-pattern: D (a temp org folder and work.db).

use super::*;
use crate::records::adopt::tests::{SMALL, adopted, set_status};
use crate::records::fixture::fixed;
use crate::records::mirror::{self, State};

/// The file's inode and mtime: a swapped-in render gives it a new inode.
fn stamp(b: &saman::Blocking, p: &Path) -> (u64, std::time::SystemTime) {
    use std::os::unix::fs::MetadataExt;
    let m = eitri::fs::metadata(b, p).unwrap();
    (m.ino(), m.modified().unwrap())
}

/// Pattern D. A record's status change reaches its mirror once: the first render writes it, the second has nothing to
/// write.
#[test]
fn a_status_change_rerenders_the_mirror_once() {
    saman::entry(|b| {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, "docs/plans/drgnx/w.md", SMALL).await;
        set_status(&f, &p, "1", "blocked").await;
        let first = mirror::records_changed(f.mirrors.lane(), &f.db, &p)
            .await
            .unwrap();
        let text = eitri::fs::read_to_string_async(&p).await.unwrap();
        assert!(text.contains("**Status:** blocked — built\n"), "{text}");
        assert!(
            matches!(&first, State::Clean { rendered, .. } if *rendered == saga::view::digest(&text)),
            "{first:?}"
        );
        let was = stamp(b, &p);
        mirror::records_changed(f.mirrors.lane(), &f.db, &p)
            .await
            .unwrap();
        assert_eq!(stamp(b, &p), was, "not rewritten");
    })
}).unwrap();
}

/// Pattern D. A render writes its swap file, swaps it in and reads what it displaced on a blocking class, never on the
/// runtime's worker: the runtime goes on while a file step is held (the runtime of the test has one thread).
#[test]
fn a_mirrors_render_does_not_hold_the_runtime() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, "docs/plans/drgnx/w.md", SMALL).await;
        set_status(&f, &p, "1", "blocked").await;
        let probe = crate::records::fixture::Probe::start(f.mirrors.lane());
        mirror::records_changed(f.mirrors.lane(), &f.db, &p)
            .await
            .unwrap();
        assert!(
            probe.ended().await,
            "the runtime's tasks stood still while the render's files were written"
        );
        assert!(
            eitri::fs::read_to_string_async(&p)
                .await
                .unwrap()
                .contains("**Status:** blocked")
        );
    })
}

/// Pattern D. A decision's render looks for its repository and reads the file it may replace on a blocking class too.
#[test]
fn a_decisions_render_does_not_hold_the_runtime() {
    saman::block_on_current(async move {
        let f = fixed().await;
        eitri::fs::create_dir_all_async(f.root.join("drgnx/.git"))
            .await
            .unwrap();
        let user = urdr::graph::TxMeta::new("user", urdr::graph::Class::User, "test");
        f.db.write(user, |tx| {
            let d = norn::write::decisions::Decide {
                kind: "build".into(),
                subject: "One worktree per plan".into(),
                paths: Some("drgnx/crates".into()),
                reason: Some("A warm target builds fast.".into()),
                author: "ext:claude:42-abcdef".into(),
                ..Default::default()
            };
            norn::write::decisions::decide(tx, d, 1000.0)?;
            Ok(())
        })
        .await
        .unwrap();
        let probe = crate::records::fixture::Probe::start(f.mirrors.lane());
        let v = render_decision(f.mirrors.lane(), &f.db, &f.root, 1)
            .await
            .unwrap();
        assert!(
            probe.ended().await,
            "the runtime's tasks stood still while the decision's files were read"
        );
        assert!(v.written, "{v:?}");
    })
}

/// Pattern D. A render of records that did not change leaves the file as it is: the same bytes and the same mtime.
#[test]
fn an_unchanged_record_does_not_rewrite_the_file() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let f = fixed().await;
            let p = adopted(&f, "docs/plans/drgnx/w.md", SMALL).await;
            let (before, was) = (
                eitri::fs::read_to_string_async(&p).await.unwrap(),
                stamp(b, &p),
            );
            mirror::records_changed(f.mirrors.lane(), &f.db, &p)
                .await
                .unwrap();
            assert_eq!(eitri::fs::read_to_string_async(&p).await.unwrap(), before);
            assert_eq!(stamp(b, &p), was, "not rewritten");
        })
    })
    .unwrap();
}

/// Pattern D. Each render's digest is kept, newest first, so a checkout of an earlier one is known.
#[test]
fn the_render_digests_are_kept_newest_first() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = adopted(&f, "docs/plans/drgnx/w.md", SMALL).await;
        let adopted_text = eitri::fs::read_to_string_async(&p).await.unwrap();
        set_status(&f, &p, "1", "blocked").await;
        mirror::records_changed(f.mirrors.lane(), &f.db, &p)
            .await
            .unwrap();
        let blocked = eitri::fs::read_to_string_async(&p).await.unwrap();
        set_status(&f, &p, "1", "done").await;
        let s = mirror::records_changed(f.mirrors.lane(), &f.db, &p)
            .await
            .unwrap();
        let done = eitri::fs::read_to_string_async(&p).await.unwrap();
        let State::Clean { renders, .. } = s else {
            panic!("{s:?}")
        };
        assert_eq!(
            renders,
            [
                saga::view::digest(&done),
                saga::view::digest(&blocked),
                saga::view::digest(&adopted_text)
            ]
        );
    })
}

/// Pattern D. [work tracking §5.8] A decision the manager recorded is a mirror under `docs/decisions/<repo>/`, named
/// by its number and title, holding its status, reason, origin and the user's words; a second render writes nothing.
#[test]
fn a_decision_renders_to_its_mirror_file() {
    saman::block_on_current(async move {
        let f = fixed().await;
        eitri::fs::create_dir_all_async(f.root.join("drgnx/.git"))
            .await
            .unwrap();
        let user = urdr::graph::TxMeta::new("user", urdr::graph::Class::User, "test");
        f.db.write(user, |tx| {
            let d = norn::write::decisions::Decide {
                kind: "build".into(),
                subject: "One worktree per plan".into(),
                paths: Some("drgnx/crates".into()),
                reason: Some("A warm target builds fast.".into()),
                author: "ext:claude:42-abcdef".into(),
                ..Default::default()
            };
            norn::write::decisions::decide(tx, d, 1000.0)?;
            let e = urdr::graph::entity::by_id(tx.sql(), "decision:1")?.unwrap();
            urdr::graph::entity::update(
                tx,
                e.n,
                None,
                urdr::graph::entity::Changes {
                    data_patch: Some(serde_json::json!({"origin": "needs-user",
                        "sources": [{"said": "one worktree per plan, kept for its whole life"}]})),
                    ..Default::default()
                },
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let v = render_decision(f.mirrors.lane(), &f.db, &f.root, 1)
            .await
            .unwrap();
        assert_eq!(
            v.path,
            f.root
                .join("docs/decisions/drgnx/0001-one-worktree-per-plan.md")
        );
        assert!(v.written, "{v:?}");
        let text = eitri::fs::read_to_string_async(&v.path).await.unwrap();
        for want in [
            "# One worktree per plan\n",
            "**Status:** proposed",
            "A warm target builds fast.",
            "needs-user",
            "one worktree per plan, kept for its whole life",
        ] {
            assert!(text.contains(want), "{want:?} in {text}");
        }
        let again = render_decision(f.mirrors.lane(), &f.db, &f.root, 1)
            .await
            .unwrap();
        assert!(!again.written, "{again:?}");
    })
}

/// Pattern D. The follower's pass renders the decisions under the org folder the adopted mirrors are in, and nothing
/// while no mirror is adopted (there is no org folder to write into).
#[test]
fn decisions_render_where_the_mirrors_are() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let user = urdr::graph::TxMeta::new("user", urdr::graph::Class::User, "test");
        f.db.write(user, |tx| {
            let d = norn::write::decisions::Decide {
                kind: "build".into(),
                subject: "Warm targets".into(),
                reason: Some("r".into()),
                author: "ext:claude:42-abcdef".into(),
                ..Default::default()
            };
            norn::write::decisions::decide(tx, d, 1000.0)?;
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(render_decisions(f.mirrors.lane(), &f.db).await.unwrap(), 0);
        adopted(&f, "docs/plans/drgnx/w.md", SMALL).await;
        assert_eq!(render_decisions(f.mirrors.lane(), &f.db).await.unwrap(), 1);
        let file = f.root.join(format!(
            "docs/decisions/{}/0001-warm-targets.md",
            f.root.file_name().unwrap().to_string_lossy()
        ));
        assert!(eitri::fs::is_file_async(&file).await, "{}", file.display());
        assert_eq!(
            render_decisions(f.mirrors.lane(), &f.db).await.unwrap(),
            0,
            "unchanged"
        );
    })
}

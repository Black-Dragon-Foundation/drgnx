//! Views rendered from records: once per change, never a write of the same bytes, every render's digest kept.
//! test-pattern: D (a temp org folder and work.db).

use super::*;
use crate::records::adopt::tests::{SMALL, adopted, set_status, view_of};
use crate::records::fixture::fix;

/// The file's inode and mtime: an atomic rewrite gives it a new inode.
fn stamp(p: &Path) -> (u64, std::time::SystemTime) {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(p).unwrap();
    (m.ino(), m.modified().unwrap())
}

/// Pattern D. A record's status change reaches its view once: the first render writes it, the second has nothing to
/// write.
#[test]
fn a_status_change_rerenders_the_view_once() {
    saman::block_on_current(async move {
        let f = fix();
        let p = adopted(&f, "docs/plans/drgnx/w.md", SMALL).await;
        set_status(&f, &p, "1", "blocked").await;
        let v = view_of(&f, &p).await;
        let first = render_view(&f.db, &v).await.unwrap();
        assert!(first.written, "{first:?}");
        let text = crate::fsio::read_to_string(&p).unwrap();
        assert!(text.contains("**Status:** blocked — built\n"), "{text}");
        assert_eq!(first.digest, saga::view::digest(&text));
        let again = render_view(&f.db, &view_of(&f, &p).await).await.unwrap();
        assert!(!again.written, "{again:?}");
    })
}

/// Pattern D. A render of records that did not change leaves the file as it is: the same bytes and the same mtime.
#[test]
fn an_unchanged_record_does_not_rewrite_the_file() {
    saman::block_on_current(async move {
        let f = fix();
        let p = adopted(&f, "docs/plans/drgnx/w.md", SMALL).await;
        let (before, was) = (crate::fsio::read_to_string(&p).unwrap(), stamp(&p));
        let r = render_view(&f.db, &view_of(&f, &p).await).await.unwrap();
        assert!(!r.written, "{r:?}");
        assert_eq!(r.digest, saga::view::digest(&before));
        assert_eq!(crate::fsio::read_to_string(&p).unwrap(), before);
        assert_eq!(stamp(&p), was, "not rewritten");
    })
}

/// Pattern D. Each render's digest is kept, newest first, so a checkout of an earlier one is known.
#[test]
fn the_render_hash_is_kept_per_version() {
    saman::block_on_current(async move {
        let f = fix();
        let p = adopted(&f, "docs/plans/drgnx/w.md", SMALL).await;
        let adopted_text = crate::fsio::read_to_string(&p).unwrap();
        set_status(&f, &p, "1", "blocked").await;
        render_view(&f.db, &view_of(&f, &p).await).await.unwrap();
        let blocked = crate::fsio::read_to_string(&p).unwrap();
        set_status(&f, &p, "1", "done").await;
        render_view(&f.db, &view_of(&f, &p).await).await.unwrap();
        let done = crate::fsio::read_to_string(&p).unwrap();
        let kept = renders(&f.db, &p).await.unwrap();
        assert_eq!(
            kept,
            [
                saga::view::digest(&done),
                saga::view::digest(&blocked),
                saga::view::digest(&adopted_text)
            ]
        );
        assert_eq!(
            view_of(&f, &p).await.last_render,
            Some(saga::view::digest(&done))
        );
    })
}

/// Pattern D. [work tracking §5.8] A decision the manager recorded is a view under `docs/decisions/<repo>/`, named
/// by its number and title, holding its status, reason, origin and the user's words; a second render writes nothing.
#[test]
fn a_decision_renders_to_its_view_file() {
    saman::block_on_current(async move {
        let f = fix();
        std::fs::create_dir_all(f.root.join("drgnx/.git")).unwrap();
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
        let v = render_decision(&f.db, &f.root, 1).await.unwrap();
        assert_eq!(
            v.path,
            f.root
                .join("docs/decisions/drgnx/0001-one-worktree-per-plan.md")
        );
        assert!(v.written, "{v:?}");
        let text = crate::fsio::read_to_string(&v.path).unwrap();
        for want in [
            "# One worktree per plan\n",
            "**Status:** proposed",
            "A warm target builds fast.",
            "needs-user",
            "one worktree per plan, kept for its whole life",
        ] {
            assert!(text.contains(want), "{want:?} in {text}");
        }
        let again = render_decision(&f.db, &f.root, 1).await.unwrap();
        assert!(!again.written, "{again:?}");
    })
}

/// Pattern D. The follower's pass renders the decisions under the org folder the adopted views are in, and nothing
/// while no view is adopted (there is no org folder to write into).
#[test]
fn decisions_render_where_the_views_are() {
    saman::block_on_current(async move {
        let f = fix();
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
        assert_eq!(render_decisions(&f.db).await.unwrap(), 0);
        adopted(&f, "docs/plans/drgnx/w.md", SMALL).await;
        assert_eq!(render_decisions(&f.db).await.unwrap(), 1);
        let file = f.root.join(format!(
            "docs/decisions/{}/0001-warm-targets.md",
            f.root.file_name().unwrap().to_string_lossy()
        ));
        assert!(file.is_file(), "{}", file.display());
        assert_eq!(render_decisions(&f.db).await.unwrap(), 0, "unchanged");
    })
}

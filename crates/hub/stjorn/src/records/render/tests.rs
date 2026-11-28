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

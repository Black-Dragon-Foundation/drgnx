//! The mirrors worker and its watch: a change is seen from the OS, not a poll, and the hooks' mirrors list is written
//! through with the mirror set.
//! test-pattern: D (a temp org folder and work.db; the file written, then the watch or the worker asked).

use super::*;
use crate::records::adopt::tests::{SMALL, put};
use crate::records::fixture::fix;
use crate::records::mirror::{self, State};

/// Pattern D. M1: a write to a mirror's file is seen from the OS watch, with no clock running and no poll.
#[test]
fn a_mirror_edit_is_seen_without_a_poll() {
    saman::block_on_current(async move {
        let f = fix();
        let p = put(&f, "docs/plans/drgnx/w.md", SMALL);
        let mut w = Watch::start(std::slice::from_ref(&p)).unwrap();
        crate::fsio::write(&p, format!("{SMALL}\nmore\n")).unwrap();
        let seen = w.next().await;
        assert!(
            matches!(&seen, Some(Seen::Changed(v)) if v.contains(&p)),
            "{seen:?}"
        );
    })
}

/// Pattern D. An adoption through the worker makes the file a mirror row and writes the hooks' list with it; a forget
/// takes it out again.
#[test]
fn the_mirrors_list_is_written_through() {
    saman::block_on_current(async move {
        let f = fix();
        let p = put(&f, "docs/plans/drgnx/w.md", SMALL);
        let w = Worker::start(
            f.db.clone(),
            f.hub.clone(),
            Arc::new(|_: &str, _: Value| {}),
        );
        let s = w.send(&p, Event::Adopt).await.unwrap();
        assert!(matches!(s, State::Clean { .. }), "{s:?}");
        let list = crate::fsio::read_to_string(list_file(&f.hub)).unwrap_or_default();
        let shown = p.to_string_lossy().into_owned();
        assert!(list.contains(&shown), "{list}");
        w.send(&p, Event::Forget(mirror::DetachWhy::Forgot))
            .await
            .unwrap();
        let list = crate::fsio::read_to_string(list_file(&f.hub)).unwrap_or_default();
        assert!(!list.contains(&shown), "{list}");
    })
}

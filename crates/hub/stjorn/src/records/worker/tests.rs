//! The mirrors worker: the hooks' mirrors list is written through with the mirror set (the OS watch's own test is
//! `ratatoskr::records::watch`'s).
//! test-pattern: D (a temp org folder and work.db; the file written, then the worker asked).

use super::*;
use crate::records::adopt::tests::{SMALL, put};
use crate::records::fixture::fixed;
use crate::records::mirror::{self, State};

/// Pattern D. An adoption through the worker makes the file a mirror row and writes the hooks' list with it; a forget
/// takes it out again.
#[test]
fn the_mirrors_list_is_written_through() {
    saman::block_on_current(async move {
        let f = fixed().await;
        let p = put(&f, "docs/plans/drgnx/w.md", SMALL).await;
        let w = Worker::start(
            f.mirrors.clone(),
            f.db.clone(),
            f.hub.clone(),
            Arc::new(|_: &str, _: Value| {}),
        );
        let s = w.send(&p, Event::Adopt).await.unwrap();
        assert!(matches!(s, State::Clean { .. }), "{s:?}");
        let list = eitri::fs::read_to_string_async(list_file(&f.hub))
            .await
            .unwrap_or_default();
        let shown = p.to_string_lossy().into_owned();
        assert!(list.contains(&shown), "{list}");
        w.send(&p, Event::Forget(mirror::DetachWhy::Forgot))
            .await
            .unwrap();
        let list = eitri::fs::read_to_string_async(list_file(&f.hub))
            .await
            .unwrap_or_default();
        assert!(!list.contains(&shown), "{list}");
    })
}

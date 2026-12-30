//! The hub's own process gives its free pages back.
//! test-pattern: one call before the memory grows, one after it, and one more; the trims are counted.

use crate::front::tests::front_on;
use crate::hello::{Session, Socket};
use crate::outbox::Outbox;
use runstav::registry::Class;
use std::sync::Arc;

/// At the end of a call that found the process much larger, once, and not again at the end of a call after which it did
/// not grow.
#[test]
fn the_end_of_a_call_gives_back_what_the_hub_grew_by() {
    saman::block_on_current(async move {
        let dir = tempfile::tempdir().unwrap();
        let f = front_on(dir.path()).await;
        let mut s = Session::new(f.next_conn(), Socket::Main);
        s.class = Class::User;
        let out = Arc::new(Outbox::new(s.conn));
        let ping = r#"{"id":1,"method":"ping"}"#;
        f.line(&mut s, &out, ping).await;
        // 96 MiB in small blocks, held: the private memory has grown past the limit
        let held: Vec<Vec<u8>> = (0..24_576).map(|_| vec![1u8; 4096]).collect();
        let before = draugr::heap::trims();
        f.line(&mut s, &out, ping).await;
        assert_eq!(draugr::heap::trims(), before + 1);
        f.line(&mut s, &out, ping).await;
        assert_eq!(draugr::heap::trims(), before + 1, "nothing grew since");
        drop(held);
        f.end_now().await;
    })
}

//! The language packs as the editor sees them (docs/develop/packs.md, "The editor"). The lock on the disk says which
//! grammars there are; the hub's bus says when a pack changed, and the grammars are read again then.

use straumr::Delivery;

use crate::link::{Link, Msg};

/// The task that follows the bus store `packs`: each change, and each resync, says to read the grammars again
/// ([`Msg::Packs`]). Dropping it ends it.
pub fn follow(link: &Link) -> saman::Task<()> {
    let link = link.clone();
    let pool = link.pool().clone();
    pool.spawn("app:packs-follow", async move {
        let mut changes = link.hub().follow(&["packs"]);
        while let Some(d) = changes.recv().await {
            match d {
                Delivery::Change(_) | Delivery::Resync(_) => link.tell(Msg::Packs),
            }
        }
    })
}

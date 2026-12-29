//! What the user's deny list lets the hub do with a record file (`docs/develop/store.md`, "The doors of the work graph"):
//! the question each reader of a file asks before it reads.  A mirror's moves ask [`super::mirror::Lane::refusal`].

use super::mirror::{self, MirrorLane};
use super::{err, on_fs, structure};
use norn::deny::{DenyList, FileDoor, SharedDeny};
use norn::store::CoordDb;
use runstav::wire::Error;
use std::path::Path;
use std::sync::Arc;

/// Whether the record file at PATH is read ([`DenyList::file`]).
pub(super) async fn file_door(deny: &Arc<DenyList>, path: &Path) -> Result<FileDoor, Error> {
    let (deny, at) = (deny.clone(), path.to_path_buf());
    on_fs(move |b| deny.file(b, &at)).await
}

/// The text of the ledger at PATH: empty for one that is not there or that the user keeps out, so what it gave goes; none
/// while something else than the user's decision keeps it out, and what it gave stays.
pub(super) async fn ledger_text(
    deny: &Arc<DenyList>,
    path: &Path,
) -> Result<Option<String>, Error> {
    Ok(match file_door(deny, path).await? {
        FileDoor::Open => Some(
            eitri::fs::read_to_string_async(path)
                .await
                .unwrap_or_default(),
        ),
        FileDoor::Denied => Some(String::new()),
        FileDoor::Waits => None,
    })
}

/// Another list came in force since WAS, while files were read under it: what the new one denies goes again, because its
/// own removal may have come before these writes.  A file that was adopted meanwhile ends as a mirror too, in LANE (none: a
/// caller with no mirrors).
pub(crate) async fn if_moved(
    lane: Option<&MirrorLane>,
    db: &CoordDb,
    deny: &SharedDeny,
    was: &Arc<DenyList>,
) -> Result<(), Error> {
    let looked = deny.look().await;
    let no_answer = || match looked.failed() {
        Some(why) => Err(err(format!("deny-list: {why}"))),
        None => Ok(()),
    };
    // also with no answer: the hub has applied this list already, so it does not come again. One that is not known yet is a
    // change later, and the hub applies it then
    let Some(now) = looked.other_than(was) else {
        return no_answer();
    };
    let Some(writer) = db.graph_writer() else {
        return Err(err("the graph store is not open"));
    };
    let report = match lane {
        Some(lane) => mirror::apply_privacy(lane, db, writer, now).await,
        None => norn::privacy::apply_in(writer, now, db.hub_folder()).await,
    }
    .map_err(structure::wire_of)?;
    if let Some(notice) = report.notice {
        tracing::info!("the deny list changed while records were read: {notice}");
    }
    Ok(())
}

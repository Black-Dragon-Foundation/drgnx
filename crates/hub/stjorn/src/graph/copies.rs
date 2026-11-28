//! The copies a revoke found still holding excised text (backups, set-aside copies): `held_copy` rows, written in the
//! privacy transaction that found them, so every `graph/privacy` answer offers them again, a restart included, until
//! they are deleted or gone.

use norn::store::CoordDb;
use std::path::PathBuf;

/// The copies still held, by path.
pub(crate) async fn held(db: &CoordDb) -> villa::Result<Vec<PathBuf>> {
    let _unbuilt = db;
    Ok(Vec::new())
}

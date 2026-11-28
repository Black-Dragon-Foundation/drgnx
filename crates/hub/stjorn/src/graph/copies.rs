//! The copies a revoke found still holding excised text (backups, set-aside copies): `held_copy` rows, written by
//! `norn::privacy::apply` where it found them, so every `graph/privacy` answer offers them again, a restart included,
//! until they are deleted or gone.

use norn::store::CoordDb;
use std::path::{Path, PathBuf};
use urdr::graph::{Class, TxMeta};

fn internal(e: impl std::fmt::Display) -> villa::Error {
    villa::Error::internal(format!("held copies: {e}"))
}

/// The copies still held, by path (a row whose file is gone is no copy).
pub(crate) async fn held(db: &CoordDb) -> villa::Result<Vec<PathBuf>> {
    let rows: Vec<String> = db
        .read(|c| {
            let mut st = c.prepare("select path from held_copy order by path")?;
            Ok(st
                .query_map([], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .await
        .map_err(internal)?;
    Ok(rows
        .into_iter()
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .collect())
}

/// The rows of REMOVED (the copies the user's command deleted) and of every copy that is gone, dropped.
pub(crate) async fn forget(db: &CoordDb, removed: &[PathBuf]) -> villa::Result<()> {
    let rows: Vec<String> = db
        .read(|c| {
            let mut st = c.prepare("select path from held_copy")?;
            Ok(st
                .query_map([], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .await
        .map_err(internal)?;
    let drop: Vec<String> = rows
        .into_iter()
        .filter(|p| removed.iter().any(|r| r == Path::new(p)) || !Path::new(p).is_file())
        .collect();
    if drop.is_empty() {
        return Ok(());
    }
    db.write(
        TxMeta::new("hub", Class::System, "graph/privacy"),
        move |tx| {
            for p in &drop {
                tx.sql()
                    .execute("delete from held_copy where path = ?1", [p])?;
            }
            Ok(())
        },
    )
    .await
    .map_err(internal)
}

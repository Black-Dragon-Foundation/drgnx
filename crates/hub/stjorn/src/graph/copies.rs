//! The copies a revoke found still holding excised text (backups, set-aside copies): `held_copy` rows, written by
//! `norn::privacy::apply` where it found them, so every `graph/privacy` answer offers them again, a restart included,
//! until they are deleted or gone.

use norn::store::CoordDb;
use std::path::{Path, PathBuf};
use urdr::graph::{Class, TxMeta};

fn internal(e: impl std::fmt::Display) -> villa::Error {
    villa::Error::internal(format!("held copies: {e}"))
}

/// Where the copy of the row PATH is now: itself, a file or the folder of a search that failed, or its place in a folder
/// that a stopped removal renamed. None: nothing is left of it.
async fn now_at(path: PathBuf) -> Option<PathBuf> {
    if eitri::fs::present_async(&path).await {
        return Some(path);
    }
    let going = runstav::stores::while_removed(&path)?;
    eitri::fs::present_async(&going).await.then_some(going)
}

/// The copies still held, by where each is now (a row of which nothing is left is no copy).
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
    let mut held = Vec::new();
    for p in rows {
        held.extend(now_at(PathBuf::from(p)).await);
    }
    Ok(held)
}

/// The rows of REMOVED (the copies the user's command deleted) and of every copy of which nothing is left, dropped.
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
    let mut drop: Vec<String> = Vec::new();
    for p in rows {
        if removed.iter().any(|r| r == Path::new(&p)) || now_at(PathBuf::from(&p)).await.is_none() {
            drop.push(p);
        }
    }
    if drop.is_empty() {
        return Ok(());
    }
    db.write(
        TxMeta::new("hub", Class::System, "graph/privacy"),
        move |tx| {
            for p in &drop {
                norn::privacy::forget_held_copy(tx, p)?;
            }
            Ok(())
        },
    )
    .await
    .map_err(internal)
}

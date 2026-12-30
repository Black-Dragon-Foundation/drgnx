//! What an undo or a take-back is about to write, kept in the list before the file is written.  A hub that ends between
//! the write and the entry of its operation finds it, and writes the entry then: a changed file is never without its
//! operation and its take-back.

use super::show::{disk, hex};
use crate::ops::{Data, Ops, PathChange};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// A file as it is after the write.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Wrote {
    pub path: String,
    /// The id of its bytes; none: there is no file.
    pub hash: Option<String>,
    /// For a change of the permissions: the bits that it gets.
    pub mode: Option<u32>,
}

impl Wrote {
    pub(super) fn new(path: &str, hash: Option<String>, mode: Option<u32>) -> Wrote {
        Wrote {
            path: path.to_owned(),
            hash,
            mode,
        }
    }
}

/// One write that goes on.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Intent {
    /// A take-back, not an undo.
    pub back: bool,
    pub session: String,
    /// The tree with the file as it was before.
    pub before: String,
    pub changes: Vec<PathChange>,
    pub data: Data,
    pub wrote: Vec<Wrote>,
    /// The sessions whose agents hear of it, and the files that they hear of.
    pub tell: Vec<String>,
    pub names: Vec<String>,
}

/// Whether the disk has W.  A file that cannot be read does not.
async fn is_written(checkout: &Path, w: &Wrote) -> villa::Result<bool> {
    let Ok(bytes) = disk(checkout, &w.path).await else {
        return Ok(false);
    };
    if bytes.map(|b| hex(eitri::safe::id(&b))) != w.hash {
        return Ok(false);
    }
    let Some(mode) = w.mode else {
        return Ok(true);
    };
    let at = checkout.join(&w.path);
    let now = crate::clock::blocking(move |b| {
        eitri::fs::metadata(b, &at)
            .ok()
            .map(|m| m.permissions().mode())
    })
    .await?;
    Ok(now.is_some_and(|now| (now & 0o111 != 0) == (mode & 0o111 != 0)))
}

impl Ops {
    /// Keeps INTENT of a write in CHECKOUT, before the write.
    pub(super) async fn intend(&self, checkout: &Path, intent: &Intent) -> villa::Result<i64> {
        let at = checkout.to_string_lossy().into_owned();
        let data = serde_json::to_string(intent)
            .map_err(|e| villa::Error::internal(format!("an intent: {e}")))?;
        self.put(move |c| {
            c.execute(
                "insert into intent(checkout, data) values (?1, ?2)",
                (at, data),
            )?;
            Ok(c.last_insert_rowid())
        })
        .await
    }

    /// The write of the intent ID did not happen.
    pub(super) async fn drop_intent(&self, id: i64) -> villa::Result<()> {
        self.put(move |c| {
            c.execute("delete from intent where id = ?1", [id])?;
            Ok(())
        })
        .await
    }

    /// The files of the intent ID are written: the entry of its operation, which ends the intent, and who hears of it.
    pub(super) async fn finish(
        &self,
        id: i64,
        checkout: &Path,
        intent: &Intent,
    ) -> villa::Result<i64> {
        #[cfg(test)]
        if self.no_entry.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(villa::Error::io("the test ends the hub here"));
        }
        let after = self.take_tree(checkout, &intent.session, "after").await?;
        let op = self
            .entry(
                if intent.back { "takeback" } else { "undo" },
                checkout,
                &intent.session,
                (Some(intent.before.clone()), Some(after)),
                intent.changes.clone(),
                (intent.data.clone(), Some(id)),
            )
            .await?;
        let of = match (intent.back, intent.data.run) {
            (true, _) => intent.data.of as u64,
            (false, run) if run > 0 => run as u64,
            (false, _) => op as u64,
        };
        for sid in &intent.tell {
            match intent.back {
                true => self.tell_back(sid, of, &intent.names).await?,
                false => self.tell(sid, of, &intent.names).await?,
            }
        }
        Ok(op)
    }

    /// The intents of CHECKOUT that no job ended, so the hub or the write failed in between: each gets its entry when
    /// the disk has all its files, and goes when not.  Answers the paths of the entries.  The caller is a job of the
    /// list's writer.
    pub(crate) async fn finish_left(&self, checkout: &Path) -> villa::Result<BTreeSet<String>> {
        let at = checkout.to_string_lossy().into_owned();
        let left: Vec<(i64, String)> = self
            .read(move |c| {
                let mut st =
                    c.prepare("select id, data from intent where checkout = ?1 order by id")?;
                let rows = st
                    .query_map([at], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .await?;
        let mut done = BTreeSet::new();
        for (id, data) in left {
            let Ok(intent) = serde_json::from_str::<Intent>(&data) else {
                self.drop_intent(id).await?;
                continue;
            };
            let mut all = true;
            for w in &intent.wrote {
                all &= is_written(checkout, w).await?;
            }
            if !all {
                self.drop_intent(id).await?;
                continue;
            }
            match self.finish(id, checkout, &intent).await {
                Ok(_) => done.extend(intent.changes.iter().map(|c| c.path.clone())),
                Err(e) => tracing::warn!("an undo has no entry yet: {}", e.message()),
            }
        }
        Ok(done)
    }
}

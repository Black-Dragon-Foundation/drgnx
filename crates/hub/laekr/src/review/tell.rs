//! What the next message to a session tells its agent of the user's undos: names only, no text.  The hub owns the
//! entries; each is told once, and a take-back removes what was not told yet.

use super::Shown;
use crate::ops::Ops;
use runstav::methods::review::Telling;
use std::path::PathBuf;

/// One entry: an undo of files, or a take-back of one that the agent heard of.  Its `id` names the undo and which of the
/// two it is, so it never names another entry later: a session keeps the ids that a message of it told.
struct Untold {
    id: u64,
    names: Vec<String>,
    back: bool,
}

impl Ops {
    async fn untold(&self, sid: &str) -> villa::Result<Vec<Untold>> {
        let sid = sid.to_owned();
        self.read(move |c| {
            let mut st = c.prepare(
                "select operation * 2 + back, names, back from untold where session = ?1 order by id limit 1000",
            )?;
            let rows = st
                .query_map([sid], |r| {
                    Ok(Untold {
                        id: r.get::<_, i64>(0)? as u64,
                        names: serde_json::from_str(&r.get::<_, String>(1)?).unwrap_or_default(),
                        back: r.get::<_, i64>(2)? != 0,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
    }

    async fn add_untold(
        &self,
        sid: &str,
        operation: u64,
        names: &[String],
        back: bool,
    ) -> villa::Result<()> {
        let names = serde_json::to_string(names)
            .map_err(|e| villa::Error::internal(format!("names: {e}")))?;
        let (sid, operation) = (sid.to_owned(), operation as i64);
        self.put(move |c| {
            c.execute(
                "insert into untold(session, operation, names, back) values (?1, ?2, ?3, ?4)",
                (sid, operation, names, i64::from(back)),
            )?;
            Ok(())
        })
        .await
    }

    /// The agent of SID is to hear of the undo OPERATION of NAMES.
    pub(crate) async fn tell(
        &self,
        sid: &str,
        operation: u64,
        names: &[String],
    ) -> villa::Result<()> {
        self.add_untold(sid, operation, names, false).await
    }

    /// The undo OPERATION was taken back: what was not told is not told; what was told is told to be back.
    pub(crate) async fn tell_back(
        &self,
        sid: &str,
        operation: u64,
        names: &[String],
    ) -> villa::Result<()> {
        let (of, op) = (sid.to_owned(), operation as i64);
        let removed = self
            .put(move |c| {
                Ok(c.execute(
                    "delete from untold where session = ?1 and operation = ?2 and back = 0",
                    (of, op),
                )?)
            })
            .await?;
        if removed == 0 {
            self.add_untold(sid, operation, names, true).await?;
        }
        Ok(())
    }

    /// Removes the entries IDS of SID: they were told, or the user took them away.
    pub(crate) async fn told_entries(&self, sid: &str, ids: Vec<u64>) -> villa::Result<bool> {
        let sid = sid.to_owned();
        let n = self
            .put(move |c| {
                let mut n = 0;
                for id in ids {
                    n += c.execute(
                        "delete from untold where operation * 2 + back = ?1 and session = ?2",
                        (id as i64, &sid),
                    )?;
                }
                Ok(n)
            })
            .await?;
        Ok(n > 0)
    }
}

/// The line of SID: each name asked of `files/private` at this moment.
pub(super) async fn telling(ops: &Ops, front: &dyn Shown, sid: &str) -> villa::Result<Telling> {
    let untold = ops.untold(sid).await?;
    let checkout = ops.checkout_of(sid).await?.unwrap_or_else(PathBuf::new);
    let mut paths: Vec<String> = Vec::new();
    for name in untold.iter().flat_map(|u| &u.names) {
        if !paths.contains(name) {
            paths.push(name.clone());
        }
    }
    let private = super::private(front, &checkout, &paths).await?;
    let mut names: Vec<String> = Vec::new();
    for (path, private) in paths.into_iter().zip(private) {
        let name = if private {
            "a private file".to_owned()
        } else {
            path
        };
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names.truncate(1000);
    Ok(Telling {
        entries: untold.iter().map(|u| u.id).collect(),
        names,
        put_back: !untold.is_empty() && untold.iter().all(|u| u.back),
    })
}

pub(super) async fn untell(ops: &Ops, sid: &str, entries: Vec<u64>) -> villa::Result<bool> {
    let changed = ops.told_entries(sid, entries).await?;
    if changed {
        ops.told_of_session(sid).await?;
    }
    Ok(changed)
}

/// The note that goes before the next message to SID, and the entries that it tells; none when there is nothing.
/// The caller removes them with [`sent`] once the message is taken.
pub async fn note(
    ops: &Ops,
    front: &dyn Shown,
    sid: &str,
) -> villa::Result<Option<(Vec<u64>, String)>> {
    let line = telling(ops, front, sid).await?;
    if line.entries.is_empty() {
        return Ok(None);
    }
    let untold = ops.untold(sid).await?;
    let mut text = String::new();
    if untold.iter().any(|u| !u.back) {
        text.push_str("The user undid your changes to these files: ");
    } else {
        text.push_str("The user put your changes to these files back: ");
    }
    text.push_str(&line.names.join(", "));
    text.push_str(". Read them again before you change them.");
    if untold.iter().any(|u| u.back) && untold.iter().any(|u| !u.back) {
        text.push_str(" Some of the undone changes are back.");
    }
    Ok(Some((line.entries, text)))
}

/// The message that told the entries IDS of SID was taken.
pub async fn sent(ops: &Ops, sid: &str, ids: Vec<u64>) -> villa::Result<()> {
    if ops.told_entries(sid, ids).await? {
        ops.told_of_session(sid).await?;
    }
    Ok(())
}

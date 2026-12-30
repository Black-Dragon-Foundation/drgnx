//! What the review and the undo ask of the list, and what they write into it besides the files' entries.

use super::parts::{Content, MODE};
use super::record::Data;
use super::{Ops, content_at, store};
use runstav::methods::review::{LineRange, ReviewWriter};
use std::path::Path;
use std::sync::Arc;

/// One file of an undo or a take-back, for a text that goes everywhere.
pub(crate) struct CopyOf {
    pub op: i64,
    pub checkout: String,
    pub path: String,
    pub before: Option<String>,
    pub data: Data,
}

/// One file of one undo.
#[derive(Clone, Debug)]
pub struct Undone {
    pub id: u64,
    pub run: Option<u64>,
    pub checkout: String,
    pub session: String,
    pub path: String,
    pub at: f64,
    pub mode: u32,
    pub before: Option<String>,
    pub data: Data,
    pub writers: Vec<ReviewWriter>,
    /// The lines of the text before the undo that it took.
    pub lines: Vec<LineRange>,
}

impl Ops {
    /// What changed in CHECKOUT with no call since the last state, written into the list.  The caller is a job of the
    /// list's writer ([`Ops::turn`]).
    pub(crate) async fn look_held(&self, checkout: &Path, sid: &str) -> villa::Result<()> {
        let tree = self.take_tree(checkout, sid, "look").await?;
        self.observed(checkout, sid, &tree).await
    }

    pub(crate) async fn look(self: &Arc<Self>, checkout: &Path, sid: &str) -> villa::Result<()> {
        let (checkout, sid) = (checkout.to_path_buf(), sid.to_owned());
        self.turn(move |ops| async move { ops.look_held(&checkout, &sid).await })
            .await
    }

    /// The newest operation: the version that an answer was calculated at.
    pub async fn version(&self) -> villa::Result<u64> {
        let n: i64 = self
            .read(|c| Ok(c.query_row("select coalesce(max(id), 0) from op", [], |r| r.get(0))?))
            .await?;
        Ok(n.max(0) as u64)
    }

    /// The commands that SID ran in the step, the turn or the session.
    pub(crate) async fn commands(
        &self,
        sid: &str,
        turn: Option<u64>,
        entry: Option<u64>,
    ) -> villa::Result<u32> {
        let sid = sid.to_owned();
        let (turn, entry) = (turn.map(|t| t as i64), entry.map(|e| e as i64));
        self.read(move |c| {
            Ok(c.query_row(
                "select count(*) from op where session = ?1 and kind = 'call' and data like '%\"command\":true%'
                 and (?2 is null or turn = ?2) and (?3 is null or entry = ?3)",
                (sid, turn, entry),
                |r| r.get(0),
            )?)
        })
        .await
    }

    /// Removes the Keep KEEP; false when there is none.
    pub(crate) async fn unkeep(&self, keep: u64) -> villa::Result<bool> {
        let id = i64::try_from(keep).unwrap_or(0);
        let rows: Vec<(String, String)> = self
            .read(move |c| {
                let mut st = c.prepare(
                    "select op.checkout, path.path from op join path on path.op = op.id
                     where op.id = ?1 and op.kind = 'keep'",
                )?;
                let rows = st
                    .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .await?;
        let Some((checkout, _)) = rows.first().cloned() else {
            return Ok(false);
        };
        self.put(move |c| {
            c.execute("delete from path where op = ?1", [id])?;
            c.execute("delete from op where id = ?1", [id])?;
            Ok(())
        })
        .await?;
        let paths: Vec<String> = rows.into_iter().map(|(_, p)| p).collect();
        self.changed(Path::new(&checkout), &paths, vec![keep.to_string()])
            .await?;
        Ok(true)
    }

    /// Each undone file, the newest first.
    pub(crate) async fn undos(&self) -> villa::Result<Vec<Undone>> {
        self.written_back("undo").await
    }

    /// Each write of the operations of KIND (`undo`, `takeback`), the newest first.
    pub(crate) async fn written_back(&self, kind: &'static str) -> villa::Result<Vec<Undone>> {
        self.read(move |c| {
            let mut st = c.prepare(
                "select op.id, op.checkout, op.session, path.path, op.ended, path.from_mode, op.before, op.data
                 from op join path on path.op = op.id where op.kind = ?1 order by op.id desc, path.path",
            )?;
            let rows = st
                .query_map([kind], |r| {
                    let data: Data =
                        serde_json::from_str(&r.get::<_, String>(7)?).unwrap_or_default();
                    let session: String = r.get(2)?;
                    Ok(Undone {
                        id: r.get::<_, i64>(0)? as u64,
                        run: u64::try_from(data.run).ok().filter(|r| *r > 0),
                        checkout: r.get(1)?,
                        path: r.get(3)?,
                        at: r.get(4)?,
                        mode: r.get(5)?,
                        before: r.get(6)?,
                        writers: vec![match kind {
                            "undo" => ReviewWriter::Agent {
                                session: session.clone(),
                                name: data.of_agent.clone().unwrap_or_default(),
                            },
                            _ => ReviewWriter::You,
                        }],
                        lines: data
                            .edits
                            .iter()
                            .map(|&(start, end, _, _)| LineRange { start, end })
                            .filter(|r| *r != MODE)
                            .collect(),
                        session,
                        data,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
    }

    /// Each file of each undo and take-back: its operation, checkout, path, the tree with the text before, and what
    /// the list says of it.
    pub(crate) async fn copies(&self) -> villa::Result<Vec<CopyOf>> {
        self.read(|c| {
            let mut st = c.prepare(
                "select op.id, op.checkout, path.path, op.before, op.data
                 from op join path on path.op = op.id where op.kind in ('undo', 'takeback')",
            )?;
            let rows = st
                .query_map([], |r| {
                    Ok(CopyOf {
                        op: r.get(0)?,
                        checkout: r.get(1)?,
                        path: r.get(2)?,
                        before: r.get(3)?,
                        data: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_default(),
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .await
    }

    /// The operations OPS keep no text of their file any more: no line that they replaced, no kept text, and so no
    /// take-back.  The old cells are overwritten and the log of the database is cut.
    pub(crate) async fn forget_lines(&self, ops: Vec<i64>) -> villa::Result<()> {
        self.put(move |c| {
            c.pragma_update(None, "secure_delete", "ON")?;
            for op in ops {
                c.execute(
                    "update op set data = json_set(data, '$.replaced', json('[]'), '$.not_kept', json('true'),
                     '$.no_copy', json('true')) where id = ?1",
                    [op],
                )?;
            }
            Ok(())
        })
        .await?;
        if !self.db.checkpoint_truncate().await.map_err(store)? {
            return Err(villa::Error::io(
                "operations.db: a reader holds the old pages; try again",
            ));
        }
        Ok(())
    }

    /// The file of UNDO as it was before it.
    pub(crate) async fn before(&self, checkout: &Path, undo: &Undone) -> villa::Result<Content> {
        let (trees, wt, undo) = (self.trees.clone(), checkout.to_path_buf(), undo.clone());
        crate::clock::blocking(move |b| {
            content_at(
                b,
                &trees,
                &wt,
                undo.before.as_deref(),
                undo.mode,
                &undo.path,
            )
        })
        .await
    }
}

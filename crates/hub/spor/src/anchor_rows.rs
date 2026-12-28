//! The rows that say where typed text of an editor's journal lands: `journal_base` (one for each `Base` record that the
//! intake took) and `on_disk` (the versions of a document whose text was on disk).

use std::path::{Path, PathBuf};

use skra::{DocId, EventId, JournalPos, StreamId, Version};

use crate::db;
use crate::store::Store;
use crate::stream_state::{id_str, parse_id, parse_version, version_json};

/// A row of `journal_base`: one for each `Base` record of an editor's journal that the intake took.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalBase {
    pub segment: u32,
    pub offset: u64,
    pub hash: [u8; 32],
    pub stream: StreamId,
    /// The stream's document that the events after the `Base` are of; the journal names it by the editor's id.
    pub stream_doc: DocId,
    /// The version that the typed events after the `Base` stand on; none: the hub has no version with the text.
    pub anchor: Option<Version>,
    /// Why the document's text is not known; none: it is.
    pub why: Option<String>,
    /// Events taken under this `Base` are in no saved file.
    pub unsaved: bool,
    /// The file's path below its project; none: it has none.
    pub rel: Option<PathBuf>,
    /// An event of the journal that the stream does not have: an event that names it stands on `anchor` instead.
    pub replaces: Option<EventId>,
}

/// A row of `on_disk`: a version of a document whose text was on disk, with the hash of that text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OnDisk {
    pub hash: [u8; 32],
    pub version: Version,
}

/// A version as a row holds it (a JSON list of `writer:seq`).
fn read_version(text: &str) -> villa::Result<Version> {
    serde_json::from_str(text)
        .ok()
        .and_then(|v| parse_version(&v))
        .ok_or_else(|| villa::Error::invalid("a version in streams.db does not read"))
}

impl Store {
    /// The `journal_base` rows of the journal of `doc` in `root`, in journal order.
    pub fn journal_bases(&self, root: &Path, doc: DocId) -> villa::Result<Vec<JournalBase>> {
        let mut st = self
            .owned
            .conn()
            .prepare(
                "select segment, offset, hash, stream, anchor, why, unsaved, rel, replaces, stream_doc from journal_base \
                 where root = ?1 and doc = ?2 order by segment, offset",
            )
            .map_err(db)?;
        let rows = st
            .query_map((root.to_string_lossy().as_ref(), doc.0 as i64), |r| {
                Ok((
                    r.get::<_, u32>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, [u8; 32]>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, bool>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, Option<String>>(8)?,
                    r.get::<_, i64>(9)?,
                ))
            })
            .map_err(db)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db)?;
        rows.into_iter()
            .map(
                |(segment, offset, hash, stream, anchor, why, unsaved, rel, replaces, of)| {
                    Ok(JournalBase {
                        segment,
                        offset: offset as u64,
                        hash,
                        stream: StreamId(stream as u64),
                        stream_doc: DocId(of as u64),
                        anchor: anchor.as_deref().map(read_version).transpose()?,
                        why,
                        unsaved,
                        rel: rel.map(PathBuf::from),
                        replaces: replaces.as_deref().and_then(parse_id),
                    })
                },
            )
            .collect()
    }

    /// The text of the document that the journal of `doc` in `root` is of is not known, with why.  It stays until
    /// [`Store::known_again`]: a later `Base` of the journal does not end it.
    pub fn mark_unknown(&mut self, root: &Path, doc: DocId, why: &str) -> villa::Result<()> {
        self.owned
            .conn()
            .execute(
                "insert or replace into unknown(root, doc, why) values (?1, ?2, ?3)",
                (root.to_string_lossy().as_ref(), doc.0 as i64, why),
            )
            .map_err(db)?;
        Ok(())
    }

    /// Whether the journal of `doc` in `root` has a mark that no save ended.
    pub fn marked(&mut self, root: &Path, doc: DocId) -> villa::Result<bool> {
        self.owned
            .conn()
            .query_row(
                "select exists(select 1 from unknown where root = ?1 and doc = ?2)",
                (root.to_string_lossy().as_ref(), doc.0 as i64),
                |r| r.get(0),
            )
            .map_err(db)
    }

    /// A save of the journal of `doc` in `root` gave the hub the file's text: the mark ends.
    pub fn known_again(&mut self, root: &Path, doc: DocId) -> villa::Result<()> {
        self.owned
            .conn()
            .execute(
                "delete from unknown where root = ?1 and doc = ?2",
                (root.to_string_lossy().as_ref(), doc.0 as i64),
            )
            .map_err(db)?;
        Ok(())
    }

    /// Writes the row of one `Base` (the same record again replaces its row).
    pub fn put_journal_base(
        &mut self,
        root: &Path,
        doc: DocId,
        row: &JournalBase,
    ) -> villa::Result<()> {
        self.owned
            .conn()
            .execute(
                "insert or replace into journal_base(root, doc, segment, offset, hash, stream, anchor, why, unsaved, \
                 rel, replaces, stream_doc) values (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                (
                    root.to_string_lossy().as_ref(),
                    doc.0 as i64,
                    row.segment,
                    row.offset as i64,
                    row.hash,
                    row.stream.0 as i64,
                    row.anchor.as_ref().map(|v| version_json(v).to_string()),
                    row.why.as_deref(),
                    row.unsaved,
                    row.rel.as_ref().map(|p| p.to_string_lossy().into_owned()),
                    row.replaces.as_ref().map(id_str),
                    row.stream_doc.0 as i64,
                ),
            )
            .map_err(db)?;
        Ok(())
    }

    /// Drops the [`crate::UNASKED`] row of the journal of `doc` in `root`.
    pub fn drop_unasked(&mut self, root: &Path, doc: DocId) -> villa::Result<()> {
        self.owned
            .conn()
            .execute(
                "delete from journal_base where root = ?1 and doc = ?2 and why like ?3",
                (
                    root.to_string_lossy().as_ref(),
                    doc.0 as i64,
                    format!("{}%", crate::UNASKED),
                ),
            )
            .map_err(db)?;
        Ok(())
    }

    /// Drops the rows at or after `from` in the journal of `doc` in `root`: the row that is put at `from` next is the
    /// newest one. A journal that was made again starts at a lower place than the rows of the one before it.
    pub fn drop_journal_bases_from(
        &mut self,
        root: &Path,
        doc: DocId,
        from: JournalPos,
    ) -> villa::Result<()> {
        self.owned
            .conn()
            .execute(
                "delete from journal_base where root = ?1 and doc = ?2 and (segment, offset) >= (?3, ?4)",
                (
                    root.to_string_lossy().as_ref(),
                    doc.0 as i64,
                    from.segment,
                    from.offset as i64,
                ),
            )
            .map_err(db)?;
        Ok(())
    }
    /// The stream `s` took the file at `rel` from the disk: the text that a withheld row of it stood for is there now.
    /// The row stays as the place in the journal, with no version, so typing on it stays out of the stream.
    pub fn disk_taken(&mut self, s: StreamId, rel: &Path) -> villa::Result<()> {
        self.owned
            .conn()
            .execute(
                "update journal_base set why = null where stream = ?1 and rel = ?2 and why like ?3",
                (
                    s.0 as i64,
                    rel.to_string_lossy().into_owned(),
                    format!("{}%", crate::WITHHELD),
                ),
            )
            .map_err(db)?;
        Ok(())
    }
    /// Removes the rows of records before `pos` (the journal is taken past them), but the newest row, which the events
    /// after it stand on, and a withheld row with no version of the file after it: the reads hang on that one.
    pub fn prune_journal_bases(
        &mut self,
        root: &Path,
        doc: DocId,
        pos: JournalPos,
    ) -> villa::Result<()> {
        let rows = self.journal_bases(root, doc)?;
        let newest = rows.len().saturating_sub(1);
        // of the withheld rows with no version after them, the newest alone stays. Its `unsaved` is what the journal said
        // at its pass, over all the typing so far, so the older ones carry nothing that it does not.
        let version = |r: &JournalBase| r.why.is_none() && r.anchor.is_some();
        let kept = rows
            .iter()
            .rposition(|r| {
                r.why
                    .as_deref()
                    .is_some_and(|w| w.starts_with(crate::WITHHELD))
            })
            .filter(|&i| !rows[i..].iter().any(version));
        for (i, row) in rows[..newest].iter().enumerate() {
            if Some(i) == kept {
                continue;
            }
            if (row.segment, row.offset) < (pos.segment, pos.offset) {
                self.owned
                    .conn()
                    .execute(
                        "delete from journal_base where root = ?1 and doc = ?2 and segment = ?3 and offset = ?4",
                        (
                            root.to_string_lossy().as_ref(),
                            doc.0 as i64,
                            row.segment,
                            row.offset as i64,
                        ),
                    )
                    .map_err(db)?;
            }
        }
        Ok(())
    }

    /// The versions of `doc` in `stream` whose text was on disk, the oldest first.
    pub fn on_disk(&self, stream: StreamId, doc: DocId) -> villa::Result<Vec<OnDisk>> {
        let mut st = self
            .owned
            .conn()
            .prepare("select hash, version from on_disk where stream = ?1 and doc = ?2 order by n")
            .map_err(db)?;
        let rows = st
            .query_map((stream.0 as i64, doc.0 as i64), |r| {
                Ok((r.get::<_, [u8; 32]>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(db)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(db)?;
        rows.into_iter()
            .map(|(hash, version)| {
                Ok(OnDisk {
                    hash,
                    version: read_version(&version)?,
                })
            })
            .collect()
    }

    /// The version of `doc` that a change of its file to `new` (none: the file is gone) starts from, so that what the
    /// writer did not have stays beside its change: the newest one when it has that text already; else the version that
    /// was on disk last (the stream's own row, or the row of the stream it was forked from when the fork has that
    /// version); else the newest.
    pub fn disk_base(
        &mut self,
        b: &saman::Blocking,
        stream: StreamId,
        doc: DocId,
        new: Option<&[char]>,
    ) -> villa::Result<Version> {
        let newest = self.stream_version(b, stream)?;
        let now = self.doc_at_any(b, stream, doc, &newest)?;
        if new == Some(&now.text[..]) {
            return Ok(Version::of(now.parents));
        }
        if let Some(row) = self.on_disk(stream, doc)?.pop() {
            return Ok(row.version);
        }
        if let Some(parent) = self.stream(stream)?.parent
            && let Some(row) = self.on_disk(parent, doc)?.pop()
            && self.doc_at_any(b, stream, doc, &row.version).is_ok()
        {
            return Ok(row.version);
        }
        Ok(newest)
    }

    /// `version` of `doc` had the text with `hash` on disk: the newest such row, once.
    pub fn put_on_disk(&mut self, stream: StreamId, doc: DocId, row: &OnDisk) -> villa::Result<()> {
        if self.on_disk(stream, doc)?.last() == Some(row) {
            return Ok(());
        }
        self.owned
            .conn()
            .execute(
                "insert into on_disk(stream, doc, n, hash, version) values (?1, ?2, \
                 (select coalesce(max(n), 0) + 1 from on_disk where stream = ?1 and doc = ?2), ?3, ?4)",
                (
                    stream.0 as i64,
                    doc.0 as i64,
                    row.hash,
                    version_json(&row.version).to_string(),
                ),
            )
            .map_err(db)?;
        Ok(())
    }
}

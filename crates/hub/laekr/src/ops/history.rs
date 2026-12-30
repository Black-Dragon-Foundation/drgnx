//! One file's history out of the list, and its parts.

use super::Ops;
use super::parts::{self, Content, Entry, MODE, Parts};
use super::record::{Data, TEXT_LIMIT, proof_of};
use eykt::snapshot;
use runstav::methods::review::{LaterChange, LineRange, ReviewProof, ReviewWriter};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// What a tree holds at PATH, which it has with MODE (0: not there); with no tree it is not known.
pub fn content_at(
    b: &saman::Blocking,
    trees: &Path,
    checkout: &Path,
    tree: Option<&str>,
    mode: u32,
    path: &str,
) -> Content {
    let Some(tree) = tree else {
        return Content::Unknown;
    };
    if mode == 0 {
        return Content::Absent;
    }
    let id = || snapshot::blob_id(b, trees, checkout, tree, path).unwrap_or_default();
    if mode == 0o160000 {
        let id = id();
        return match snapshot::no_copy(&id) {
            Some(snapshot::NoCopy::Secret) => Content::Secret(id.into()),
            Some(snapshot::NoCopy::KeptOut) => Content::Unknown,
            None if id.is_empty() => Content::Unknown,
            None => Content::Whole(format!("{mode:o}:{id}").into()),
        };
    }
    let whole = || Content::Whole(format!("{mode:o}:{}", id()).into());
    if mode != 0o100644 && mode != 0o100755 {
        return whole();
    }
    match snapshot::blob(b, trees, checkout, tree, path) {
        Ok(bytes) => text_of(bytes).unwrap_or_else(whole),
        Err(_) => Content::Unknown,
    }
}

/// The blobs that one read brought, by tree and path.
type Held = HashMap<(String, String), (String, Vec<u8>)>;

/// [`content_at`], out of HELD where it has the blob.
fn held_content(
    b: &saman::Blocking,
    (trees, checkout): (&Path, &Path),
    held: &Held,
    tree: Option<&str>,
    mode: u32,
    path: &str,
) -> Content {
    let found = tree.and_then(|t| held.get(&(t.to_owned(), path.to_owned())));
    let Some((id, bytes)) = found.filter(|_| mode != 0) else {
        return content_at(b, trees, checkout, tree, mode, path);
    };
    let whole = || Content::Whole(format!("{mode:o}:{id}").into());
    if mode != 0o100644 && mode != 0o100755 {
        return whole();
    }
    text_of(bytes.clone()).unwrap_or_else(whole)
}

/// The blobs of all that ROWS can ask for, by one read.
fn read_held(
    b: &saman::Blocking,
    trees: &Path,
    checkout: &Path,
    rows: &[Vec<Row>],
) -> villa::Result<Held> {
    let mut wanted: std::collections::BTreeSet<(&str, &str)> = Default::default();
    for rows in rows {
        if let Some(r) = rows.first()
            && let Some(tree) = &r.op.before
            && r.from_mode != 0
            && r.from_mode != 0o160000
        {
            wanted.insert((tree, &r.path));
        }
        for r in rows {
            if let Some(tree) = &r.op.after
                && r.proof != ReviewProof::NoState
                && r.to_mode != 0
                && r.to_mode != 0o160000
            {
                wanted.insert((tree, &r.path));
            }
        }
    }
    let wanted: Vec<(&str, &str)> = wanted.into_iter().collect();
    let found = snapshot::blobs(b, trees, checkout, &wanted)?;
    Ok(wanted
        .into_iter()
        .zip(found)
        .filter_map(|((tree, path), found)| Some(((tree.to_owned(), path.to_owned()), found?)))
        .collect())
}

/// BYTES as a text that is compared by lines; none when it is binary or over the limit.
pub(crate) fn text_of(bytes: Vec<u8>) -> Option<Content> {
    if bytes.len() > TEXT_LIMIT || bytes.contains(&0) {
        return None;
    }
    String::from_utf8(bytes)
        .ok()
        .map(|t| Content::Text(t.into()))
}

/// One operation, as a history names it.
#[derive(Clone, Debug)]
pub struct OpInfo {
    pub id: u64,
    pub kind: String,
    pub session: String,
    pub name: String,
    pub turn: u64,
    pub entry: u64,
    pub at: f64,
    pub ended: f64,
    pub before: Option<String>,
    pub after: Option<String>,
    pub data: Data,
}

impl OpInfo {
    /// What names an undo: its running undo, else itself.
    pub fn undo_id(&self) -> u64 {
        match u64::try_from(self.data.run) {
            Ok(run) if run > 0 => run,
            _ => self.id,
        }
    }

    pub fn writer(&self) -> ReviewWriter {
        if let Some(writer) = &self.data.writer {
            return writer.clone();
        }
        match self.kind.as_str() {
            "call" => ReviewWriter::Agent {
                session: self.session.clone(),
                name: self.name.clone(),
            },
            "outside" => ReviewWriter::Outside,
            _ => ReviewWriter::You,
        }
    }
}

/// A path's row of one operation.
#[derive(Clone, Debug)]
struct Row {
    op: OpInfo,
    path: String,
    from_path: Option<String>,
    from_mode: u32,
    to_mode: u32,
    proof: ReviewProof,
}

/// The history of one file.
#[derive(Clone, Debug)]
pub struct FileHistory {
    /// The file before the first operation.
    pub initial: Content,
    pub entries: Vec<Entry>,
    pub ops: HashMap<u64, OpInfo>,
    /// The path that the file had before an operation renamed it, the first one.
    pub renamed_from: Option<String>,
    /// The bits of the file before the first operation and after the last one.
    pub first_mode: u32,
    pub last_mode: u32,
}

impl FileHistory {
    pub fn parts(&self, chosen: &dyn Fn(&OpInfo) -> bool) -> Parts {
        parts::parts(&self.initial, &self.entries, &|op| {
            self.ops.get(&op).is_some_and(chosen)
        })
    }

    /// Who deleted the file after a change of SID's calls, when SID did not: an undo does not bring it back.
    pub fn deleted_later(&self, sid: &str) -> Option<ReviewWriter> {
        let mine = |op: u64| {
            let of = self.ops.get(&op);
            of.is_some_and(|o| o.kind == "call" && o.session == sid)
        };
        let mut changes = self.entries.iter().rev().filter(|e| {
            // a Keep writes nothing
            !matches!(e, Entry::Keep { .. })
        });
        let Some(Entry::Change(last)) = changes.next() else {
            return None;
        };
        let before = changes.any(|e| matches!(e, Entry::Change(c) if mine(c.op)));
        if last.after != Content::Absent || mine(last.op) || !before {
            return None;
        }
        self.ops.get(&last.op).map(OpInfo::writer)
    }

    /// The first place that an operation which is not CHOSEN changed after the first chosen one, away from each of the
    /// chosen PARTS.
    pub fn later(&self, parts: &Parts, chosen: &dyn Fn(&OpInfo) -> bool) -> Option<LaterChange> {
        let first = self
            .ops
            .values()
            .filter(|o| chosen(o))
            .map(|o| o.id)
            .min()?;
        let after = self.parts(&|o| {
            o.id > first && !chosen(o) && matches!(o.kind.as_str(), "call" | "save" | "outside")
        });
        let apart = |a: LineRange, b: LineRange| a.end < b.start || b.end < a.start;
        after
            .parts
            .iter()
            .filter(|p| p.open() && p.now != MODE)
            .filter(|p| parts.parts.iter().all(|c| apart(p.now, c.now)))
            .find_map(|p| {
                Some(LaterChange {
                    line: p.now.start + 1,
                    by: p.writers.last()?.clone(),
                })
            })
    }
}

fn rows(c: &urdr::Connection, checkout: &str, path: &str) -> urdr::Result<Vec<Row>> {
    let mut st = c.prepare(
        "select op.id, op.kind, op.session, op.name, op.turn, op.entry, op.at, op.ended, op.before, op.after, op.data,
                path.path, path.from_path, path.from_mode, path.to_mode, path.proof
         from path join op on op.id = path.op
         where op.checkout = ?1 and path.path = ?2 and op.state = 'closed' order by op.ended, op.id",
    )?;
    let rows = st
        .query_map((checkout, path), |r| {
            Ok(Row {
                op: OpInfo {
                    id: r.get::<_, i64>(0)? as u64,
                    kind: r.get(1)?,
                    session: r.get(2)?,
                    name: r.get(3)?,
                    turn: r.get::<_, i64>(4)? as u64,
                    entry: r.get::<_, i64>(5)? as u64,
                    at: r.get(6)?,
                    ended: r.get(7)?,
                    before: r.get(8)?,
                    after: r.get(9)?,
                    data: serde_json::from_str(&r.get::<_, String>(10)?).unwrap_or_default(),
                },
                path: r.get(11)?,
                from_path: r.get(12)?,
                from_mode: r.get(13)?,
                to_mode: r.get(14)?,
                proof: proof_of(&r.get::<_, String>(15)?),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// The rows of PATH, with those of the paths that it had before.
fn chain(c: &urdr::Connection, checkout: &str, path: &str) -> urdr::Result<Vec<Row>> {
    let mut out = rows(c, checkout, path)?;
    // the newest rename to a path says which path's rows come before it
    let mut at = out.iter().rposition(|r| r.from_path.is_some());
    let mut seen = vec![path.to_owned()];
    while let Some(i) = at {
        let Some((from, when, id)) = out
            .get(i)
            .and_then(|r| Some((r.from_path.clone()?, r.op.ended, r.op.id)))
        else {
            break;
        };
        if seen.contains(&from) {
            break;
        }
        seen.push(from.clone());
        let earlier: Vec<Row> = rows(c, checkout, &from)?
            .into_iter()
            .filter(|r| (r.op.ended, r.op.id) < (when, id))
            .collect();
        at = earlier.iter().rposition(|r| r.from_path.is_some());
        let later = out.split_off(i);
        out = earlier;
        out.extend(later);
    }
    Ok(out)
}

fn entry(row: &Row, after: Content, maybe: Vec<(ReviewWriter, u64)>) -> Entry {
    let range = |start, end| LineRange { start, end };
    let data = &row.op.data;
    let edits = || {
        data.edits
            .iter()
            .map(|&(a, b, c, d)| (range(a, b), range(c, d)))
            .collect()
    };
    match row.op.kind.as_str() {
        "keep" => Entry::Keep {
            op: row.op.id,
            lines: data.lines.iter().map(|&(a, b)| range(a, b)).collect(),
        },
        "undo" => Entry::Undo {
            op: row.op.undo_id(),
            edits: edits(),
            after,
            of_agent: data.of_agent.clone(),
            session: row.op.session.clone(),
        },
        "takeback" => Entry::TakeBack {
            op: row.op.id,
            of: data.of.max(0) as u64,
            edits: edits(),
            after,
        },
        _ => {
            let regular = |mode| mode == 0o100644 || mode == 0o100755;
            let mode =
                (regular(row.from_mode) && regular(row.to_mode) && row.from_mode != row.to_mode)
                    .then_some((row.from_mode & 0o777, row.to_mode & 0o777));
            let mut maybe = maybe;
            for (path, writer) in &data.saved {
                if *path == row.path {
                    maybe.push((writer.clone(), row.op.id));
                }
            }
            Entry::Change(parts::Change {
                op: row.op.id,
                writers: vec![row.op.writer()],
                proof: row.proof,
                after,
                maybe,
                mode,
            })
        }
    }
}

impl Ops {
    /// The history of PATH in CHECKOUT.
    pub async fn history(&self, checkout: &Path, path: &str) -> villa::Result<FileHistory> {
        self.histories(checkout, vec![path.to_owned()])
            .await?
            .pop()
            .ok_or_else(|| villa::Error::internal("no history"))
    }

    /// The history of each of PATHS in CHECKOUT, in their order.  All their texts come out of one read of the states,
    /// and nothing is held after the answer.
    pub async fn histories(
        &self,
        checkout: &Path,
        paths: Vec<String>,
    ) -> villa::Result<Vec<FileHistory>> {
        let (at, asked) = (checkout.to_string_lossy().into_owned(), paths.clone());
        let rows = self
            .read(move |c| {
                asked
                    .iter()
                    .map(|p| chain(c, &at, p))
                    .collect::<Result<Vec<_>, _>>()
            })
            .await?;
        let (trees, wt): (_, PathBuf) = (self.trees.clone(), checkout.to_path_buf());
        crate::clock::blocking(move |b| -> villa::Result<Vec<FileHistory>> {
            let held = read_held(b, &trees, &wt, &rows)?;
            Ok(paths
                .into_iter()
                .zip(rows)
                .map(|(name, rows)| built(b, (&trees, &wt), &held, name, rows))
                .collect())
        })
        .await?
    }
}

/// The history of the file NAME out of its ROWS.
fn built(
    b: &saman::Blocking,
    at: (&Path, &Path),
    held: &Held,
    name: String,
    rows: Vec<Row>,
) -> FileHistory {
    let first = rows.first();
    // a text with a secret has no copy in a tree: where the disk still has it, that is where it is read
    let on_disk = |content: Content, path: &str| match &content {
        Content::Secret(id) => eitri::fs::read(b, at.1.join(path))
            .ok()
            .filter(|bytes| *snapshot::secret_entry(bytes) == **id)
            .and_then(text_of)
            .unwrap_or(content),
        _ => content,
    };
    let initial = first.map_or(Content::Absent, |r| {
        let held = held_content(b, at, held, r.op.before.as_deref(), r.from_mode, &r.path);
        on_disk(held, &r.path)
    });
    let entries = rows
        .iter()
        .map(|r| {
            let after = match r.proof {
                ReviewProof::NoState => Content::Unknown,
                _ => on_disk(
                    held_content(b, at, held, r.op.after.as_deref(), r.to_mode, &r.path),
                    &r.path,
                ),
            };
            let maybe = match r.proof {
                ReviewProof::During => rows
                    .iter()
                    .filter(|o| {
                        o.op.kind == "call"
                            && o.op.session != r.op.session
                            && o.op.at < r.op.ended
                            && o.op.ended > r.op.at
                    })
                    .map(|o| (o.op.writer(), o.op.id))
                    .collect(),
                _ => Vec::new(),
            };
            entry(r, after, maybe)
        })
        .collect();
    FileHistory {
        initial,
        entries,
        renamed_from: rows
            .iter()
            .filter_map(|r| r.from_path.clone())
            .next()
            .filter(|f| *f != name),
        first_mode: first.map_or(0, |r| r.from_mode),
        last_mode: rows.last().map_or(0, |r| r.to_mode),
        ops: rows.into_iter().map(|r| (r.op.id, r.op)).collect(),
    }
}

impl Ops {
    /// The parts of PATH that are SID's and are not reviewed.
    pub(super) async fn open_parts(
        &self,
        checkout: &Path,
        sid: &str,
        path: &str,
    ) -> villa::Result<i64> {
        let history = self.history(checkout, path).await?;
        if history.deleted_later(sid).is_some() {
            return Ok(0);
        }
        let parts = history.parts(&|op| op.kind == "call" && op.session == sid);
        Ok(parts.parts.iter().filter(|p| p.open()).count() as i64)
    }

    /// The checkout that SID's calls wrote in, the newest.
    pub async fn checkout_of(&self, sid: &str) -> villa::Result<Option<PathBuf>> {
        let sid = sid.to_owned();
        self.read(move |c| {
            let mut st = c.prepare(
                "select checkout from op where session = ?1 and kind = 'call' order by id desc limit 1",
            )?;
            let mut rows = st.query_map([sid], |r| r.get::<_, String>(0))?;
            Ok(rows.next().transpose()?.map(PathBuf::from))
        })
        .await
    }

    /// The paths that changed in the time of SID's calls in CHECKOUT with no step that names them: the changes from
    /// outside between its first call and its last one, and the first ones seen after it.
    pub(crate) async fn unnamed(&self, sid: &str, checkout: &Path) -> villa::Result<Vec<String>> {
        let (sid, at) = (sid.to_owned(), checkout.to_string_lossy().into_owned());
        self.read(move |c| {
            let mut st = c.prepare(
                "with calls as (select min(id) as first, max(id) as last from op
                     where session = ?1 and checkout = ?2 and kind = 'call')
                 select distinct path.path from path join op on op.id = path.op, calls
                 where op.checkout = ?2 and op.kind = 'outside' and op.id > calls.first
                 and (op.id < calls.last or op.id = (select min(id) from op
                     where checkout = ?2 and kind = 'outside' and id > calls.last))",
            )?;
            let paths = st
                .query_map((sid, at), |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(paths)
        })
        .await
    }

    /// The paths that SID's calls changed in CHECKOUT, by name; with TURN or ENTRY only those of it.
    pub async fn paths_of(
        &self,
        sid: &str,
        checkout: &Path,
        turn: Option<u64>,
        entry: Option<u64>,
    ) -> villa::Result<Vec<String>> {
        let (sid, at) = (sid.to_owned(), checkout.to_string_lossy().into_owned());
        let turn = turn.map(|t| t as i64);
        let call = entry.map(|e| e as i64);
        self.read(move |c| {
            let mut st = c.prepare(
                "select distinct path.path from path join op on op.id = path.op
                 where op.session = ?1 and op.checkout = ?2 and op.kind = 'call' and op.state = 'closed'
                 and (?3 is null or op.turn = ?3) and (?4 is null or op.entry = ?4)
                 and path.path not in (select from_path from path join op on op.id = path.op
                     where op.session = ?1 and op.kind = 'call' and from_path is not null)
                 order by path.path",
            )?;
            let paths = st
                .query_map((sid, at, turn, call), |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(paths)
        })
        .await
    }
}

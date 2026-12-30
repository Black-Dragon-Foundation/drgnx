//! Keep, undo and take-back.  A file is written only over the text that the caller saw, after a copy of the whole file
//! is in the list, and through the safe write.

use super::intent::{Intent, Wrote};
use super::show::{choose, disk, hex, look};
use super::{Shown, private};
use crate::ops::parts::{self, Content, Entry, MODE, Old, Part, Parts};
use crate::ops::{Data, FileHistory, Ops, PathChange, Undone};
use runstav::methods::review::{
    FileRefusal, KeepParams, Kept, LineRange, NoCopyReason, NoUndo, ReviewItem, ReviewProof,
    ReviewUndoParams, UndoAnswer, UndoChoice,
};
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Why a file was left as it is.
type Outcome<T> = villa::Result<Result<T, NoUndo>>;

/// The parts of ITEM, each of them as the caller named it, and open.
fn named<'a>(computed: &'a Parts, items: &[LineRange]) -> Option<Vec<&'a Part>> {
    items
        .iter()
        .map(|r| computed.parts.iter().find(|p| p.open() && p.now == *r))
        .collect()
}

fn hash_of(bytes: Option<&[u8]>) -> Option<String> {
    bytes.map(|b| hex(eitri::safe::id(b)))
}

/// The permission bits of the file at PATH now.
async fn mode_of(path: PathBuf) -> villa::Result<Option<u32>> {
    crate::clock::blocking(move |b| {
        eitri::fs::metadata(b, &path)
            .ok()
            .map(|m| m.permissions().mode() & 0o777)
    })
    .await
}

/// One write of one file of CHECKOUT, over the text with the id of SEEN.
async fn write(
    checkout: &Path,
    path: &str,
    seen: Option<Vec<u8>>,
    new: Option<Vec<u8>>,
    mode: Option<u32>,
) -> Outcome<()> {
    let (root, at) = (checkout.to_path_buf(), checkout.join(path));
    let op = format!("review-{}", (crate::clock::wall_secs() * 1e6) as u64);
    crate::clock::blocking(move |b| {
        if new.is_some()
            && let Some(folder) = at.parent()
            && let Err(e) = eitri::fs::create_dir_all(b, folder)
        {
            return Err(refusal_of(e.kind(), e.to_string()));
        }
        let request = eitri::safe::Request {
            path: &at,
            expected: seen.as_deref().map(eitri::safe::id),
            new: new.as_deref(),
            mode,
            op: &op,
            root: Some(&root),
        };
        match eitri::safe::write(b, &request) {
            Ok(done) => {
                let (_, kept) = done.into_parts();
                if let Some(note) = eitri::safe::kept_note(&kept) {
                    tracing::warn!("an undo of {}: {note}", at.display());
                }
                Ok(())
            }
            Err(r) => Err(match r.why {
                eitri::safe::Why::OpenForWriting => NoUndo::OpenForWriting,
                eitri::safe::Why::Io(kind) => refusal_of(kind, r.to_string()),
                _ => NoUndo::Changed,
            }),
        }
    })
    .await
}

fn refusal_of(kind: std::io::ErrorKind, text: String) -> NoUndo {
    match kind {
        std::io::ErrorKind::PermissionDenied => NoUndo::NoPermission,
        _ => NoUndo::Io { text },
    }
}

/// What one undo takes of one file.
pub(super) struct Want<'a> {
    pub sid: &'a str,
    pub item: &'a ReviewItem,
    pub also: &'a [u64],
    /// The running undo, 0 for one of the review.
    pub run: u64,
    /// Which operations the caller's parts were calculated from: the card's choice, or the review's whole session.
    pub choice: &'a UndoChoice,
    pub private: bool,
}

/// Whether the disk has what NOW, the last state of HISTORY's file, says: BYTES, or the target of a link.  Bytes are
/// compared, not lines.  None when the list does not know the state.
pub(super) async fn recorded(
    ops: &Ops,
    checkout: &Path,
    path: &str,
    history: &FileHistory,
    now: &Content,
    bytes: &Option<Vec<u8>>,
) -> villa::Result<Option<bool>> {
    // the disk was asked for this text when the history was read, and it has another one
    if matches!(now, Content::Secret(_)) {
        return Ok(Some(false));
    }
    let Some(put) = put_of(ops, checkout, path, history, now).await? else {
        return Ok(None);
    };
    Ok(Some(
        put.bytes == *bytes
            && (bytes.is_none() || put.link == is_link(checkout.join(path)).await?),
    ))
}

/// Why a file that [`recorded`] does not know as NOW is left: the disk still has the text with a secret of which no
/// state has a copy (binary or over the limit, so it is not read as a text), an open step keeps the list from reading
/// it, or it changed this moment.
pub(super) async fn why_newer(
    ops: &Ops,
    checkout: &Path,
    now: &Content,
    bytes: &Option<Vec<u8>>,
) -> villa::Result<NoUndo> {
    if let (Content::Secret(id), Some(bytes)) = (now, bytes)
        && *eykt::snapshot::secret_entry(bytes) == **id
    {
        return Ok(NoUndo::SecretText);
    }
    Ok(match ops.step_runs(checkout).await? {
        true => NoUndo::StepRuns,
        false => NoUndo::Changed,
    })
}

/// The history and the parts of one file, when the caller saw the text that is there now, and the list's last state
/// of it is that text.
async fn seen_now(
    ops: &Ops,
    checkout: &Path,
    sid: &str,
    choice: &UndoChoice,
    item: &ReviewItem,
) -> Outcome<(FileHistory, Parts, Option<Vec<u8>>)> {
    ops.look_held(checkout, sid).await?;
    let bytes = disk(checkout, &item.path).await?;
    if hash_of(bytes.as_deref()) != item.hash {
        return Ok(Err(NoUndo::Changed));
    }
    let history = ops.history(checkout, &item.path).await?;
    let computed = history.parts(&choose(sid, choice.clone()));
    // a part that has no state from before is refused for that, and nothing is written over it
    let undoable = computed
        .parts
        .iter()
        .filter(|p| p.open() && item.parts.contains(&p.now))
        .all(Part::undoable);
    let same = recorded(ops, checkout, &item.path, &history, &computed.now, &bytes).await?;
    let why = match same {
        Some(true) => None,
        Some(false) if undoable => Some(why_newer(ops, checkout, &computed.now, &bytes).await?),
        // a change of the permissions writes the bytes that are there
        None if undoable && item.parts.iter().any(|r| *r != MODE) => Some(NoUndo::NoState),
        _ => None,
    };
    match why {
        Some(why) => Ok(Err(why)),
        None => Ok(Ok((history, computed, bytes))),
    }
}

fn row(path: &str, from: (u32, String), to: (u32, String)) -> PathChange {
    PathChange {
        path: path.to_owned(),
        from_path: None,
        from_mode: from.0,
        to_mode: to.0,
        from_blob: from.1,
        to_blob: to.1,
        proof: ReviewProof::Recorded,
    }
}

fn git_mode(bytes: Option<&[u8]>, mode: Option<u32>) -> u32 {
    match (bytes, mode) {
        (None, _) => 0,
        (Some(_), Some(m)) if m & 0o100 != 0 => 0o100755,
        _ => 0o100644,
    }
}

async fn is_link(path: PathBuf) -> villa::Result<bool> {
    crate::clock::blocking(move |b| eitri::fs::is_symlink(b, &path)).await
}

/// What the file holds after a write: bytes of a file, or the target of a link.
#[derive(Clone, Default)]
pub(super) struct Put {
    pub bytes: Option<Vec<u8>>,
    pub link: bool,
}

impl Put {
    fn file(bytes: Option<Vec<u8>>) -> Put {
        Put { bytes, link: false }
    }

    fn git_mode(&self, mode: Option<u32>) -> u32 {
        match (&self.bytes, self.link) {
            (Some(_), true) => 0o120000,
            (bytes, _) => git_mode(bytes.as_deref(), mode),
        }
    }
}

/// What a content of HISTORY's file puts back, out of the states when it is no text; none when no state has it.
async fn put_of(
    ops: &Ops,
    checkout: &Path,
    path: &str,
    history: &FileHistory,
    content: &Content,
) -> villa::Result<Option<Put>> {
    let id = match content {
        Content::Absent => return Ok(Some(Put::file(None))),
        Content::Text(t) => return Ok(Some(Put::file(Some(t.as_bytes().to_vec())))),
        Content::Unknown | Content::Secret(_) => return Ok(None),
        Content::Whole(id) => id.clone(),
    };
    let link = id.starts_with("120000:");
    let mut names = vec![path.to_owned()];
    names.extend(history.renamed_from.clone());
    let trees: Vec<String> = history
        .ops
        .values()
        .flat_map(|op| [op.before.clone(), op.after.clone()])
        .flatten()
        .collect();
    let (at, wt) = (ops.trees().clone(), checkout.to_path_buf());
    let bytes = crate::clock::blocking(move |b| {
        let blob = id.split_once(':').map(|(_, blob)| blob.to_owned())?;
        trees.iter().find_map(|tree| {
            let name = names.iter().find(|name| {
                eykt::snapshot::blob_id(b, &at, &wt, tree, name).is_some_and(|held| held == blob)
            })?;
            eykt::snapshot::blob(b, &at, &wt, tree, name).ok()
        })
    })
    .await?;
    Ok(bytes.map(|bytes| Put {
        bytes: Some(bytes),
        link,
    }))
}

/// PUT goes to TO, which must be free, and FROM, which has the text SEEN, goes.  When FROM cannot go, TO goes again,
/// so that nothing has changed.
async fn move_name(
    checkout: &Path,
    (to, from): (&str, &str),
    seen: Option<Vec<u8>>,
    put: Put,
    mode: Option<u32>,
) -> Outcome<()> {
    let made = put.bytes.clone();
    if let Err(why) = place(checkout, to, None, put, mode).await? {
        return Ok(Err(match why {
            NoUndo::Changed => NoUndo::PlaceTaken,
            other => other,
        }));
    }
    if let Err(why) = place(checkout, from, seen, Put::default(), None).await? {
        if let Err(again) = place(checkout, to, made, Put::default(), None).await? {
            tracing::warn!("a copy stays at {to}: {again:?}");
        }
        return Ok(Err(why));
    }
    Ok(Ok(()))
}

/// Writes PUT over the file or the link at PATH, which has the text SEEN. MODE: the permission bits to give it.  A
/// write that fails leaves what stood there.
pub(super) async fn place(
    checkout: &Path,
    path: &str,
    seen: Option<Vec<u8>>,
    put: Put,
    mode: Option<u32>,
) -> Outcome<()> {
    let at = checkout.join(path);
    if !put.link && !is_link(at.clone()).await? {
        return write(checkout, path, seen, put.bytes, mode).await;
    }
    // a link is not written through: the new one, or the file, takes its place in one step
    if disk(checkout, path).await? != seen {
        return Ok(Err(NoUndo::Changed));
    }
    let (root, rel, there) = (checkout.to_path_buf(), PathBuf::from(path), seen.is_some());
    let done = crate::clock::blocking(move |b| {
        let Some(bytes) = &put.bytes else {
            return match there {
                true => eitri::fs::remove_file(b, &at),
                false => Ok(()),
            };
        };
        if let Some(folder) = at.parent() {
            eitri::fs::create_dir_all(b, folder)?;
        }
        // where nothing stands, what came in the meantime stays
        if !there {
            return eitri::fs::symlink(b, std::ffi::OsStr::from_bytes(bytes), &at);
        }
        let dir = eitri::fs::open(b, &root)?;
        match put.link {
            true => eitri::symlink_beneath(b, dir.as_fd(), &rel, bytes),
            false => eitri::write_regular(b, dir.as_fd(), &rel, bytes, mode.unwrap_or(0o666)),
        }
        .map_err(std::io::Error::other)
    })
    .await?;
    Ok(done.map_err(|e| refusal_of(e.kind(), e.to_string())))
}

/// The state of the folder that holds the copy of PATH as it is (BYTES), made before a write over it and pinned, so no
/// limit removes it.  NEEDED: the write takes text that is not the chosen agent's alone.  A text with a password or a
/// key is not kept, so such a write is refused.
async fn copy(
    ops: &Ops,
    checkout: &Path,
    sid: &str,
    path: &str,
    bytes: Option<&[u8]>,
    needed: bool,
) -> Outcome<String> {
    let secret = bytes.is_some_and(stig::secret::content);
    if secret && needed {
        return Ok(Err(NoUndo::SecretText));
    }
    let tree = ops.take_tree(checkout, sid, "copy").await?;
    // no state has a copy of a text with a secret: a write that needs none goes on
    if let Some(bytes) = bytes.filter(|_| !secret) {
        let (trees, wt, tree_, path_) = (
            ops.trees().clone(),
            checkout.to_path_buf(),
            tree.clone(),
            path.to_owned(),
        );
        let held = crate::clock::blocking(move |b| {
            eykt::snapshot::blob(b, &trees, &wt, &tree_, &path_).ok()
        })
        .await?;
        if held.as_deref() != Some(bytes) {
            return Ok(Err(NoUndo::NoCopy {
                reason: match stig::secret::named(path) {
                    true => NoCopyReason::SecretFile,
                    false => NoCopyReason::IgnoreRule,
                },
            }));
        }
    }
    if !secret {
        let n = ops.number("copy").await?;
        let (trees, wt, tree_) = (ops.trees().clone(), checkout.to_path_buf(), tree.clone());
        let kept = crate::clock::blocking(move |b| {
            eykt::snapshot::keep(b, &trees, &wt, &format!("refs/drgnx/kept/c{n}"), &tree_)
        })
        .await?;
        if let Err(e) = kept {
            return Ok(Err(NoUndo::Io {
                text: format!("the copy could not be kept: {}", e.message()),
            }));
        }
    }
    Ok(Ok(tree))
}

/// The turns of SID whose changes of this file the TAKEN parts hold lines of.
fn turns_of(history: &FileHistory, sid: &str, taken: &[&Part]) -> Vec<u64> {
    let mut turns: Vec<u64> = history
        .ops
        .values()
        .filter(|op| op.kind == "call" && op.session == sid)
        .map(|op| op.turn)
        .collect();
    turns.sort_unstable();
    turns.dedup();
    turns.retain(|&turn| {
        let of_turn = history.parts(&choose(sid, UndoChoice::Turn { turn }));
        of_turn.parts.iter().any(|part| {
            taken.iter().any(|t| {
                t.now == part.now || (t.now.start < part.now.end && part.now.start < t.now.end)
            })
        })
    });
    turns
}

/// The lines RANGE of CONTENT, each with its line break.
fn cut(content: &Content, range: LineRange) -> Vec<String> {
    super::show::lines(content)
        .into_iter()
        .take(range.end as usize)
        .skip(range.start as usize)
        .collect()
}

/// Undoes the parts of one file that WANT names, as the list's writer.  Answers the operation.
pub(super) async fn undo_one(ops: &Ops, checkout: &Path, want: &Want<'_>) -> Outcome<i64> {
    let item = want.item;
    if want.private {
        return Ok(Err(NoUndo::Private));
    }
    let (history, computed, bytes) =
        match seen_now(ops, checkout, want.sid, want.choice, item).await? {
            Ok(seen) => seen,
            Err(why) => return Ok(Err(why)),
        };
    if let Some(by) = history.deleted_later(want.sid) {
        return Ok(Err(NoUndo::DeletedLater { by }));
    }
    let Some(taken) = named(&computed, &item.parts) else {
        return Ok(Err(NoUndo::Changed));
    };
    if taken
        .iter()
        .any(|p| p.mixed && !p.also.iter().all(|a| want.also.contains(a)))
    {
        return Ok(Err(NoUndo::NewWriter));
    }
    let rename = history
        .renamed_from
        .clone()
        .filter(|_| item.name == Some(true));
    if taken.is_empty() && rename.is_none() {
        return Ok(Err(NoUndo::Changed));
    }
    let lost = || Err(super::show::no_undo(&item.path, &taken, false).unwrap_or(NoUndo::NoState));
    let Some((after, edits)) = parts::undone(&computed.now, &taken) else {
        return Ok(lost());
    };
    let was_link = is_link(checkout.join(&item.path)).await?;
    let new = if taken.iter().all(|p| p.now == MODE) {
        Put {
            bytes: bytes.clone(),
            link: was_link,
        }
    } else {
        match put_of(ops, checkout, &item.path, &history, &after).await? {
            Some(put) => put,
            None => return Ok(lost()),
        }
    };
    let mode_part = taken.iter().find_map(|p| match p.old {
        Old::Mode { old, new } => Some((new, old)),
        _ => None,
    });
    let whole = taken.iter().any(|p| matches!(p.old, Old::File(_)));
    let replaced: Vec<Vec<String>> = edits
        .iter()
        .filter(|(a, _)| *a != MODE && !whole)
        .map(|(a, _)| cut(&computed.now, *a))
        .collect();
    let at = checkout.join(&item.path);
    let now_mode = mode_of(at).await?;
    let old_mode = Some(history.first_mode & 0o777).filter(|m| *m != 0);
    let set_mode = mode_part
        .map(|(_, back)| back)
        .or(old_mode.filter(|_| bytes.is_none()));
    // a kept copy is needed when text goes that is not the chosen agent's for certain
    let needed = taken
        .iter()
        .any(|p| p.mixed || p.proof == ReviewProof::During);
    let tree = match copy(
        ops,
        checkout,
        want.sid,
        &item.path,
        bytes.as_deref(),
        needed,
    )
    .await?
    {
        Ok(tree) => tree,
        Err(why) => return Ok(Err(why)),
    };
    let from = (
        Put {
            bytes: bytes.clone(),
            link: was_link,
        }
        .git_mode(now_mode),
        String::new(),
    );
    let to = (new.git_mode(set_mode.or(now_mode)), String::new());
    let new_hash = hash_of(new.bytes.as_deref());
    let new_mode = mode_part.map(|(_, back)| back);
    let (changes, wrote) = match &rename {
        Some(old) => (
            vec![
                row(&item.path, from, (0, String::new())),
                row(old, (0, String::new()), to),
            ],
            vec![
                Wrote::new(old, new_hash, new_mode),
                Wrote::new(&item.path, None, None),
            ],
        ),
        None => (
            vec![row(&item.path, from, to)],
            vec![Wrote::new(&item.path, new_hash, new_mode)],
        ),
    };
    let mut sessions: Vec<String> = Vec::new();
    let mut of_agent = None;
    for w in taken.iter().flat_map(|p| &p.writers) {
        if let runstav::methods::review::ReviewWriter::Agent { session, name } = w {
            if session == want.sid {
                of_agent = Some(name.clone());
            }
            if !sessions.contains(session) {
                sessions.push(session.clone());
            }
        }
    }
    if sessions.is_empty() {
        sessions.push(want.sid.to_owned());
    }
    // a secret is never copied into the list
    let not_kept = match whole {
        true => bytes.as_deref().is_some_and(stig::secret::content),
        false => replaced
            .iter()
            .any(|lines| stig::secret::content(lines.concat().as_bytes())),
    };
    let data = Data {
        edits: edits
            .iter()
            .map(|(a, b)| (a.start, a.end, b.start, b.end))
            .collect(),
        replaced: match not_kept {
            true => Vec::new(),
            false => replaced,
        },
        not_kept,
        of_agent,
        run: i64::try_from(want.run).unwrap_or(0),
        sessions: sessions.clone(),
        whole,
        no_copy: bytes.as_deref().is_some_and(stig::secret::content),
        mode: mode_part,
        moved: rename.clone().map(|old| (item.path.clone(), old)),
        turns: turns_of(&history, want.sid, &taken),
        ..Data::default()
    };
    let mut names = vec![item.path.clone()];
    names.extend(rename.clone());
    let intent = Intent {
        back: false,
        session: want.sid.to_owned(),
        before: tree,
        changes,
        data,
        wrote,
        tell: sessions,
        names,
    };
    let held = ops.intend(checkout, &intent).await?;
    let written = match &rename {
        // the name goes back: the old path must be free; then the new path goes
        Some(old) => {
            let mode = set_mode.or(now_mode);
            move_name(checkout, (old, &item.path), bytes.clone(), new, mode).await?
        }
        None => place(checkout, &item.path, bytes.clone(), new, set_mode).await?,
    };
    if let Err(why) = written {
        ops.drop_intent(held).await?;
        return Ok(Err(why));
    }
    Ok(Ok(ops.finish(held, checkout, &intent).await?))
}

fn refused(path: &str, why: NoUndo) -> FileRefusal {
    FileRefusal {
        path: path.to_owned(),
        refused: why,
    }
}

pub(super) async fn undo(
    ops: &Arc<Ops>,
    front: &dyn Shown,
    p: ReviewUndoParams,
) -> villa::Result<UndoAnswer> {
    let sid = p.session.as_str().to_owned();
    let Some(checkout) = look(ops, &sid).await? else {
        return Err(villa::Error::not_found("this session changed no file"));
    };
    let mut items = vec![ReviewItem {
        path: p.path,
        hash: p.hash,
        parts: p.parts,
        name: p.name,
    }];
    items.extend(p.with);
    let paths: Vec<String> = items.iter().map(|i| i.path.clone()).collect();
    let private = private(front, &checkout, &paths).await?;
    let mut answer = UndoAnswer {
        operation: None,
        refused: Vec::new(),
        ask: Vec::new(),
    };
    let also = p.also;
    ops.turn(move |ops| async move {
        for (item, private) in items.iter().zip(private) {
            let want = Want {
                sid: &sid,
                item,
                also: &also,
                run: 0,
                choice: &UndoChoice::Session,
                private,
            };
            match undo_one(&ops, &checkout, &want).await? {
                Ok(id) => {
                    answer.operation.get_or_insert(id as u64);
                }
                Err(why) => answer.refused.push(refused(&item.path, why)),
            }
        }
        Ok(answer)
    })
    .await
}

pub(super) async fn keep(ops: &Arc<Ops>, p: &KeepParams) -> villa::Result<Kept> {
    let sid = p.session.as_str().to_owned();
    let Some(checkout) = look(ops, &sid).await? else {
        return Err(villa::Error::not_found("this session changed no file"));
    };
    let items = p.items.clone();
    ops.turn(move |ops| async move { keep_held(&ops, &checkout, &sid, &items).await })
        .await
}

/// The Keep, as the writer.
async fn keep_held(
    ops: &Ops,
    checkout: &Path,
    sid: &str,
    items: &[ReviewItem],
) -> villa::Result<Kept> {
    let mut kept = Kept {
        keep: None,
        refused: Vec::new(),
    };
    for item in items {
        let (history, computed, bytes) =
            match seen_now(ops, checkout, sid, &UndoChoice::Session, item).await? {
                Ok(seen) => seen,
                Err(why) => {
                    kept.refused.push(refused(&item.path, why));
                    continue;
                }
            };
        if named(&computed, &item.parts).is_none() || item.parts.is_empty() {
            kept.refused.push(refused(&item.path, NoUndo::Changed));
            continue;
        }
        let mode = git_mode(bytes.as_deref(), Some(history.last_mode & 0o777));
        let data = Data {
            lines: item.parts.iter().map(|r| (r.start, r.end)).collect(),
            ..Data::default()
        };
        let change = row(&item.path, (mode, String::new()), (mode, String::new()));
        let tree = ops.take_tree(checkout, sid, "keep").await?;
        let id = ops
            .entry(
                "keep",
                checkout,
                sid,
                (Some(tree.clone()), Some(tree)),
                vec![change],
                (data, None),
            )
            .await?;
        kept.keep.get_or_insert(id as u64);
    }
    Ok(kept)
}

pub(super) async fn unkeep(ops: &Arc<Ops>, keep: u64) -> villa::Result<bool> {
    ops.turn(move |ops| async move { ops.unkeep(keep).await })
        .await
}

/// What a take-back of one undone file would do, with the file as it is now.
struct Back {
    /// The path whose lines the undo wrote.
    path: String,
    history: FileHistory,
    now: Content,
    /// Where the lines of each edit are now.
    ranges: Vec<LineRange>,
    /// The operations that changed them since.
    changed: Vec<u64>,
}

/// None when the undo is not there to take back.
async fn back_of(ops: &Ops, checkout: &Path, undo: &Undone) -> villa::Result<Option<Back>> {
    ops.look_held(checkout, &undo.session).await?;
    let path = match &undo.data.moved {
        Some((_, old)) => old.clone(),
        None => undo.path.clone(),
    };
    let history = ops.history(checkout, &path).await?;
    let of = undo.run.unwrap_or(undo.id);
    let Some(at) = history
        .entries
        .iter()
        .position(|e| matches!(e, Entry::Undo { op, .. } if *op == of))
    else {
        return Ok(None);
    };
    let Some(Entry::Undo { after, .. }) = history.entries.get(at) else {
        return Ok(None);
    };
    let mut later = Vec::new();
    let mut mode_changed = None;
    for e in history.entries.iter().skip(at + 1) {
        match e {
            Entry::Change(c) => {
                later.push((c.op, c.after.clone()));
                if c.mode.is_some() {
                    mode_changed = Some(c.op);
                }
            }
            Entry::Undo { op, after, .. } | Entry::TakeBack { op, after, .. } => {
                later.push((*op, after.clone()));
            }
            Entry::Keep { .. } => {}
        }
    }
    let now = later
        .last()
        .map_or_else(|| after.clone(), |(_, c)| c.clone());
    let written: Vec<LineRange> = undo
        .data
        .edits
        .iter()
        .map(|&(_, _, start, end)| LineRange { start, end })
        .filter(|r| *r != MODE)
        .collect();
    let (mut ranges, mut changed) = (Vec::new(), Vec::new());
    if undo.data.whole {
        changed.extend(later.iter().filter(|(_, c)| c != after).map(|(op, _)| *op));
    } else {
        for (range, ops) in parts::follow(after, &later, &written) {
            ranges.push(range);
            changed.extend(ops);
        }
    }
    if undo.data.mode.is_some() {
        changed.extend(mode_changed);
    }
    changed.sort_unstable();
    changed.dedup();
    Ok(Some(Back {
        path,
        now,
        ranges,
        changed,
        history,
    }))
}

/// Takes one undone file back.  ALSO: the changes since the undo that the answer to the question names.
pub(super) async fn back_one(
    ops: &Ops,
    checkout: &Path,
    undo: &Undone,
    also: &[u64],
) -> Outcome<()> {
    if undo.data.not_kept {
        return Ok(Err(NoUndo::NotKept));
    }
    let sid = undo.session.as_str();
    let Some(back) = back_of(ops, checkout, undo).await? else {
        return Ok(Err(NoUndo::Changed));
    };
    // a change that came after the question was not named in it
    if back.changed.iter().any(|c| !also.contains(c)) {
        return Ok(Err(NoUndo::Changed));
    }
    let of = undo.run.unwrap_or(undo.id);
    let bytes = disk(checkout, &back.path).await?;
    let was_link = is_link(checkout.join(&back.path)).await?;
    // the lines below are computed from the list: the disk must have what the list has
    match recorded(ops, checkout, &back.path, &back.history, &back.now, &bytes).await? {
        Some(true) => {}
        Some(false) => return Ok(Err(why_newer(ops, checkout, &back.now, &bytes).await?)),
        None => return Ok(Err(NoUndo::NoState)),
    }
    let line_edits: Vec<&(u32, u32, u32, u32)> = undo
        .data
        .edits
        .iter()
        .filter(|e| {
            LineRange {
                start: e.2,
                end: e.3,
            } != MODE
        })
        .collect();
    let mut edits: Vec<(u32, u32, u32, u32)> = Vec::new();
    let new = if undo.data.whole {
        let before = ops.before(checkout, undo).await?;
        edits.push((0, back.now.len(), 0, before.len()));
        match put_of(ops, checkout, &undo.path, &back.history, &before).await? {
            Some(put) => put,
            None => return Ok(Err(NoUndo::NoState)),
        }
    } else if line_edits.is_empty() {
        Put {
            bytes: bytes.clone(),
            link: was_link,
        }
    } else {
        let now = super::show::lines(&back.now);
        let mut order: Vec<usize> = (0..back.ranges.len()).collect();
        order.sort_by_key(|&i| back.ranges.get(i).map(|r| (r.start, r.end)));
        let (mut out, mut at) = (Vec::new(), 0usize);
        for i in order {
            let Some(range) = back.ranges.get(i) else {
                continue;
            };
            let from = (range.start as usize).max(at);
            let to = (range.end as usize).max(from);
            out.extend(now.iter().take(from).skip(at).cloned());
            let start = out.len() as u32;
            out.extend(undo.data.replaced.get(i).cloned().unwrap_or_default());
            edits.push((from as u32, to as u32, start, out.len() as u32));
            at = to;
        }
        out.extend(now.iter().skip(at).cloned());
        Put::file(Some(out.concat().into_bytes()))
    };
    // the permissions go back to what they were before the undo
    let set_mode = undo.data.mode.map(|(before, _)| before);
    if undo.data.mode.is_some() {
        edits.push((MODE.start, MODE.end, MODE.start, MODE.end));
    }
    let now_mode = mode_of(checkout.join(&back.path)).await?;
    let tree = match copy(
        ops,
        checkout,
        sid,
        &back.path,
        bytes.as_deref(),
        !back.changed.is_empty(),
    )
    .await?
    {
        Ok(tree) => tree,
        Err(why) => return Ok(Err(why)),
    };
    let old_mode = Some(undo.mode & 0o777).filter(|m| *m != 0);
    let from = (
        Put {
            bytes: bytes.clone(),
            link: was_link,
        }
        .git_mode(now_mode),
        String::new(),
    );
    let to = (
        new.git_mode(set_mode.or(now_mode).or(old_mode)),
        String::new(),
    );
    let new_hash = hash_of(new.bytes.as_deref());
    let mut names = vec![back.path.clone()];
    let (changes, wrote) = match &undo.data.moved {
        Some((path, _)) => {
            names.push(path.clone());
            (
                vec![
                    row(&back.path, from, (0, String::new())),
                    row(path, (0, String::new()), to),
                ],
                vec![
                    Wrote::new(path, new_hash, set_mode),
                    Wrote::new(&back.path, None, None),
                ],
            )
        }
        None => (
            vec![row(&back.path, from, to)],
            vec![Wrote::new(&back.path, new_hash, set_mode)],
        ),
    };
    let data = Data {
        edits,
        of: of as i64,
        sessions: undo.data.sessions.clone(),
        asked: !back.changed.is_empty(),
        no_copy: bytes.as_deref().is_some_and(stig::secret::content),
        ..Data::default()
    };
    let intent = Intent {
        back: true,
        session: sid.to_owned(),
        before: tree,
        changes,
        data,
        wrote,
        tell: undo.data.sessions.clone(),
        names,
    };
    let held = ops.intend(checkout, &intent).await?;
    let written = match &undo.data.moved {
        // the name goes forward again: that path must be free
        Some((path, _)) => {
            let mode = set_mode.or(now_mode);
            move_name(checkout, (path, &back.path), bytes.clone(), new, mode).await?
        }
        None => {
            let mode = set_mode.or(old_mode.filter(|_| bytes.is_none()));
            place(checkout, &back.path, bytes.clone(), new, mode).await?
        }
    };
    if let Err(why) = written {
        ops.drop_intent(held).await?;
        return Ok(Err(why));
    }
    ops.finish(held, checkout, &intent).await?;
    Ok(Ok(()))
}

/// Takes the undo OPERATION back: of one file at once, or of each file of a running undo by a run of its own.
pub(super) async fn take_back(
    ops: &Arc<Ops>,
    front: &dyn Shown,
    operation: u64,
    also: &[u64],
) -> villa::Result<UndoAnswer> {
    let also = also.to_vec();
    // private is asked now: a text of a file that is private is not written back
    let mut hidden = Vec::new();
    for undo in ops.undos().await? {
        if undo.id == operation || undo.run == Some(operation) {
            let path = std::slice::from_ref(&undo.path);
            if private(front, &PathBuf::from(&undo.checkout), path).await?[0] {
                hidden.push(undo.id);
            }
        }
    }
    let shared = ops.clone();
    ops.turn(
        move |ops| async move { take_back_held(shared, &ops, operation, &also, &hidden).await },
    )
    .await
}

/// The take-back, as the writer.
async fn take_back_held(
    shared: Arc<Ops>,
    ops: &Ops,
    operation: u64,
    also: &[u64],
    hidden: &[u64],
) -> villa::Result<UndoAnswer> {
    let mut undos: Vec<Undone> = ops
        .undos()
        .await?
        .into_iter()
        .filter(|u| u.id == operation || u.run == Some(operation))
        .collect();
    // a rename has a row for each of its two paths: one of them takes it back
    undos.retain(|u| {
        u.data
            .moved
            .as_ref()
            .is_none_or(|(path, _)| *path == u.path)
    });
    if undos.is_empty() {
        return Err(villa::Error::not_found("there is no such undo"));
    }
    let mut answer = UndoAnswer {
        operation: None,
        refused: Vec::new(),
        ask: Vec::new(),
    };
    // ask about every file before one is written
    for undo in &undos {
        let checkout = PathBuf::from(&undo.checkout);
        // a take-back that will be refused asks nothing
        if !undo.data.not_kept
            && let Some(back) = back_of(ops, &checkout, undo).await?
        {
            answer
                .ask
                .extend(back.changed.iter().copied().filter(|a| !also.contains(a)));
        }
    }
    if !answer.ask.is_empty() {
        answer.ask.sort_unstable();
        answer.ask.dedup();
        return Ok(answer);
    }
    if undos.iter().any(|u| u.run == Some(operation)) {
        let id = super::run::back_start(shared, operation, &undos, also, hidden).await?;
        answer.operation = Some(id);
        return Ok(answer);
    }
    for undo in &undos {
        let checkout = PathBuf::from(&undo.checkout);
        let done = match hidden.contains(&undo.id) {
            true => Err(NoUndo::Private),
            false => back_one(ops, &checkout, undo, also).await?,
        };
        match done {
            Ok(()) => answer.operation = Some(operation),
            Err(why) => answer.refused.push(refused(&undo.path, why)),
        }
    }
    Ok(answer)
}

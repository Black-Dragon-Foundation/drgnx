//! Keep, undo and take-back.  A file is written only over the text that the caller saw, after a copy of the whole file
//! is in the list, and through the safe write.

use super::show::{choose, disk, hex, look};
use super::{Shown, private};
use crate::ops::parts::{self, Content, Old, Part, Parts};
use crate::ops::{Data, FileHistory, OpInfo, Ops, PathChange, Undone};
use runstav::methods::review::{
    FileRefusal, KeepParams, Kept, LineRange, NoCopyReason, NoUndo, PartState, ReviewItem,
    ReviewProof, ReviewUndoParams, UndoAnswer, UndoChoice,
};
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

/// The bytes of a content that can be written back.
fn bytes_of(c: &Content) -> Option<Option<Vec<u8>>> {
    match c {
        Content::Absent => Some(None),
        Content::Text(t) => Some(Some(t.as_bytes().to_vec())),
        Content::Whole(_) | Content::Unknown => None,
    }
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
            mode: if seen.is_none() { mode } else { None },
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

/// The history and the parts of one file, when the caller saw the text that is there now.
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
    Ok(Ok((history, computed, bytes)))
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

/// The state of the folder that holds the copy of PATH as it is (BYTES), before a write over it.
async fn copy(
    ops: &Ops,
    checkout: &Path,
    sid: &str,
    path: &str,
    bytes: Option<&[u8]>,
) -> Outcome<String> {
    let tree = ops.take_tree(checkout, sid, "copy").await?;
    if let Some(bytes) = bytes {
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
    Ok(Ok(tree))
}

/// Pins TREE as the copy of the undo ID, which no limit removes.
async fn pin_copy(ops: &Ops, checkout: &Path, id: i64, tree: String) -> villa::Result<()> {
    let (trees, wt) = (ops.trees().clone(), checkout.to_path_buf());
    crate::clock::blocking(move |b| {
        eykt::snapshot::keep(b, &trees, &wt, &format!("refs/drgnx/kept/op{id}"), &tree)
    })
    .await?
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
    // a whole-file part of a binary file has no text to write
    let new = match (bytes_of(&after), taken.is_empty()) {
        (_, true) => bytes.clone(),
        (Some(new), false) => new,
        (None, false) => return Ok(lost()),
    };
    let replaced: Vec<Vec<String>> = taken
        .iter()
        .map(|p| match p.old {
            Old::File(_) => Vec::new(),
            Old::Lines(_) => super::show::lines(&computed.now)
                .into_iter()
                .take(p.now.end as usize)
                .skip(p.now.start as usize)
                .collect(),
        })
        .collect();
    let at = checkout.join(&item.path);
    let now_mode = mode_of(at).await?;
    let old_mode = Some(history.first_mode & 0o777).filter(|m| *m != 0);
    let tree = match copy(ops, checkout, want.sid, &item.path, bytes.as_deref()).await? {
        Ok(tree) => tree,
        Err(why) => return Ok(Err(why)),
    };
    let mut changes = Vec::new();
    let from = (git_mode(bytes.as_deref(), now_mode), String::new());
    match &rename {
        // the name goes back: the old path must be free; then the new path goes
        Some(old) => {
            if let Err(why) = write(checkout, old, None, new.clone(), now_mode).await? {
                return Ok(Err(match why {
                    NoUndo::Changed => NoUndo::PlaceTaken,
                    other => other,
                }));
            }
            if let Err(why) = write(checkout, &item.path, bytes.clone(), None, None).await? {
                return Ok(Err(why));
            }
            changes.push(row(&item.path, from, (0, String::new())));
            changes.push(row(
                old,
                (0, String::new()),
                (git_mode(new.as_deref(), now_mode), String::new()),
            ));
        }
        None => {
            if let Err(why) =
                write(checkout, &item.path, bytes.clone(), new.clone(), old_mode).await?
            {
                return Ok(Err(why));
            }
            let mode = now_mode.or(old_mode);
            changes.push(row(
                &item.path,
                from,
                (git_mode(new.as_deref(), mode), String::new()),
            ));
        }
    }
    let after_tree = ops.take_tree(checkout, want.sid, "after").await?;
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
    let data = Data {
        edits: edits
            .iter()
            .map(|(a, b)| (a.start, a.end, b.start, b.end))
            .collect(),
        replaced,
        of_agent,
        run: i64::try_from(want.run).unwrap_or(0),
        sessions: sessions.clone(),
        choice: Some(want.choice.clone()),
        ..Data::default()
    };
    let id = ops
        .entry(
            "undo",
            checkout,
            want.sid,
            (Some(tree.clone()), Some(after_tree)),
            changes,
            data,
        )
        .await?;
    pin_copy(ops, checkout, id, tree).await?;
    let mut names = vec![item.path.clone()];
    names.extend(rename);
    let of = if want.run > 0 { want.run } else { id as u64 };
    for sid in sessions {
        ops.tell(&sid, of, &names).await?;
    }
    Ok(Ok(id))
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
                data,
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

/// The operations that UNDO was calculated from.
fn chosen_of(undo: &Undone) -> impl Fn(&OpInfo) -> bool + Send + Sync {
    let choice = undo.data.choice.clone().unwrap_or(UndoChoice::Session);
    choose(&undo.session, choice)
}

/// Takes one undone file back; the lines that changed since are asked about first.
async fn back_one(ops: &Ops, checkout: &Path, undo: &Undone, also: &[u64]) -> Outcome<Vec<u64>> {
    let sid = undo.session.as_str();
    ops.look_held(checkout, sid).await?;
    let bytes = disk(checkout, &undo.path).await?;
    let history = ops.history(checkout, &undo.path).await?;
    let computed = history.parts(&chosen_of(undo));
    let of = undo.run.unwrap_or(undo.id);
    let mine =
        |p: &&Part| matches!(&p.state, PartState::Undone { operation, .. } if *operation == of);
    let mut ask = Vec::new();
    for p in computed.changed_since.iter().filter(mine) {
        ask.extend(p.also.iter().copied().filter(|a| !also.contains(a)));
    }
    if !ask.is_empty() {
        ask.sort_unstable();
        ask.dedup();
        return Ok(Ok(ask));
    }
    let mut undone: Vec<&Part> = computed
        .parts
        .iter()
        .chain(&computed.changed_since)
        .filter(mine)
        .collect();
    if undone.is_empty() {
        return Ok(Err(NoUndo::Changed));
    }
    undone.sort_by_key(|p| p.now.start);
    let (new, edits) = if undone.iter().any(|p| matches!(p.old, Old::File(_))) {
        // the whole file was taken: it comes back as it was
        let before = ops.before(checkout, undo).await?;
        let edit = (0, computed.now.len(), 0, before.len());
        (before, vec![edit])
    } else {
        let now = super::show::lines(&computed.now);
        let (mut out, mut edits, mut at) = (Vec::new(), Vec::new(), 0usize);
        for p in &undone {
            let (from, to) = (p.now.start as usize, p.now.end as usize);
            out.extend(now.iter().take(from).skip(at).cloned());
            let start = out.len() as u32;
            out.extend(undo.data.replaced.get(p.nth).cloned().unwrap_or_default());
            edits.push((p.now.start, p.now.end, start, out.len() as u32));
            at = to;
        }
        out.extend(now.iter().skip(at).cloned());
        (Content::Text(out.concat().into()), edits)
    };
    let Some(new) = bytes_of(&new) else {
        return Ok(Err(NoUndo::NoState));
    };
    let now_mode = mode_of(checkout.join(&undo.path)).await?;
    let tree = match copy(ops, checkout, sid, &undo.path, bytes.as_deref()).await? {
        Ok(tree) => tree,
        Err(why) => return Ok(Err(why)),
    };
    let old_mode = Some(undo.mode & 0o777).filter(|m| *m != 0);
    if let Err(why) = write(checkout, &undo.path, bytes.clone(), new.clone(), old_mode).await? {
        return Ok(Err(why));
    }
    let after = ops.take_tree(checkout, sid, "after").await?;
    let change = row(
        &undo.path,
        (git_mode(bytes.as_deref(), now_mode), String::new()),
        (
            git_mode(new.as_deref(), now_mode.or(old_mode)),
            String::new(),
        ),
    );
    let data = Data {
        edits,
        of: of as i64,
        sessions: undo.data.sessions.clone(),
        ..Data::default()
    };
    ops.entry(
        "takeback",
        checkout,
        sid,
        (Some(tree), Some(after)),
        vec![change],
        data,
    )
    .await?;
    for told in &undo.data.sessions {
        ops.tell_back(told, of, std::slice::from_ref(&undo.path))
            .await?;
    }
    Ok(Ok(Vec::new()))
}

/// Takes the undo OPERATION back: of one file, or of each file of a running undo.
pub(super) async fn take_back(
    ops: &Arc<Ops>,
    operation: u64,
    also: &[u64],
) -> villa::Result<UndoAnswer> {
    let also = also.to_vec();
    ops.turn(move |ops| async move { take_back_held(&ops, operation, &also).await })
        .await
}

/// The take-back, as the writer.
async fn take_back_held(ops: &Ops, operation: u64, also: &[u64]) -> villa::Result<UndoAnswer> {
    let undos: Vec<Undone> = ops
        .undos()
        .await?
        .into_iter()
        .filter(|u| u.id == operation || u.run == Some(operation))
        .collect();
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
        ops.look_held(&checkout, &undo.session).await?;
        let history = ops.history(&checkout, &undo.path).await?;
        let computed = history.parts(&chosen_of(undo));
        let of = undo.run.unwrap_or(undo.id);
        for p in &computed.changed_since {
            if matches!(&p.state, PartState::Undone { operation, .. } if *operation == of) {
                answer
                    .ask
                    .extend(p.also.iter().copied().filter(|a| !also.contains(a)));
            }
        }
    }
    if !answer.ask.is_empty() {
        answer.ask.sort_unstable();
        answer.ask.dedup();
        return Ok(answer);
    }
    for undo in &undos {
        let checkout = PathBuf::from(&undo.checkout);
        match back_one(ops, &checkout, undo, also).await? {
            Ok(_) => answer.operation = Some(operation),
            Err(why) => answer.refused.push(refused(&undo.path, why)),
        }
    }
    if answer.operation.is_some() {
        ops.taken_back(operation).await?;
    }
    Ok(answer)
}

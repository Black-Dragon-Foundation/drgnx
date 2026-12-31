//! The session overlays on the streams service (agent workbench spec §5.3 and §5.4, plan Tasks 9, 10 and 12): the glue
//! between the one state table of `spor::overlay`, the fork's texts, the disk and `hefill::apply`.
//!
//! - An overlay is a fork of the branch's trunk for one `(key, worktree)`. On the first touch of a path, the fork's text is
//!   made equal to the disk's text (and a second document, under [`BASE_DIR`], keeps that text as the base of the file);
//!   `base[path]` in the state is the hash of it. The session's changes are takes of the agent's writer made with
//!   `whole_text_events`.
//! - **One writer of the state:** every change of an overlay's state goes through `Store::overlay_event`. This module sends
//!   events; it keeps no copy of a state.
//! - [`commit`] writes the files and ends the overlay; it does not merge the fork into the trunk by the CRDT (the trunk
//!   takes the disk's text through the disk's outside writer, as for any other write).
//! - No timer: an overlay stays until `commit` or `discard`. The end of its session ([`Service::overlay_session_gone`])
//!   changes nothing and names what stays, so the hub tells the manager.

pub mod check;
pub mod commit;
pub mod door;
pub mod imports;
pub mod moving;
mod proof;
pub mod rename;
pub mod replace;
pub mod serve;
pub mod signature;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hefill::apply::{Change, Outcome, Target};
use hefill::handle::Checkout;
use hrafn::aside::Body;
use hrafn::chunk::ParserSet;
use hrafn::resolve::{ResolveView, Site};
use runstav::methods::files::Privacy;
use serde_json::json;
use skra::{Event, StreamId};
use spor::overlay::{ABSENT, OverlayEvent, OverlayState, text_hash};
use spor::{Cause, Store, TakeFrom};

use self::check::{Changed, Commands, Verdict, check, texts_of};
use self::commit::{Disk, Refusal, Request, git_commit, unsaved_over, verify, write_all};
use crate::streams::Service;
use crate::streams::door::tool_writer;
use crate::streams::edit::{Agent, By, agent_writer, whole_text_events};
use crate::streams::sessions::DISK_BASE;
use stofn::user_env::UserEnv;

/// The folder in the fork where the text of each touched file, as the disk had it at the first touch, is kept.
pub(crate) const BASE_DIR: &str = ".drgnx-overlay-base";

/// The most bytes of a file that the overlay reads from the disk.
const FILE_MAX: u64 = 64 << 20;

/// Where a session's overlay is: its key (the agent's bridge identity), the worktree's folder and its branch.
#[derive(Clone, Debug)]
pub struct Seat {
    pub key: String,
    pub root: PathBuf,
    pub branch: String,
    /// The checkout that the answers' handles and places are for.
    pub checkout: Checkout,
    /// What the call's change left in the overlay: set by the one step that writes it.
    pub made: Made,
    /// The token of a refusal that the call sends: the step that edits the overlay compares its texts with it.
    pub token: Option<String>,
}

/// What one call of `change` left in the overlay, as the store's thread saw it in the step that wrote it, so that no
/// other call's change can come between.
#[derive(Debug)]
pub struct Touched {
    /// Those of the touched files of which the overlay already held a change, each with the lines of that change.
    held: BTreeMap<String, String>,
    /// The files of the call's token, when the overlay held exactly its texts as the call changed them.
    allowed: BTreeSet<String>,
    /// The text of each file that the call writes: of the files that it touched, and of the files of its token.
    texts: BTreeMap<String, Option<String>>,
    /// The files that the call touched itself.
    touched: BTreeSet<String>,
    /// The one line that says what the call did, when that is all there is to say.
    plain: Option<String>,
    /// The checkout of the overlay, for the arguments of a `tx` call that an answer proposes.
    worktree: String,
}

impl Touched {
    /// The files that the call writes and did not touch: the other files of its token.
    fn also(&self) -> Vec<&str> {
        self.texts
            .keys()
            .filter(|p| !self.touched.contains(*p))
            .map(String::as_str)
            .collect()
    }
}

/// See [`Seat::made`].
pub type Made = Arc<std::sync::Mutex<Option<Touched>>>;

/// An overlay that stays after its session ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Left {
    pub key: String,
    pub root: PathBuf,
    pub files: Vec<String>,
}

/// What a rebase left: the files whose changes met a change of the disk on the same lines. Their overlay text is as it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rebased {
    /// For each of the conflicts, what happened and the step that goes on.
    pub ways: Vec<String>,
    pub conflicts: Vec<String>,
}

/// What a commit wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Committed {
    pub files: Vec<String>,
    /// The git commit, when the call had a message.
    pub git: GitDone,
    /// Those of FILES that changed while the commit ran: they stay in the overlay.
    pub stayed: Vec<String>,
    /// What the user is told of how git ran, when the commit is made all the same.
    pub notice: Option<String>,
}

/// What git did of a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitDone {
    /// The call had no message.
    NotAsked,
    /// The commit with this id.
    Made(String),
    /// The commit is made, and its id could not be read.
    MadeUnread,
    /// Git did not make it: why.
    Failed(String),
}

impl std::fmt::Display for GitDone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GitDone::NotAsked => f.write_str("no git commit was asked"),
            GitDone::Made(id) => write!(f, "git commit {id} is made"),
            GitDone::MadeUnread => {
                f.write_str("the git commit is made, and its id could not be read")
            }
            GitDone::Failed(why) => write!(f, "git did not make the commit: {why}"),
        }
    }
}

/// The wall time now, in milliseconds (on the clock of the caller: read it in async code, never on the store's thread).
fn now_ms() -> u64 {
    stund::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// A path that is empty, absolute or leaves the worktree.
fn outside(path: &str) -> bool {
    let p = Path::new(path);
    path.is_empty()
        || p.is_absolute()
        || p.components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
}

fn target_path(t: &Target) -> &str {
    match t {
        Target::Handle(h)
        | Target::Within { held: h, .. }
        | Target::WithinAfter { held: h, .. }
        | Target::Text { held: h, .. } => h.path.as_str(),
        Target::Range { path, .. }
        | Target::Bare { path, .. }
        | Target::Insert { path, .. }
        | Target::NewFile { path }
        | Target::PathText { path, .. } => path.as_str(),
    }
}

/// The text of the file at ABS; none when it is not there.
async fn read_text(abs: &Path) -> villa::Result<Option<String>> {
    match eitri::read_string_async(abs, FILE_MAX).await {
        Ok(t) => Ok(Some(t)),
        Err(eitri::FsError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// What each path of a call is, by the hub's one rule, asked before the overlay reads a file or keeps a text of it.
type Words = BTreeMap<String, Privacy>;

/// An error when the overlay must keep no text of the file at PATH: it is secret or ignored, or nobody can say now.
fn may_keep(words: &Words, path: &str) -> villa::Result<()> {
    let why = match words.get(path).copied().unwrap_or(Privacy::NotKnown) {
        Privacy::Normal => return Ok(()),
        Privacy::NotKnown => {
            "nobody can say now whether this file is private (the deny list or git gave no answer, or the worktree's folder is gone), so the hub keeps no draft of it. Try again"
        }
        _ => {
            "a secret or ignored file. The hub keeps no copy of its text, so the change tool does not work on it: \
             use your own edit tool"
        }
    };
    Err(villa::Error::refused(format!(
        "{path}: {why}. Nothing is changed"
    )))
}

/// The files that a commit or a rebase found changed on the disk.
fn diverged_of(s: &OverlayState) -> Vec<String> {
    match s {
        OverlayState::Diverged { files, .. } => files.clone(),
        _ => Vec::new(),
    }
}

/// The base of each touched path, as the state keeps it.
fn base_of(s: &OverlayState) -> BTreeMap<String, String> {
    match s {
        OverlayState::Open { base, .. }
        | OverlayState::Checked { base, .. }
        | OverlayState::Committing { base, .. }
        | OverlayState::Diverged { base, .. } => base.clone(),
        OverlayState::Empty | OverlayState::Ended { .. } => BTreeMap::new(),
    }
}

fn base_path(path: &str) -> PathBuf {
    Path::new(BASE_DIR).join(path)
}

/// The text of the file at PATH of stream S now; none when there is no such document.
fn fork_text(
    st: &mut Store,
    b: &saman::Blocking,
    s: StreamId,
    path: &Path,
) -> villa::Result<Option<String>> {
    match st.text(b, s, path)? {
        Some(bytes) => String::from_utf8(bytes).map(Some).map_err(|_| {
            villa::Error::invalid(format!("{} in an overlay is not text", path.display()))
        }),
        None => Ok(None),
    }
}

fn put(
    b: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    evs: Vec<Event>,
    cause: &Cause,
) -> villa::Result<()> {
    if !evs.is_empty() {
        st.take(b, s, &evs, cause, TakeFrom::Tool)?;
    }
    Ok(())
}

fn find(st: &Store, seat: &Seat) -> villa::Result<Option<StreamId>> {
    st.overlay_of(&seat.key, &seat.root.to_string_lossy())
}

/// The overlays whose commit runs in this hub now.
pub type Commits = Arc<std::sync::Mutex<std::collections::HashSet<StreamId>>>;

/// One running commit, in [`Commits`] until it is dropped.
struct Running {
    of: Commits,
    stream: StreamId,
}

impl Running {
    fn hold(of: &Commits, stream: StreamId) -> Running {
        saman::lock(of).insert(stream);
        Running {
            of: of.clone(),
            stream,
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        saman::lock(&self.of).remove(&self.stream);
    }
}

const RUNNING: &str = "a commit of this overlay is running: call again when it has answered";

/// The text of the file at PATH of the disk; none when there is no file.
fn disk_text(b: &saman::Blocking, root: &Path, path: &str) -> villa::Result<Option<String>> {
    match eitri::read_string(b, &root.join(path), FILE_MAX) {
        Ok(t) => Ok(Some(t)),
        Err(eitri::FsError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// The text that a rebase gives the file C when the disk has DISK; none when the change of the disk meets the overlay's,
/// or the file was made or removed under it.
fn rebased(c: &Changed, disk: Option<&str>) -> Option<String> {
    match (&c.before, &c.after, disk) {
        // the user's text and the overlay's are the same already
        (_, Some(after), Some(disk)) if after == disk => Some(disk.to_owned()),
        (Some(before), Some(after), Some(disk)) => merge3(before, after, disk),
        _ => None,
    }
}

/// The way on for FILES, which keep the overlay's text because a change of the disk meets it.
fn redo(files: &[String]) -> String {
    format!(
        "`tx discard` with `paths` {}, read the file again and make the change again",
        json!(files)
    )
}

/// What the disk did to a file of the overlay since the overlay first touched it, as far as it stops a commit of it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Since {
    /// Both changed the same lines.
    Meets,
    /// The file is not on the disk any more.
    Removed,
    /// The overlay makes the file, and it is on the disk with another text.
    Made,
    /// The two changes can be merged.
    Merges,
    /// A commit or a rebase found the disk's text to differ, and it does not now.
    Back,
    /// The disk's file cannot be read as text (why).
    Unreadable(String),
}

/// What the disk did to C; none when a commit can write it. BASE and DIVERGED are the state's.
fn since(
    b: &saman::Blocking,
    root: &Path,
    c: &Changed,
    base: &BTreeMap<String, String>,
    diverged: &[String],
) -> Option<Since> {
    let disk = match disk_text(b, root, &c.path) {
        Ok(disk) => disk,
        Err(e) => return Some(Since::Unreadable(e.to_string())),
    };
    let hash = disk.as_deref().map_or_else(|| ABSENT.to_owned(), text_hash);
    let first = base.get(&c.path);
    // as at a commit: the disk may have the overlay's text already
    if first == Some(&hash) || c.after == disk {
        return diverged.contains(&c.path).then_some(Since::Back);
    }
    Some(match disk {
        None => Since::Removed,
        Some(_) if first.is_some_and(|h| h == ABSENT) => Since::Made,
        Some(disk) if rebased(c, Some(&disk)).is_some() => Since::Merges,
        Some(_) => Since::Meets,
    })
}

/// What keeps each file of FOUND from a commit and the step that goes on, one sentence for each kind.
fn way_on(found: &[(String, Since)]) -> Vec<String> {
    let of = |kind: &Since| -> Vec<String> {
        found
            .iter()
            .filter(|(_, s)| s == kind)
            .map(|(p, _)| p.clone())
            .collect()
    };
    let mut out = Vec::new();
    let meets = of(&Since::Meets);
    if !meets.is_empty() {
        out.push(format!(
            "the disk changed the same lines of {}, and the overlay keeps your text: {}",
            meets.join(", "),
            redo(&meets)
        ));
    }
    let removed = of(&Since::Removed);
    if !removed.is_empty() {
        out.push(format!(
            "{}: removed on the disk, and the overlay keeps your text: `tx discard` with `paths` {}; make the file \
             again with `change` if it must be there",
            removed.join(", "),
            json!(removed)
        ));
    }
    let made = of(&Since::Made);
    if !made.is_empty() {
        out.push(format!(
            "{}: made on the disk while the overlay makes it too: {}",
            made.join(", "),
            redo(&made)
        ));
    }
    let merges = of(&Since::Merges);
    if !merges.is_empty() {
        out.push(format!(
            "the disk changed under {}: `tx rebase` merges it, then `tx check` with `paths` of your own files",
            merges.join(", ")
        ));
    }
    let back = of(&Since::Back);
    if !back.is_empty() {
        out.push(format!(
            "{}: the disk differed before and does not now: `tx rebase`, then `tx check` with `paths` of your own files",
            back.join(", ")
        ));
    }
    for (path, kind) in found {
        if let Since::Unreadable(why) = kind {
            out.push(format!(
                "{path} cannot be read ({why}): `tx discard` with `paths` {}",
                json!([path])
            ));
        }
    }
    out
}

/// Why a check of the files CHECKED (of FILES, all that the overlay holds) gives no token: the disk under ROOT is not
/// what the overlay was made on (BASE), or a commit or a rebase found so before (DIVERGED). None when it can.
fn disk_refuses(
    b: &saman::Blocking,
    root: &Path,
    files: &[Changed],
    checked: &[String],
    base: &BTreeMap<String, String>,
    diverged: &[String],
) -> Option<String> {
    let (mut found, mut free) = (Vec::new(), Vec::new());
    for c in files {
        match since(b, root, c, base, diverged) {
            None => free.push(c.path.clone()),
            Some(kind) if checked.contains(&c.path) => found.push((c.path.clone(), kind)),
            Some(_) => {}
        }
    }
    if found.is_empty() {
        return None;
    }
    let mut why = way_on(&found);
    if !free.is_empty() {
        why.push(format!(
            "to commit the other files now, `tx check` with `paths` {}",
            json!(free)
        ));
    }
    Some(format!("no token. {}", why.join(". ")))
}

/// The three-way merge of the lines: OURS and THEIRS both changed BASE. None when a change of one meets a change of the other.
fn merge3(base: &str, ours: &str, theirs: &str) -> Option<String> {
    if ours == theirs || base == theirs {
        return Some(ours.to_owned());
    }
    if base == ours {
        return Some(theirs.to_owned());
    }
    let base_lines = spor::diff::lines(base);
    let hunks = |other: &str| -> Vec<(usize, usize, String)> {
        let other_lines = spor::diff::lines(other);
        spor::diff::line_ops(&base_lines, &other_lines, None)
            .into_iter()
            .filter(|op| op.tag() != similar::DiffTag::Equal)
            .map(|op| {
                let (old, new) = (op.old_range(), op.new_range());
                (old.start, old.end, other_lines[new].concat())
            })
            .collect()
    };
    let (mine, yours) = (hunks(ours), hunks(theirs));
    for x in &mine {
        for y in &yours {
            if (x.0 < y.1 && y.0 < x.1) || x.0 == y.0 {
                return None;
            }
        }
    }
    let mut all: Vec<_> = mine.into_iter().chain(yours).collect();
    all.sort_by_key(|h| (h.0, h.1));
    let mut out = String::new();
    let mut at = 0;
    for (start, end, text) in all {
        out.push_str(&base_lines[at..start].concat());
        out.push_str(&text);
        at = end;
    }
    out.push_str(&base_lines[at..].concat());
    Some(out)
}

/// The project's files and the overlay's texts over them, for the resolver.
struct DiskView<'a> {
    b: &'a saman::Blocking,
    root: &'a Path,
    texts: &'a BTreeMap<String, Option<String>>,
    /// The disk's text of each file that the call has read: a call reads a file once, so that what it planned over is
    /// what it changes.
    read: RefCell<BTreeMap<String, Option<String>>>,
}

/// [`DiskView`] with only the files that the caller was let to read.
struct Listed<'a> {
    view: DiskView<'a>,
    files: BTreeSet<String>,
}

impl ResolveView for Listed<'_> {
    fn files(&self) -> villa::Result<Vec<String>> {
        Ok(self.files.iter().cloned().collect())
    }

    fn text(&self, path: &str) -> villa::Result<Option<String>> {
        if self.files.contains(path) {
            self.view.text(path)
        } else {
            Ok(None)
        }
    }
}

impl ResolveView for DiskView<'_> {
    fn files(&self) -> villa::Result<Vec<String>> {
        use stofn::git::{As, LOCAL, git};
        let mut out: BTreeSet<String> = self.texts.keys().cloned().collect();
        // a folder that git does not know has no more files than the overlay's own
        if let Ok(listed) = git(
            self.b,
            self.root,
            As::Reader,
            &["ls-files", "-z"],
            None,
            Some(LOCAL),
            None,
        ) {
            for name in String::from_utf8_lossy(&listed).split('\0') {
                if !name.is_empty() {
                    out.insert(name.to_owned());
                }
            }
        }
        for (path, text) in self.texts {
            if text.is_none() {
                out.remove(path);
            }
        }
        Ok(out.into_iter().collect())
    }

    fn text(&self, path: &str) -> villa::Result<Option<String>> {
        if let Some(t) = self.texts.get(path) {
            return Ok(t.clone());
        }
        if outside(path) {
            return Ok(None);
        }
        if let Some(t) = self.read.borrow().get(path) {
            return Ok(t.clone());
        }
        // a file that is not text has no text here
        let text = eitri::read_string(self.b, &self.root.join(path), FILE_MAX).ok();
        self.read.borrow_mut().insert(path.to_owned(), text.clone());
        Ok(text)
    }
}

/// The first change of OUT that was refused, as the refusal of an op that makes its changes itself.
fn made(out: &[Outcome], checkout: &Checkout) -> villa::Result<()> {
    match out.iter().find(|o| matches!(o, Outcome::Refused { .. })) {
        None => Ok(()),
        Some(o) => Err(villa::Error::conflict(format!(
            "{}. Nothing is changed",
            o.line(checkout)
        ))),
    }
}

/// Whether the answer of a call shows the handles of its changes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Handles {
    Shown,
    Dropped,
}

/// The edit of SEAT's overlay, on the store's thread: all the changes of the call, or none when one of them is refused.
/// PATH and the lines of BEFORE, the text of the overlay, that are not the text of DISK.
fn changed_lines(path: &str, before: Option<&String>, disk: Option<&String>) -> String {
    let (Some(before), Some(disk)) = (before, disk) else {
        return path.to_owned();
    };
    let new: Vec<&str> = before.split_inclusive('\n').collect();
    let old: Vec<&str> = disk.split_inclusive('\n').collect();
    let head = new.iter().zip(&old).take_while(|(a, b)| a == b).count();
    let tail = new[head..]
        .iter()
        .rev()
        .zip(old[head..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    match (head + 1, new.len() - tail) {
        (first, last) if last > first => format!("{path}, lines {first}-{last}"),
        (first, _) => format!("{path}, line {first}"),
    }
}

fn edit_in<T>(
    b: &saman::Blocking,
    st: &mut Store,
    seat: &Seat,
    changes_of: impl FnOnce(&BTreeMap<String, String>) -> villa::Result<(Vec<Change>, T)>,
    (disk, words): (&BTreeMap<String, Option<String>>, &Words),
    now: u64,
    handles: Handles,
) -> villa::Result<(Vec<Outcome>, T)> {
    let worktree = seat.root.to_string_lossy().into_owned();
    let branch = crate::streams::sessions::repo_branch(b, &seat.root, &seat.branch);
    let s = st.overlay_open(b, &seat.key, &worktree, &branch)?;
    let state = st.overlay_state(s)?;
    // refused before a text of the fork is written: the state would refuse the change only after
    if matches!(state, OverlayState::Committing { .. }) {
        return Err(villa::Error::conflict(RUNNING));
    }
    let base = base_of(&state);
    // before the call changes a text: the files and texts of its token, while the overlay holds exactly those
    let of_token = match &seat.token {
        Some(token) => token_texts(b, st, seat, &state, token)?,
        None => BTreeMap::new(),
    };
    // the texts the call finds: the overlay's for a path it has touched, the disk's for any other
    let mut before: BTreeMap<String, String> = BTreeMap::new();
    for (path, on_disk) in disk {
        if base.contains_key(path) {
            if let Some(t) = fork_text(st, b, s, Path::new(path))? {
                before.insert(path.clone(), t);
            }
        } else if let Some(t) = on_disk {
            before.insert(path.clone(), t.clone());
        }
    }
    let mut texts = before.clone();
    let (changes, extra) = changes_of(&texts)?;
    let out = hefill::apply::apply_as(&mut texts, &changes, &|_| None, handles == Handles::Shown);
    if out.iter().any(|o| matches!(o, Outcome::Refused { .. })) {
        return Ok((out, extra));
    }
    // before the first text of a file goes into the fork: all or nothing
    for (path, after) in &texts {
        if before.get(path) != Some(after) {
            may_keep(words, path)?;
        }
    }
    let cause = Cause {
        session: Some(seat.key.clone()),
        turn: Some(now.to_string()),
        ..Cause::default()
    };
    let agent = agent_writer(
        st,
        &Agent {
            sid: seat.key.clone(),
            root: Some(seat.root.clone()),
        },
    )?;
    let disk_writer = tool_writer(st, DISK_BASE, &seat.root)?;
    let mut touched: Vec<(String, String)> = Vec::new();
    for (path, after) in &texts {
        if before.get(path) == Some(after) {
            continue;
        }
        let rel = Path::new(path);
        let hash = match base.get(path) {
            Some(h) => h.clone(),
            None => {
                // the first touch: the fork has the disk's text, and keeps it as the file's base
                let on_disk = disk.get(path).and_then(|t| t.as_deref());
                let evs = whole_text_events(b, st, s, By(disk_writer, None), rel, on_disk, None)?;
                put(b, st, s, evs, &cause)?;
                let evs = whole_text_events(
                    b,
                    st,
                    s,
                    By(disk_writer, None),
                    &base_path(path),
                    on_disk,
                    None,
                )?;
                put(b, st, s, evs, &cause)?;
                on_disk.map_or_else(|| ABSENT.to_owned(), text_hash)
            }
        };
        let evs = whole_text_events(b, st, s, By(agent, None), rel, Some(after), None)?;
        put(b, st, s, evs, &cause)?;
        touched.push((path.clone(), hash));
    }
    if !touched.is_empty() {
        let allowed: BTreeSet<String> = of_token.keys().cloned().collect();
        let mut left = of_token;
        for (path, _) in &touched {
            left.insert(path.clone(), texts.get(path).cloned());
        }
        *saman::lock(&seat.made) = Some(Touched {
            held: touched
                .iter()
                .filter(|(path, _)| base.contains_key(path))
                .map(|(path, _)| {
                    let what = changed_lines(
                        path,
                        before.get(path),
                        disk.get(path).and_then(Option::as_ref),
                    );
                    (path.clone(), what)
                })
                .collect(),
            allowed,
            texts: left,
            touched: touched.iter().map(|(path, _)| path.clone()).collect(),
            plain: None,
            worktree,
        });
        st.overlay_event(s, &OverlayEvent::Changed { paths: touched })?;
    }
    Ok((out, extra))
}

/// The files of TOKEN with their texts while the overlay holds exactly the texts that its check saw; else none.
fn token_texts(
    b: &saman::Blocking,
    st: &mut Store,
    seat: &Seat,
    state: &OverlayState,
    token: &str,
) -> villa::Result<BTreeMap<String, Option<String>>> {
    let Ok(paths) = files_of_token(state, token) else {
        return Ok(BTreeMap::new());
    };
    let mut files = files_in(b, st, seat)?;
    files.retain(|c| paths.contains(&c.path));
    let texts = texts_of(&files);
    Ok(match spor::overlay::overlay_hash(&texts) == token {
        true => texts,
        false => BTreeMap::new(),
    })
}

/// What a commit that has begun works from: the overlay's stream, the token's files and their base, and the hold that
/// says that it runs.
struct Started {
    stream: StreamId,
    files: Vec<Changed>,
    base: BTreeMap<String, String>,
    running: Running,
}

/// ONLY, when each name is one of HELD (all of HELD without it); else the refusal that names the others.
fn named(held: Vec<String>, only: Option<&[String]>) -> villa::Result<Vec<String>> {
    let Some(only) = only else {
        return Ok(held);
    };
    let unknown: Vec<&str> = only
        .iter()
        .filter(|p| !held.contains(p))
        .map(String::as_str)
        .collect();
    if only.is_empty() || !unknown.is_empty() {
        return Err(villa::Error::invalid(format!(
            "paths: the overlay does not hold {}",
            if unknown.is_empty() {
                "an empty list".to_owned()
            } else {
                unknown.join(", ")
            }
        )));
    }
    Ok(held.into_iter().filter(|p| only.contains(p)).collect())
}

/// The files that a commit with TOKEN writes in STATE: the ones its check judged.
fn files_of_token(state: &OverlayState, token: &str) -> Result<Vec<String>, Refusal> {
    let (tokens, diverged): (_, &[String]) = match state {
        OverlayState::Open { tokens, .. } | OverlayState::Checked { tokens, .. } => (tokens, &[]),
        OverlayState::Diverged { tokens, files, .. } => (tokens, files),
        OverlayState::Committing { .. } => return Err(Refusal::Running),
        OverlayState::Empty | OverlayState::Ended { .. } => return Err(Refusal::StaleToken),
    };
    let Some(check) = tokens.get(token) else {
        return Err(Refusal::StaleToken);
    };
    let differs: Vec<String> = diverged
        .iter()
        .filter(|f| check.paths.contains(*f))
        .cloned()
        .collect();
    if !differs.is_empty() {
        return Err(Refusal::DiskDiffers { files: differs });
    }
    Ok(check.paths.iter().cloned().collect())
}

/// The start of a commit of TOKEN, with the overlay marked as being committed; a refusal when the token is not one of a
/// check whose files have their texts still. It is held in RUNNING from the same step on: a settle that waits behind
/// this one in the store's queue finds it held.
fn commit_starts(
    b: &saman::Blocking,
    st: &mut Store,
    seat: &Seat,
    token: &str,
    running: &Commits,
) -> villa::Result<Result<Started, Refusal>> {
    let Some(s) = find(st, seat)? else {
        return Ok(Err(Refusal::StaleToken));
    };
    let state = st.overlay_state(s)?;
    let paths = match files_of_token(&state, token) {
        Ok(paths) => paths,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let mut files = files_in(b, st, seat)?;
    let base = base_of(&state);
    files.retain(|c| paths.contains(&c.path));
    if spor::overlay::overlay_hash(&texts_of(&files)) != token {
        return Ok(Err(Refusal::StaleToken));
    }
    st.overlay_event(
        s,
        &OverlayEvent::CommitStarted {
            token: token.to_owned(),
        },
    )?;
    Ok(Ok(Started {
        stream: s,
        files,
        base,
        running: Running::hold(running, s),
    }))
}

/// Each file that the overlay touched, on the store's thread.
fn files_in(b: &saman::Blocking, st: &mut Store, seat: &Seat) -> villa::Result<Vec<Changed>> {
    let Some(s) = find(st, seat)? else {
        return Ok(Vec::new());
    };
    let state = st.overlay_state(s)?;
    let mut out = Vec::new();
    for path in base_of(&state).keys() {
        out.push(Changed {
            path: path.clone(),
            before: fork_text(st, b, s, &base_path(path))?,
            after: fork_text(st, b, s, Path::new(path))?,
        });
    }
    Ok(out)
}

impl Service {
    /// CHANGES in order, into the overlay of SEAT (made when it has none): one outcome for each, as `hefill::apply` judges
    /// them against the texts of the overlay. The disk is not written.
    pub async fn overlay_edit(
        &self,
        seat: &Seat,
        changes: Vec<Change>,
    ) -> villa::Result<Vec<Outcome>> {
        let paths: BTreeSet<String> = changes
            .iter()
            .map(|c| target_path(&c.at))
            .filter(|p| !outside(p))
            .map(str::to_owned)
            .collect();
        let words = self.words_of(&seat.root, paths.iter().cloned()).await?;
        let mut disk: BTreeMap<String, Option<String>> = BTreeMap::new();
        for path in paths {
            may_keep(&words, &path)?;
            let text = read_text(&seat.root.join(&path)).await?;
            disk.insert(path, text);
        }
        let (seat, now) = (seat.clone(), now_ms());
        self.call(move |b, st| {
            edit_in(
                b,
                st,
                &seat,
                |_| Ok((changes, ())),
                (&disk, &words),
                now,
                Handles::Shown,
            )
            .map(|(out, ())| out)
        })
        .await?
    }

    /// What each of PATHS (below ROOT) is. Asked here and not on the store's thread: the answer can wait for the deny
    /// list. With no answer every file is one that nobody can say of.
    async fn words_of(
        &self,
        root: &Path,
        paths: impl IntoIterator<Item = String>,
    ) -> villa::Result<Words> {
        let paths: Vec<String> = paths.into_iter().collect();
        let at: Vec<PathBuf> = paths.iter().map(|p| root.join(p)).collect();
        let hooks = self.hooks();
        let root = root.to_path_buf();
        let words = crate::clock::blocking(move |_| match &hooks.private_below {
            Some(below) => below(root, at),
            None => (hooks.private)(at),
        })
        .await?;
        Ok(paths.into_iter().zip(words.unwrap_or_default()).collect())
    }

    /// `change patch` over the overlay of SEAT: the hunks are placed in the texts that the edit changes, and each file
    /// that PATCH names is one of them, an added one too. The changes that the hunks made come back with their outcomes.
    pub(crate) async fn overlay_patch(
        &self,
        seat: &Seat,
        patch: hefill::apply::Patch,
    ) -> villa::Result<(Vec<Outcome>, Vec<Change>)> {
        let paths: BTreeSet<String> = patch.paths().into_iter().filter(|p| !outside(p)).collect();
        let words = self.words_of(&seat.root, paths.iter().cloned()).await?;
        let mut disk: BTreeMap<String, Option<String>> = BTreeMap::new();
        for path in paths {
            may_keep(&words, &path)?;
            // a file that cannot be read is not one that is absent: an added file must not go over it
            let text = read_text(&seat.root.join(&path)).await?;
            disk.insert(path, text);
        }
        let (seat, now) = (seat.clone(), now_ms());
        self.call(move |b, st| {
            let place = |texts: &BTreeMap<String, String>| {
                let changes = patch.changes(texts)?;
                Ok((changes.clone(), changes))
            };
            edit_in(b, st, &seat, place, (&disk, &words), now, Handles::Shown)
        })
        .await?
    }

    /// `change replace` over the overlay of SEAT: the matcher runs over the texts that the call finds, and the changes go
    /// in as one edit, or none does. SEEN is what the session was sent by its reads.
    pub(crate) async fn overlay_replace(
        &self,
        seat: &Seat,
        mut replace: replace::Replace,
        set: Arc<ParserSet>,
        seen: Vec<hefill::ledger::Sent>,
    ) -> villa::Result<replace::Replaced> {
        let mut disk: BTreeMap<String, Option<String>> = BTreeMap::new();
        // the files of a glob that are no text to change: binary, or over the limit
        let mut unreadable: BTreeSet<String> = BTreeSet::new();
        let paths = replace.places.iter().map(|p| p.path.clone());
        let words = self
            .words_of(&seat.root, paths.filter(|p| !outside(p)))
            .await?;
        for place in &replace.places {
            if outside(&place.path) || disk.contains_key(&place.path) {
                continue;
            }
            if let Err(e) = may_keep(&words, &place.path) {
                // a file that only a glob named is left, as one that is no text to change
                if !replace.globbed.contains(&place.path) {
                    return Err(e);
                }
                unreadable.insert(place.path.clone());
                continue;
            }
            match read_text(&seat.root.join(&place.path)).await {
                Ok(text) => {
                    disk.insert(place.path.clone(), text);
                }
                Err(_) if replace.globbed.contains(&place.path) => {
                    unreadable.insert(place.path.clone());
                }
                Err(e) => return Err(e),
            }
        }
        replace.places.retain(|p| !unreadable.contains(&p.path));
        let checkout = seat.checkout.clone();
        let (seat, now) = (seat.clone(), now_ms());
        let (out, replaced) = self
            .call(move |b, st| {
                edit_in(
                    b,
                    st,
                    &seat,
                    |texts| replace::plan(b, texts, &replace, &set, &seen, &seat.checkout),
                    (&disk, &words),
                    now,
                    Handles::Dropped,
                )
            })
            .await??;
        made(&out, &checkout)?;
        Ok(replaced)
    }

    /// The files of SEAT's worktree, the overlay's over them, that a resolver may read for an agent: none that the hub
    /// never writes for one, and no link that leaves the worktree. Beside them, the files with a secret's name: an op says
    /// their number.
    pub(crate) async fn overlay_listing(
        &self,
        seat: &Seat,
    ) -> villa::Result<(Vec<String>, Vec<String>)> {
        let texts = check::texts_of(&self.overlay_files(seat).await?);
        let root = seat.root.clone();
        crate::clock::blocking(move |b| {
            let view = DiskView {
                b,
                root: &root,
                texts: &texts,
                read: RefCell::default(),
            };
            let (secret, mut files): (Vec<String>, Vec<String>) = view
                .files()?
                .into_iter()
                .partition(|path| stig::secret::named(path));
            files.retain(|path| door::real_path(b, &root, path).is_ok());
            villa::Result::Ok((files, secret))
        })
        .await?
    }

    /// `change imports` over the overlay of SEAT, with FILES the files of the worktree that an agent may read. With
    /// `prune`, the files that the overlay has changed are pruned too.
    pub(crate) async fn overlay_imports(
        &self,
        seat: &Seat,
        imports: imports::Imports,
        set: Arc<ParserSet>,
        files: Vec<String>,
    ) -> villa::Result<imports::Imported> {
        let words = self.words_of(&seat.root, files.iter().cloned()).await?;
        let (seat, now) = (seat.clone(), now_ms());
        self.call(move |b, st| -> villa::Result<imports::Imported> {
            let changed = files_in(b, st, &seat)?;
            let texts = check::texts_of(&changed);
            let view = Listed {
                view: DiskView {
                    b,
                    root: &seat.root,
                    texts: &texts,
                    read: RefCell::default(),
                },
                files: files.into_iter().collect(),
            };
            let pruned: BTreeSet<String> = if imports.prune {
                changed
                    .iter()
                    .map(|c| &c.path)
                    .chain(&imports.named())
                    .filter(|p| p.ends_with(".rs") && view.files.contains(*p))
                    .cloned()
                    .collect()
            } else {
                BTreeSet::new()
            };
            let (changes, done) = imports::plan(b, &set, &view, &imports, &pruned)?;
            if changes.is_empty() {
                return Ok(done);
            }
            let mut disk = BTreeMap::new();
            for path in done.files.keys() {
                disk.insert(path.clone(), view.text(path)?);
            }
            made(
                &edit_in(
                    b,
                    st,
                    &seat,
                    |_| Ok((changes, ())),
                    (&disk, &words),
                    now,
                    Handles::Dropped,
                )?
                .0,
                &seat.checkout,
            )?;
            Ok(done)
        })
        .await?
    }

    /// `change signature` over the overlay of SEAT, resolved over FILES. Every file it changes is one that the caller
    /// was let to read.
    pub(crate) async fn overlay_signature(
        &self,
        seat: &Seat,
        signature: signature::Signature,
        set: Arc<ParserSet>,
        seen: Vec<hefill::ledger::Sent>,
        files: Vec<String>,
        proven: Option<Vec<Site>>,
    ) -> villa::Result<signature::Signed> {
        let words = self.words_of(&seat.root, files.iter().cloned()).await?;
        let (seat, now) = (seat.clone(), now_ms());
        self.call(move |b, st| -> villa::Result<signature::Signed> {
            let texts = check::texts_of(&files_in(b, st, &seat)?);
            let view = Listed {
                view: DiskView {
                    b,
                    root: &seat.root,
                    texts: &texts,
                    read: RefCell::default(),
                },
                files: files.into_iter().collect(),
            };
            let (changes, done) =
                signature::plan(b, &set, &view, &signature, &seen, &seat.checkout, proven)?;
            let mut disk = BTreeMap::new();
            for path in &done.files {
                disk.insert(path.clone(), view.text(path)?);
            }
            made(
                &edit_in(
                    b,
                    st,
                    &seat,
                    |_| Ok((changes, ())),
                    (&disk, &words),
                    now,
                    Handles::Dropped,
                )?
                .0,
                &seat.checkout,
            )?;
            Ok(done)
        })
        .await?
    }

    /// `change move` over the overlay of SEAT, resolved over FILES. Every file it changes is one that the caller was let
    /// to read.
    pub(crate) async fn overlay_move(
        &self,
        seat: &Seat,
        moving: moving::Move,
        set: Arc<ParserSet>,
        seen: Vec<hefill::ledger::Sent>,
        files: Vec<String>,
        proven: Option<Vec<Site>>,
    ) -> villa::Result<moving::Done> {
        let words = self.words_of(&seat.root, files.iter().cloned()).await?;
        let (seat, now) = (seat.clone(), now_ms());
        self.call(move |b, st| -> villa::Result<moving::Done> {
            let texts = check::texts_of(&files_in(b, st, &seat)?);
            let view = Listed {
                view: DiskView {
                    b,
                    root: &seat.root,
                    texts: &texts,
                    read: RefCell::default(),
                },
                files: files.into_iter().collect(),
            };
            if !view.files.contains(&moving.to) {
                return Err(villa::Error::invalid(format!(
                    "{}: no such file (`change edit` creates one). Nothing is changed",
                    moving.to
                )));
            }
            let (changes, done) =
                moving::plan(b, &set, &view, &moving, &seen, &seat.checkout, proven)?;
            let mut disk = BTreeMap::new();
            for path in &done.files {
                disk.insert(path.clone(), view.text(path)?);
            }
            made(
                &edit_in(
                    b,
                    st,
                    &seat,
                    |_| Ok((changes, ())),
                    (&disk, &words),
                    now,
                    Handles::Dropped,
                )?
                .0,
                &seat.checkout,
            )?;
            Ok(done)
        })
        .await?
    }

    /// `change rename` over the overlay of SEAT, resolved over FILES. With APPROVED, the files that the door let through,
    /// the changes go into the overlay; without, nothing is written and the answer says what would change.
    pub(crate) async fn overlay_rename(
        &self,
        seat: &Seat,
        rename: rename::Rename,
        set: Arc<ParserSet>,
        seen: Vec<hefill::ledger::Sent>,
        files: Vec<String>,
        approved: Option<BTreeSet<String>>,
    ) -> villa::Result<rename::Renamed> {
        let words = self.words_of(&seat.root, files.iter().cloned()).await?;
        let (seat, now) = (seat.clone(), now_ms());
        self.call(move |b, st| -> villa::Result<rename::Renamed> {
            let texts = check::texts_of(&files_in(b, st, &seat)?);
            let view = Listed {
                view: DiskView {
                    b,
                    root: &seat.root,
                    texts: &texts,
                    read: RefCell::default(),
                },
                files: files.into_iter().collect(),
            };
            let found = rename::find(b, &set, &view, &rename, &seen, &seat.checkout)?;
            // the texts of the files with a site: what the rename changes
            let mut held: BTreeMap<String, String> = BTreeMap::new();
            let sites = found.sites.iter().map(|s| match s {
                Site::Proven { path, .. } | Site::Ambiguous { path, .. } => path,
            });
            for path in sites.chain([&found.def.path]) {
                if !held.contains_key(path)
                    && let Some(text) = view.text(path)?
                {
                    held.insert(path.clone(), text);
                }
            }
            let (changes, done) = rename::plan(&held, &found, &rename, &seat.checkout)?;
            let Some(approved) = approved else {
                return Ok(done);
            };
            if done.paths().iter().any(|p| !approved.contains(p)) {
                return Err(villa::Error::conflict(
                    "the files changed during the call: call again. Nothing is changed",
                ));
            }
            // a path that the overlay has not touched has the disk's text here
            let disk = held
                .into_iter()
                .map(|(path, text)| (path, Some(text)))
                .collect();
            made(
                &edit_in(
                    b,
                    st,
                    &seat,
                    |_| Ok((changes, ())),
                    (&disk, &words),
                    now,
                    Handles::Dropped,
                )?
                .0,
                &seat.checkout,
            )?;
            Ok(done)
        })
        .await?
    }

    /// Each file that the overlay of SEAT touched: its text on the disk when it was first touched, and its text now.
    /// CHANGES of the texts HELD, which a language server proved, into the overlay of SEAT: refused whole when one of
    /// those files has another text now.
    async fn overlay_proven(
        &self,
        seat: &Seat,
        held: BTreeMap<String, String>,
        changes: Vec<Change>,
    ) -> villa::Result<()> {
        let words = self.words_of(&seat.root, held.keys().cloned()).await?;
        let (seat, now) = (seat.clone(), now_ms());
        self.call(move |b, st| -> villa::Result<()> {
            let texts = check::texts_of(&files_in(b, st, &seat)?);
            let view = DiskView {
                b,
                root: &seat.root,
                texts: &texts,
                read: RefCell::default(),
            };
            for (path, text) in &held {
                if view.text(path)?.as_ref() != Some(text) {
                    return Err(villa::Error::conflict(format!(
                        "{path} changed while the language server was asked: call again. Nothing is changed"
                    )));
                }
            }
            let disk = held
                .into_iter()
                .map(|(path, text)| (path, Some(text)))
                .collect();
            made(
                &edit_in(
                    b,
                    st,
                    &seat,
                    |_| Ok((changes, ())),
                    (&disk, &words),
                    now,
                    Handles::Dropped,
                )?
                .0,
                &seat.checkout,
            )
        })
        .await?
    }

    pub async fn overlay_files(&self, seat: &Seat) -> villa::Result<Vec<Changed>> {
        let seat = seat.clone();
        self.call(move |b, st| files_in(b, st, &seat)).await?
    }

    /// The texts of the overlay that the session KEY has in the worktree ROOT, for a read that must see them; none of them
    /// when the session has no overlay there.
    pub async fn overlay_texts(
        &self,
        key: &str,
        root: &Path,
    ) -> villa::Result<Vec<(String, Body)>> {
        let (key, root) = (key.to_owned(), root.to_string_lossy().into_owned());
        self.call(move |b, st| -> villa::Result<Vec<(String, Body)>> {
            let Some(s) = st.overlay_of(&key, &root)? else {
                return Ok(Vec::new());
            };
            let state = st.overlay_state(s)?;
            let mut texts = Vec::new();
            for path in base_of(&state).keys() {
                let body = match fork_text(st, b, s, Path::new(path))? {
                    Some(t) => Body::Text(Arc::from(t.into_bytes())),
                    None => Body::Gone,
                };
                texts.push((path.clone(), body));
            }
            Ok(texts)
        })
        .await?
    }

    /// Whether an overlay that is not over, of a key that KEYS accepts, holds the file at the absolute PATH.
    pub async fn overlay_holds(
        &self,
        path: &Path,
        keys: impl Fn(&str) -> bool + Send + 'static,
    ) -> villa::Result<bool> {
        let path = path.to_owned();
        self.call(move |_, st| -> villa::Result<bool> {
            for (key, worktree, s) in st.overlays_live()? {
                let Ok(rel) = path.strip_prefix(&worktree) else {
                    continue;
                };
                if keys(&key)
                    && base_of(&st.overlay_state(s)?).contains_key(&*rel.to_string_lossy())
                {
                    return Ok(true);
                }
            }
            Ok(false)
        })
        .await?
    }

    /// The state of the overlay of SEAT (`Empty` when it has none).
    pub async fn overlay_state(&self, seat: &Seat) -> villa::Result<OverlayState> {
        let seat = seat.clone();
        self.call(move |_, st| match find(st, &seat)? {
            Some(s) => st.overlay_state(s),
            None => Ok(OverlayState::Empty),
        })
        .await?
    }

    /// `check` over the overlay of SEAT, or over the files ONLY of it: it judges the disk with those texts, and its token
    /// is kept in the state.
    pub async fn overlay_check(
        &self,
        seat: &Seat,
        set: Arc<ParserSet>,
        commands: Commands,
        unsaved: muninn::host::EditorTexts,
        only: Option<Vec<String>>,
    ) -> villa::Result<Verdict> {
        let mut files = self.overlay_files(seat).await?;
        let paths = named(
            files.iter().map(|c| c.path.clone()).collect(),
            only.as_deref(),
        )?;
        let held = files.clone();
        files.retain(|c| paths.contains(&c.path));
        if files.is_empty() {
            return Ok(Verdict::default());
        }
        let state = self.overlay_state(seat).await?;
        // its files are being written: what the disk holds now is no change of another
        if matches!(state, OverlayState::Committing { .. }) {
            return Err(villa::Error::conflict(RUNNING));
        }
        let (base, diverged) = (base_of(&state), diverged_of(&state));
        let root = seat.root.clone();
        let seen = files.clone();
        let checked = paths.clone();
        let verdict = crate::clock::blocking(move |b| {
            if let Some(why) = disk_refuses(b, &root, &held, &checked, &base, &diverged) {
                return Err(villa::Error::conflict(why));
            }
            let texts = texts_of(&seen);
            let view = DiskView {
                b,
                root: &root,
                texts: &texts,
                read: RefCell::default(),
            };
            let mut verdict = check(b, &set, &view, &seen, &commands)?;
            verdict.unsaved =
                unsaved_over(b, &Disk, &root, &texts, &unsaved.texts, &unsaved.unplaced);
            // a file whose text in the editor is not known may hold unsaved text too
            verdict.unsaved.extend(
                unsaved
                    .unknown
                    .iter()
                    .filter(|(path, _)| texts.contains_key(path))
                    .map(|(path, _)| path.clone()),
            );
            verdict.unsaved.sort();
            verdict.unsaved.dedup();
            villa::Result::Ok(verdict)
        })
        .await??;
        let (seat, token, at) = (seat.clone(), verdict.token.clone(), now_ms());
        self.call(move |_, st| match find(st, &seat)? {
            Some(s) => st
                .overlay_event(s, &OverlayEvent::Checked { token, at, paths })
                .map(|_| ()),
            None => Ok(()),
        })
        .await??;
        Ok(verdict)
    }

    /// For a commit of FILES that the disk refuses: what happened to each and the step that goes on, as `check` says it.
    pub(crate) async fn overlay_way_on(
        &self,
        seat: &Seat,
        files: &[String],
    ) -> villa::Result<Vec<String>> {
        let state = self.overlay_state(seat).await?;
        let (base, diverged) = (base_of(&state), diverged_of(&state));
        let mut held = self.overlay_files(seat).await?;
        held.retain(|c| files.contains(&c.path));
        let root = seat.root.clone();
        crate::clock::blocking(move |b| {
            let found: Vec<(String, Since)> = held
                .iter()
                .filter_map(|c| Some((c.path.clone(), since(b, &root, c, &base, &diverged)?)))
                .collect();
            way_on(&found)
        })
        .await
    }

    /// The files that a commit with TOKEN would write, or why it writes nothing.
    pub(crate) async fn overlay_token_files(
        &self,
        seat: &Seat,
        token: &str,
    ) -> villa::Result<Result<Vec<String>, Refusal>> {
        Ok(files_of_token(&self.overlay_state(seat).await?, token))
    }

    /// Whether `commit` with TOKEN would write the files now: a token of a check whose files have their texts still, no
    /// unsaved editor text and each file on the disk as it was. Nothing is written; a disk that differs makes the overlay
    /// `Diverged`, as at a commit. It comes before the user is asked, so that no card is raised for a commit that is
    /// refused anyway.
    pub(crate) async fn overlay_ready(
        &self,
        seat: &Seat,
        token: &str,
        unsaved: &muninn::host::EditorTexts,
    ) -> villa::Result<Result<(), Refusal>> {
        let state = self.overlay_state(seat).await?;
        let paths = match files_of_token(&state, token) {
            Ok(paths) => paths,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let mut files = self.overlay_files(seat).await?;
        files.retain(|c| paths.contains(&c.path));
        let (texts, base, root) = (texts_of(&files), base_of(&state), seat.root.clone());
        let (token, unsaved) = (token.to_owned(), unsaved.clone());
        let ready = crate::clock::blocking(move |b| {
            verify(
                b,
                &Disk,
                &Request {
                    root: &root,
                    token: &token,
                    texts: &texts,
                    base: &base,
                    unsaved: &unsaved.texts,
                    unplaced: &unsaved.unplaced,
                    unknown: &unsaved.unknown,
                },
            )
        })
        .await?;
        if let Err(Refusal::DiskDiffers { files }) = &ready {
            let seat = seat.clone();
            let ev = OverlayEvent::DiskDiffers {
                files: files.clone(),
            };
            self.call(move |_, st| match find(st, &seat)? {
                Some(s) => st.overlay_event(s, &ev).map(|_| ()),
                None => Ok(()),
            })
            .await??;
        }
        Ok(ready)
    }

    /// `commit` of the files of TOKEN in the overlay of SEAT (and a git commit of them when MESSAGE is given, with the
    /// environment of its user); the other
    /// files stay in the overlay. A refusal leaves the overlay as it was, except that a disk that differs makes it
    /// `Diverged`.
    pub async fn overlay_commit<D: Future<Output = Result<(), String>>>(
        &self,
        seat: &Seat,
        token: String,
        message: Option<(String, stofn::shell_env::ShellEnv)>,
        unsaved: impl Future<Output = villa::Result<muninn::host::EditorTexts>>,
        door: impl FnOnce(Vec<String>) -> D,
    ) -> villa::Result<Result<Committed, Refusal>> {
        // one step of the store's writer: no change of this session goes in between the check of the token, the texts
        // that are written and the state that says so
        let (seat_at, of, running) = (seat.clone(), token.clone(), self.running.clone());
        let started = self
            .call(move |b, st| commit_starts(b, st, &seat_at, &of, &running))
            .await??;
        // the hold lives until this call is over, also when it is dropped or fails: [`Service::overlay_settle`] ends a
        // commit that is in the state and is not held
        let Started {
            stream,
            files,
            base,
            running: _running,
        } = match started {
            Ok(x) => x,
            Err(refusal) => return Ok(Err(refusal)),
        };
        // a git commit runs with the user's environment: read before anything is written, so that a shell that cannot
        // be read leaves the disk as it is
        let mut notice = None;
        let user = match &message {
            Some((message, shell)) => {
                let (shell, root) = (shell.clone(), seat.root.clone());
                let read =
                    crate::clock::blocking(move |b| UserEnv::read(b, &shell, &root, None)).await;
                let env = read
                    .map_err(|e| e.to_string())
                    .and_then(|env| match env.refusal() {
                        Some(why) => Err(why.to_owned()),
                        None => Ok(env),
                    });
                match env {
                    Ok(env) => {
                        notice = env.notice();
                        Some((message.clone(), env))
                    }
                    Err(why) => {
                        self.end_commit(stream, OverlayEvent::CommitFailed).await;
                        return Ok(Err(Refusal::Denied(format!(
                            "the login shell's variables were not read ({why}): repair the shell's startup files, or \
                             commit without a message"
                        ))));
                    }
                }
            }
            None => None,
        };
        // the editor's text as it is now, after the shell's read and a user's card: what was typed meanwhile is not
        // written over
        let unsaved = match unsaved.await {
            Ok(unsaved) => unsaved,
            Err(e) => {
                self.end_commit(stream, OverlayEvent::CommitFailed).await;
                return Err(e);
            }
        };
        // the door is asked here, after every wait and after a card of the user: the deny list may have changed since the
        // first question. Nothing that waits lies between its answer and the write
        let paths: Vec<String> = files.iter().map(|c| c.path.clone()).collect();
        if let Err(why) = door(paths.clone()).await {
            self.end_commit(stream, OverlayEvent::CommitFailed).await;
            return Ok(Err(Refusal::Denied(why)));
        }
        let (texts, root, disk) = (texts_of(&files), seat.root.clone(), self.disk.clone());
        let wrote = texts.clone();
        // from here on an error answers with the files: they are written, or can be
        let done = crate::clock::blocking(move |b| {
            write_all(
                b,
                &*disk,
                &Request {
                    root: &root,
                    token: &token,
                    texts: &texts,
                    base: &base,
                    unsaved: &unsaved.texts,
                    unplaced: &unsaved.unplaced,
                    unknown: &unsaved.unknown,
                },
            )
        })
        .await;
        let written = match done {
            Ok(Ok(w)) => w,
            Ok(Err(refusal)) => {
                match &refusal {
                    Refusal::DiskDiffers { files } => {
                        let files = files.clone();
                        self.end_commit(stream, OverlayEvent::DiskDiffers { files })
                            .await;
                    }
                    // the written files are on the disk: they leave the overlay, so that no later commit writes over
                    // what the user does with them
                    Refusal::NotWritten { written, .. } if !written.is_empty() => {
                        let mut wrote = wrote;
                        wrote.retain(|path, _| written.contains(path));
                        let done = self.commit_written(stream, seat, None, wrote).await;
                        if let Err(e) = done {
                            tracing::warn!(error = %e, "the written files stay in the overlay");
                            self.end_commit(stream, OverlayEvent::CommitFailed).await;
                        }
                    }
                    _ => self.end_commit(stream, OverlayEvent::CommitFailed).await,
                }
                return Ok(Err(refusal));
            }
            Err(e) => {
                self.end_commit(stream, OverlayEvent::CommitFailed).await;
                return Ok(Err(Refusal::Unsure {
                    files: paths,
                    why: e.to_string(),
                }));
            }
        };
        // a text that a write set aside is told with the answer
        for kept in &written.kept {
            let told = format!(
                "a text that is not in its file is kept in {}",
                kept.display()
            );
            notice = Some(match notice {
                Some(before) => format!("{before}. {told}"),
                None => told,
            });
        }
        // the files are on the disk now: they leave the overlay, whether or not git takes the commit
        let committed = match user {
            Some((message, env)) => {
                let (root, paths) = (seat.root.clone(), written.files.clone());
                // a step that panicked is git's failure too: the files are on the disk, and the state must say so
                crate::clock::blocking(move |b| git_commit(b, &root, &paths, &message, &env))
                    .await
                    .and_then(|done| done)
                    .map(Some)
            }
            None => Ok(None),
        };
        // a commit that git made and whose id cannot be read is made all the same
        let git = match &committed {
            Ok(Some(Some(id))) => GitDone::Made(id.clone()),
            Ok(Some(None)) => GitDone::MadeUnread,
            Ok(None) => GitDone::NotAsked,
            Err(e) => GitDone::Failed(e.to_string()),
        };
        let commit = match &git {
            GitDone::Made(id) => Some(id.clone()),
            _ => None,
        };
        let done = self.commit_written(stream, seat, commit, wrote).await;
        let stayed = match done {
            Ok(stayed) => stayed,
            Err(e) => {
                return Ok(Err(Refusal::NotRecorded {
                    files: written.files,
                    git: git.to_string(),
                    why: e.to_string(),
                }));
            }
        };
        match git {
            GitDone::Failed(why) => Ok(Err(Refusal::GitFailed {
                files: written.files,
                why,
            })),
            git => Ok(Ok(Committed {
                files: written.files,
                git,
                stayed,
                notice,
            })),
        }
    }

    /// The end of a commit that wrote nothing, or not all. A store that refuses the event leaves the overlay
    /// `Committing`, which the next call ends ([`Service::overlay_settle`]): the answer of the commit stands.
    async fn end_commit(&self, stream: StreamId, ev: OverlayEvent) {
        if let Err(e) = self.commit_event(stream, ev).await {
            tracing::warn!(error = %e, "the end of a commit was not recorded");
        }
    }

    /// The overlay of SEAT, when its state says that a commit runs and none does in this hub (the store refused its last
    /// event, or its call was dropped), ended as a commit that a restart cut off.
    pub async fn overlay_settle(&self, seat: &Seat) -> villa::Result<()> {
        let (seat, running) = (seat.clone(), self.running.clone());
        self.call(move |_, st| -> villa::Result<()> {
            let Some(s) = find(st, &seat)? else {
                return Ok(());
            };
            if matches!(st.overlay_state(s)?, OverlayState::Committing { .. })
                && !saman::lock(&running).contains(&s)
            {
                st.overlay_event(s, &OverlayEvent::Restart)?;
            }
            Ok(())
        })
        .await?
    }

    /// The end of a commit of overlay stream STREAM that wrote WROTE (the texts, none for a deleted file): the files
    /// whose overlay text is another one stay, with the written text as their base. Those files.
    async fn commit_written(
        &self,
        stream: StreamId,
        seat: &Seat,
        commit: Option<String>,
        wrote: BTreeMap<String, Option<String>>,
    ) -> villa::Result<Vec<String>> {
        let (seat, now) = (seat.clone(), now_ms());
        self.call(move |b, st| -> villa::Result<Vec<String>> {
            if matches!(st.overlay_state(stream)?, OverlayState::Ended { .. }) {
                return Ok(Vec::new());
            }
            let written = wrote
                .iter()
                .map(|(path, t)| {
                    let hash = t.as_deref().map_or_else(|| ABSENT.to_owned(), text_hash);
                    (path.clone(), hash)
                })
                .collect();
            let after = st.overlay_committed(b, stream, commit, written)?;
            let stayed: Vec<String> = base_of(&after)
                .into_keys()
                .filter(|p| wrote.contains_key(p))
                .collect();
            if stayed.is_empty() {
                return Ok(stayed);
            }
            // the written text is the base of a file that stays, for a rebase too
            let cause = Cause {
                session: Some(seat.key.clone()),
                turn: Some(now.to_string()),
                ..Cause::default()
            };
            let disk_writer = tool_writer(st, DISK_BASE, &seat.root)?;
            for path in &stayed {
                let text = wrote.get(path).and_then(|t| t.as_deref());
                let evs = whole_text_events(
                    b,
                    st,
                    stream,
                    By(disk_writer, None),
                    &base_path(path),
                    text,
                    None,
                )?;
                put(b, st, stream, evs, &cause)?;
            }
            Ok(stayed)
        })
        .await?
    }

    /// EV, the end of the commit of overlay stream STREAM. An overlay that a discard ended meanwhile takes no more events:
    /// the files are written all the same.
    async fn commit_event(&self, stream: StreamId, ev: OverlayEvent) -> villa::Result<()> {
        self.call(move |_, st| {
            if matches!(st.overlay_state(stream)?, OverlayState::Ended { .. }) {
                return Ok(());
            }
            st.overlay_event(stream, &ev).map(|_| ())
        })
        .await?
    }

    /// `rebase`: the overlay's changes applied again on the disk's text now.
    pub async fn overlay_rebase(&self, seat: &Seat) -> villa::Result<Rebased> {
        let (seat, now) = (seat.clone(), now_ms());
        self.call(move |b, st| rebase_in(b, st, &seat, now)).await?
    }

    /// The session KEY ended: each of its overlays that is not over, which stays.
    pub async fn overlay_session_gone(&self, key: &str) -> villa::Result<Vec<Left>> {
        let key = key.to_owned();
        self.call(move |_, st| -> villa::Result<Vec<Left>> {
            let mut left = Vec::new();
            for (s, of, worktree, state) in st.overlays()? {
                if of != key {
                    continue;
                }
                st.overlay_event(s, &OverlayEvent::SessionGone)?;
                left.push(Left {
                    key: of,
                    root: PathBuf::from(worktree),
                    files: base_of(&state).into_keys().collect(),
                });
            }
            Ok(left)
        })
        .await?
    }

    /// The overlays of the sessions KEYS that still hold files. A read: nothing changes.
    pub async fn overlays_of_sessions(&self, keys: Vec<String>) -> villa::Result<Vec<Left>> {
        self.call(move |_, st| -> villa::Result<Vec<Left>> {
            Ok(st
                .overlays()?
                .into_iter()
                .filter(|(_, of, _, _)| keys.contains(of))
                .map(|(_, key, worktree, state)| Left {
                    key,
                    root: PathBuf::from(worktree),
                    files: base_of(&state).into_keys().collect(),
                })
                .filter(|left| !left.files.is_empty())
                .collect())
        })
        .await?
    }

    /// `discard`: the overlay of SEAT ends and its texts go; with ONLY, those files leave it and the others stay. The
    /// files that left.
    pub async fn overlay_discard(
        &self,
        seat: &Seat,
        only: Option<Vec<String>>,
    ) -> villa::Result<Vec<String>> {
        let seat = seat.clone();
        self.call(move |_, st| -> villa::Result<Vec<String>> {
            let Some(s) = find(st, &seat)? else {
                named(Vec::new(), only.as_deref())?;
                return Ok(Vec::new());
            };
            let all: Vec<String> = base_of(&st.overlay_state(s)?).into_keys().collect();
            let gone = named(all.clone(), only.as_deref())?;
            // a commit writes the files that a discard would drop: neither all of them nor a part
            if matches!(st.overlay_state(s)?, OverlayState::Committing { .. }) {
                return Err(villa::Error::conflict(RUNNING));
            }
            let ev = if only.is_none() || gone.len() == all.len() {
                OverlayEvent::Discarded
            } else {
                OverlayEvent::Released {
                    paths: gone.clone(),
                }
            };
            st.overlay_event(s, &ev)?;
            Ok(gone)
        })
        .await?
    }
}

/// The rebase of SEAT's overlay, on the store's thread: the overlay's files and the disk's texts are read in the step that
/// merges them.
fn rebase_in(b: &saman::Blocking, st: &mut Store, seat: &Seat, now: u64) -> villa::Result<Rebased> {
    let Some(s) = find(st, seat)? else {
        return Ok(Rebased {
            conflicts: Vec::new(),
            ways: Vec::new(),
        });
    };
    let state = st.overlay_state(s)?;
    // a rebase writes the texts before its event: a running commit is refused before
    if matches!(state, OverlayState::Committing { .. }) {
        return Err(villa::Error::conflict(RUNNING));
    }
    let mut base = base_of(&state);
    if base.is_empty() {
        return Ok(Rebased {
            conflicts: Vec::new(),
            ways: Vec::new(),
        });
    }
    let cause = Cause {
        session: Some(seat.key.clone()),
        turn: Some(now.to_string()),
        ..Cause::default()
    };
    let agent = agent_writer(
        st,
        &Agent {
            sid: seat.key.clone(),
            root: Some(seat.root.clone()),
        },
    )?;
    let disk_writer = tool_writer(st, DISK_BASE, &seat.root)?;
    let mut conflicts = Vec::new();
    let mut found = Vec::new();
    for c in &files_in(b, st, seat)? {
        // one file that cannot be read stops no other one
        let disk = match disk_text(b, &seat.root, &c.path) {
            Ok(disk) => disk,
            Err(e) => {
                conflicts.push(c.path.clone());
                found.push((c.path.clone(), Since::Unreadable(e.to_string())));
                continue;
            }
        };
        let hash = disk.as_deref().map_or_else(|| ABSENT.to_owned(), text_hash);
        if base.get(&c.path) == Some(&hash) {
            continue;
        }
        let Some(merged) = rebased(c, disk.as_deref()) else {
            conflicts.push(c.path.clone());
            let kind = since(b, &seat.root, c, &base, &[]).unwrap_or(Since::Meets);
            found.push((c.path.clone(), kind));
            continue;
        };
        let rel = Path::new(&c.path);
        let evs = whole_text_events(b, st, s, By(agent, None), rel, Some(&merged), None)?;
        put(b, st, s, evs, &cause)?;
        let evs = whole_text_events(
            b,
            st,
            s,
            By(disk_writer, None),
            &base_path(&c.path),
            disk.as_deref(),
            None,
        )?;
        put(b, st, s, evs, &cause)?;
        base.insert(c.path.clone(), hash);
    }
    st.overlay_event(s, &OverlayEvent::Rebased { base })?;
    if !conflicts.is_empty() {
        st.overlay_event(
            s,
            &OverlayEvent::DiskDiffers {
                files: conflicts.clone(),
            },
        )?;
    }
    Ok(Rebased {
        conflicts,
        ways: way_on(&found),
    })
}

#[cfg(test)]
mod tests;

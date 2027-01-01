//! What the tabs show (docs/develop/text-pane.md): one table of the files that the tabs show, and the document of each
//! tab's place. The UI thread is the one writer of the table: [`App::sync_panes`] makes it match the tabs after each
//! change of the workbench, and [`App::take_read`] takes what a reading thread read. A file is read on a thread of its
//! own, never on the thread that draws, and only the files of the tabs that show are read: ten tabs of an earlier
//! session read one file before the first frame. A thread that a network folder does not answer stops no other one, and
//! its tab closes as any other.
//!
//! A tab's place is the document `source:<tab>`, which the window's card embeds. It shows the file's text in a view
//! block, "Waiting for PATH" with "Try again" and "Cancel" while the file is read, or the reason why there is no text.
//!
//! The text of a file that has more than the file ([`keeps`]) stays in the table when no tab shows it. A text that can be
//! edited is never replaced: the thread that read its file has it look at what the file has now ([`look_at`]), and its
//! state says what came of it.

mod compare;
mod document;

pub(crate) use compare::{CompareRow, shown as shown_line};
use document::install;

use std::cell::Cell;
use std::collections::BTreeMap;
use std::io::Read as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use kvardi::Lp;
use mynd::view::ViewModel;
use runstav::path_text;
use skald::builtin::Languages;
use skald::registry::Grammars;
use skjal::head::{git_dir, with_git};
use skjal::{DocState, Found, OnDisk, ReadOnlyWhy, Unread, Unreadable, WhyUnread};
use skra::DocId;
use skra::places::Basis;
use smidja::{Ref, TabId, WorkbenchRead as _};
use tafl::{Obj, Origin};
use tidindi::{DedupTag, Level, Notice, Notices};

use crate::frame::{App, Changed};
use crate::inbox::Post;
use crate::link::Msg;
use crate::looks::Ends;
use crate::models::Keep;
use crate::restore::page::{Of, Page};
use crate::unsaved::is_unsaved;

/// What a tab's place says when its tab is not a file.
const NOT_A_FILE: &str = "The editor cannot show this tab yet.";

/// How much of a file is looked at to tell whether it is text.
const SNIFF: usize = 8 * 1024;

/// A file of at most this size is read into memory. A larger one is mapped, and shows its start while the rest is
/// indexed.
const HUGE: u64 = 64 * 1024 * 1024;

/// How much of a file is read at a time: a read stops between two parts when its tab is closed.
const PART: usize = 1024 * 1024;

/// The least time from the end of one read of a file to the start of the next.
const GAP: Duration = Duration::from_millis(500);

/// How long a file is left alone after a read that took TOOK: a large file that grows is not indexed all the time.
fn pause_after(took: Duration) -> Duration {
    GAP.max(took)
}

/// How many times a read is made again when the file changed under it and no watch said so.
const TRIES: u8 = 3;

/// How many lines the start of a huge file has.
const HEAD_ROWS: u32 = 2_000;

tafl::model! {
    /// What one tab's place shows. `round` counts the changes, so that the place is built again after each one.
    pub struct Source {
        pub status: u64,
        pub round: u64,
        pub sentence: String,
        /// The file that a page of [`crate::restore::page`] is of.
        pub of: Keep<Of>,
        /// The card of Find in file (`crate::find`): whether it is open and what it counts.
        pub find: bool,
        pub replace: bool,
        pub count: String,
    }
}

/// The mark of a tab whose file was deleted while it showed its text.
pub(crate) const GONE: &str = "deleted";

/// What a notice says when the pane shows a text that is older than the file.
const SHOWS_LAST: &str = "The editor shows the last text that it read.";

const LOADING: u64 = 0;
const READY: u64 = 1;
const FAILED: u64 = 2;
/// The compare view is in the place of the text.
const COMPARE: u64 = 3;
/// The History of the file is in the place of the text.
const HISTORY: u64 = 4;
/// The pages of a tab that came back and has no text (`crate::restore::page`): its file waits for the user, it is not
/// there, or it may not be read.
const HELD: u64 = 5;
const NOT_THERE: u64 = 6;
const NO_RIGHT: u64 = 7;

/// A file that a tab shows. The reading threads and the watches say what happened; [`App::take_read`] is what
/// changes it.
struct File {
    shows: Shows,
    /// The reads that run or wait for a place, newest last: the first answer counts, and the others are abandoned.
    reads: Vec<FileRead>,
    /// The file changed while it was read: it is read again.
    again: bool,
    /// The file was deleted while it showed its text.
    gone: bool,
    /// The watches that say when the file changes: of its folder, and of the folder that a link points into.
    watches: Vec<eitri::watch::Watch>,
    /// Before this time no read of the file starts.
    not_before: Option<stund::Instant>,
    /// The reads in a row that ended because the file changed under them.
    tries: u8,
    /// The size of the file and the time of its last change (nanoseconds) as the last read began.
    stat: Option<(u64, u64)>,
    /// The kind of the reason why there is no text.
    refused: Option<villa::Kind>,
}

impl File {
    fn new(shows: Shows) -> File {
        File {
            shows,
            reads: Vec::new(),
            again: false,
            gone: false,
            watches: Vec::new(),
            not_before: None,
            tries: 0,
            stat: None,
            refused: None,
        }
    }
}

/// One read of a file: a look of [`crate::looks`].
struct FileRead {
    look: u64,
    /// The tab that waits for it: each tab that waits has a read of its own. None for a read of a changed file.
    tab: Option<u64>,
    /// Ends it, when nobody waits for it any more.
    stop: saman::Cancel,
    /// When its thread starts its work (after its wait).
    started: Option<stund::Instant>,
    /// What the file had when the thread started, as the text that shows knew it.
    began: Option<[u8; 32]>,
}

/// What a file's tabs show.
enum Shows {
    /// Nothing yet: it is read for the first time.
    Nothing,
    Text(DocId),
    /// Why there is no text.
    Why(String),
}

/// A tab's place.
struct Tab {
    /// The file it shows; none for a tab of another kind.
    path: Option<PathBuf>,
    /// The page of the guide it shows, when it is a tab of one.
    guide: Option<&'static crate::guide::Page>,
    model: Obj<Source>,
    /// The tab's own view of the document: its scroll and cursors.
    view: Rc<Cell<Option<Obj<ViewModel>>>>,
    /// The OS window that shows it.
    os: u64,
    /// The window that asked for the tab's file and the window's frame it was asked after: the place says nothing of
    /// the wait until a later frame was shown ([`App::say_tabs`]).
    quiet: Option<(u64, u64)>,
    /// The compare view, while the tab shows one or waits for its rows; and the rows.
    compare: Option<compare::Comparing>,
    rows: compare::Rows,
}

/// What a thread read, or what a watch heard.
enum Read {
    File {
        path: PathBuf,
        ticket: u64,
        got: villa::Result<Answer>,
        /// The start of a huge file, with the rest still to come.
        head: bool,
        /// The watches made for the file, when it had none.
        watches: Vec<eitri::watch::Watch>,
        /// [`File::stat`].
        stat: Option<(u64, u64)>,
    },
    Changed(PathBuf),
    /// The languages and their grammars, of the read with this number.
    Grammars(u64, Arc<Languages>, Box<Grammars>),
    /// The read of the grammars with this number failed.
    NoGrammars(u64),
    /// A work off the UI thread ended: what the app does then ([`App::work_then`]).
    Done(Box<dyn FnOnce(&mut App) + Send>),
}

/// The table.
pub(crate) struct Panes {
    tabs: BTreeMap<u64, Tab>,
    files: BTreeMap<PathBuf, File>,
    tx: mpsc::Sender<Read>,
    rx: mpsc::Receiver<Read>,
    /// The number of the last read that was started.
    ticket: u64,
    /// A file above this size is mapped, not read into memory ([`HUGE`]; a test makes it small).
    huge: u64,
    /// The next read of a huge file meets the other side of it between the start and the whole: a test holds the whole
    /// back.
    hold: Option<Arc<std::sync::Barrier>>,
    /// The pool the parses run on: made with the grammars.
    parsers: Option<Arc<saman::Executor>>,
    /// The lock and the folder that the grammars are read from, once [`App::load_grammars`] ran.
    grammar_files: Option<(PathBuf, PathBuf)>,
    /// The data and config folders that the languages are read from with the grammars; none in a test that names its
    /// own grammars.
    language_dirs: Option<(PathBuf, PathBuf)>,
    /// The snapshot of the languages of this editor: one owner (this table), one writer (the read of the grammars).
    languages: Arc<Languages>,
    /// The number of the last read of the grammars that was started: an older one that ends later is dropped.
    loads: u64,
    /// The last read of the grammars failed: no text is parsed.
    no_colours: bool,
    /// What colours the views, once the grammars are loaded.
    highlighting: Option<mynd::Highlighting>,
    /// The models and the compare rows of closed tabs, for the next ones.
    spare: Vec<(Obj<Source>, compare::Rows)>,
    /// The number of the last compare view that was started.
    compares: u64,
    /// Why files show no colour, as far as it was said: once for a session.
    told: mynd::Told,
    /// What drops the watches and documents of closed files ([`drop_on_a_thread`]; a test keeps them).
    closer: Closer,
}

impl Panes {
    pub(crate) fn new() -> Panes {
        let (tx, rx) = mpsc::channel();
        Panes {
            tabs: BTreeMap::new(),
            files: BTreeMap::new(),
            tx,
            rx,
            ticket: 0,
            huge: HUGE,
            hold: None,
            parsers: None,
            grammar_files: None,
            language_dirs: None,
            languages: skald::builtin::opened(),
            loads: 0,
            no_colours: false,
            highlighting: None,
            spare: Vec::new(),
            compares: 0,
            told: mynd::Told::default(),
            closer: Arc::new(drop_on_a_thread),
        }
    }
}

/// The lock and the folder of the grammars that ENV's folders name.
fn grammar_paths(env: &runstav::paths::Env) -> (PathBuf, PathBuf) {
    skald::registry::grammar_paths(
        &runstav::paths::config_dir(env),
        &runstav::paths::data_dir(env),
    )
}

/// The threads that parse for the colours. A parse holds its thread until it ends or its time does
/// (`skuggsja::highlight::parse_time`), so a file that runs that long holds one, and the other files have the rest.
// fixed: that many files at their time limit at once hold the colours of the others
const PARSER_THREADS: usize = 4;

/// A pool that parses for the colours.
fn parser_pool() -> villa::Result<Arc<saman::Executor>> {
    Ok(Arc::new(saman::Executor::new(PARSER_THREADS)?))
}

/// Each grammar that GRAMMARS opened, with the hash of its library.
fn set_of(grammars: &Grammars) -> Vec<(String, String)> {
    let open = |name: &str| {
        Some((
            name.to_owned(),
            grammars.get(name).ok()?.sha256().to_owned(),
        ))
    };
    grammars.names().filter_map(open).collect()
}

/// The document of tab TAB's place.
pub(crate) fn source_name(tab: u64) -> String {
    format!("source:{tab}")
}

/// The reason ERR in words for the user.
fn reason(err: &villa::Error) -> String {
    match err.kind() {
        villa::Kind::NotFound => "The file is not there.".to_owned(),
        villa::Kind::Refused => "You do not have permission to read this file.".to_owned(),
        _ if err.to_string().contains("symbolic links") => {
            "The path has too many levels of links.".to_owned()
        }
        _ => err.message().to_owned(),
    }
}

/// Whether a file whose first bytes are HEAD is text.
fn is_text(head: &[u8]) -> bool {
    !head[..head.len().min(SNIFF)].contains(&0)
}

/// The first bytes of FROM.
fn head_of(from: &mut impl std::io::Read) -> villa::Result<Vec<u8>> {
    let mut head = Vec::with_capacity(SNIFF);
    std::io::Read::take(from, SNIFF as u64).read_to_end(&mut head)?;
    Ok(head)
}

/// The bytes of FILE after HEAD, at most LIMIT bytes in all; `None` when the file holds more. STOP ends the read.
fn read_to_limit(
    file: &mut std::fs::File,
    mut head: Vec<u8>,
    limit: u64,
    stop: &saman::Cancel,
) -> villa::Result<Option<Vec<u8>>> {
    let mut part = vec![0; PART];
    loop {
        if stop.is_cancelled() {
            return Err(villa::Error::unavailable("The tab was closed."));
        }
        if head.len() as u64 > limit {
            return Ok(None);
        }
        match file.read(&mut part) {
            Ok(0) => return Ok(Some(head)),
            Ok(n) => head.extend_from_slice(&part[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
}

/// The size of the file PATH and the time of its last change, in nanoseconds; none when nothing says them.
fn stat_now(b: &saman::Blocking, path: &Path) -> Option<(u64, u64)> {
    let m = eitri::fs::metadata(b, path).ok()?;
    let ns = m.mtime() * 1_000_000_000 + m.mtime_nsec();
    Some((m.len(), u64::try_from(ns).unwrap_or(0)))
}

/// Where the user was in a file: a large one shows the lines from there first.
struct KeptAt {
    /// [`File::stat`] of then.
    stat: (u64, u64),
    at: skjal::Begins,
}

/// What a read of a file is for.
struct Wanted {
    path: PathBuf,
    /// A larger file is mapped.
    huge: u64,
    /// Nothing of it shows yet.
    first: bool,
    from: Option<KeptAt>,
    /// [`File::stat`] of now.
    stat: Option<(u64, u64)>,
    /// The text of it that can be edited in this editor now: it looks at what the file has.
    shown: Option<Shown>,
    /// The folder of the journals that have its unsaved text; none when the editor keeps no journals.
    journals: Option<PathBuf>,
    /// Where the user hears of a journal that cannot be read.
    notices: Arc<Notices>,
}

/// A text of the table that can be edited.
struct Shown {
    doc: DocId,
    store: mynd::DocStore,
    /// What the file had when the read began, as the text knew it.
    began: skjal::FileHash,
}

/// What a read of a file gave.
enum Answer {
    /// A new document for the file.
    Text(Box<skjal::Document>),
    /// The text that shows looked at the file, and its state says what it found. CUT: it is shorter than it was.
    Looked { cut: bool },
    /// The editor wrote the file after the read began: only another read says what is there.
    Old,
}

/// What a file has now, for a read of it.
struct Now {
    found: Found,
    /// The user may not write the file.
    readonly: bool,
    /// The document of a file whose text cannot be edited.
    view: Option<skjal::Document>,
}

impl Now {
    fn of(found: Found) -> Now {
        Now {
            found,
            readonly: false,
            view: None,
        }
    }

    fn not(why: Unreadable, hash: skjal::FileHash) -> Now {
        Now::of(Found::Unreadable { why, hash })
    }
}

/// What the file at PATH has, whose links are followed. A file of at most HUGE bytes is read into memory. One that is no
/// text, or that is larger, is read only when WHOLE: then its hash is known, and a larger one has a document. STOP ends
/// the read, and a file that changes under it is an error.
fn now_of(
    b: &saman::Blocking,
    (path, huge): (&Path, u64),
    whole: bool,
    stop: &saman::Cancel,
) -> villa::Result<Now> {
    match try_now(b, (path, huge), whole, stop) {
        Err(e) if stop.is_cancelled() || e.kind() == villa::Kind::Conflict => Err(e),
        Err(e) => Ok(match e.kind() {
            villa::Kind::NotFound => Now::of(Found::Gone),
            villa::Kind::Refused => Now::not(Unreadable::NoPermission, None),
            _ => Now::not(Unreadable::Failed(reason(&e)), None),
        }),
        done => done,
    }
}

fn try_now(
    b: &saman::Blocking,
    (path, huge): (&Path, u64),
    whole: bool,
    stop: &saman::Cancel,
) -> villa::Result<Now> {
    let real = eitri::fs::canonicalize(b, path)?;
    let mut file = eitri::open_read(b, &real)?;
    let head = head_of(&mut file)?;
    let text = is_text(&head);
    if !text && !whole {
        return Ok(Now::not(Unreadable::NotText, None));
    }
    let meta = file.metadata()?;
    if meta.len() <= huge
        && let Some(bytes) = read_to_limit(&mut file, head, huge, stop)?
    {
        if !text {
            return Ok(Now::not(
                Unreadable::NotText,
                Some(skra::content_hash(&bytes)),
            ));
        }
        let found = Found::of(&bytes);
        let not = matches!(found, Found::Unreadable { .. });
        return Ok(Now {
            view: not
                .then(|| skjal::Document::open_bytes(path, &bytes, Some(ReadOnlyWhy::NotText))),
            found,
            // the mode bits, and what the system says of a file of another owner
            readonly: meta.permissions().readonly() || !eitri::fs::may_write(b, &real),
        });
    }
    if !whole {
        return Ok(Now::not(Unreadable::TooLarge, None));
    }
    let doc = skjal::Document::view_file(b, path, &real, stop)?;
    let hash = Some(skra::content_hash_of(doc.buffer().rope().chunks()));
    if !text {
        return Ok(Now::not(Unreadable::NotText, hash));
    }
    Ok(Now {
        view: Some(doc),
        ..Now::not(Unreadable::TooLarge, hash)
    })
}

/// The reason WHY of a file that has no text to show, as the error of its read.
fn no_text(why: &Unreadable) -> villa::Error {
    match why {
        Unreadable::NotText => villa::Error::invalid("This file is not text."),
        Unreadable::TooLarge => villa::Error::invalid("This file is too large."),
        Unreadable::NoPermission => villa::Error::refused("The file may not be read."),
        Unreadable::Failed(why) => villa::Error::unavailable(why.clone()),
    }
}

/// The document of the file that WANT names with its unsaved text of an earlier run, from the journals under ROOT; AT is
/// what the file has now. A journal that is damaged, or that another version wrote, is set aside, never deleted, and the
/// user hears where it is; then the file's own text shows.
fn restored(
    b: &saman::Blocking,
    want: &Wanted,
    root: &Path,
    at: &OnDisk,
    ro: Option<ReadOnlyWhy>,
) -> villa::Result<skjal::Document> {
    let path = &want.path;
    let e = match skjal::Document::restore_text(b, root, path, at, ro.clone()) {
        Err(e) => e,
        done => return done,
    };
    let why = WhyUnread::of(&e);
    if matches!(why, WhyUnread::Failed(_)) {
        return Err(e);
    }
    let kept = skra::Journal::set_aside(b, root, skra::doc_id_of(path))?;
    tracing::warn!(
        "the journal of {} is set aside in {}: {e}",
        path.display(),
        kept.display()
    );
    let unread = Unread {
        path: Some(path.clone()),
        folder: kept,
        why,
    };
    want.notices.post(crate::unsaved::unread(&unread));
    skjal::Document::restore_text(b, root, path, at, ro)
}

/// Reads the file that WANT names, for a text that does not show yet or that cannot be edited. ANSWER_HEAD takes the start
/// of a large file, when it is the first read.
fn read_file(
    b: &saman::Blocking,
    want: &Wanted,
    stop: &saman::Cancel,
    answer_head: impl FnOnce(skjal::Document),
) -> villa::Result<skjal::Document> {
    let path = want.path.as_path();
    let id = skra::doc_id_of(path);
    let journals = want.journals.as_deref();
    // another run of the editor has the journal: what it has is not ours
    let elsewhere = match journals {
        Some(root) => skra::Journal::held_elsewhere(b, root, id)?,
        None => false,
    };
    let ours = journals.filter(|_| !elsewhere);
    // a file that is no text now may have unsaved text of the time when it was one
    let some = ours.is_some_and(|root| eitri::fs::present(b, skra::Journal::folder(root, id)));
    let (now, git) = with_git(b, path, || now_of(b, (path, want.huge), some, stop));
    let Now {
        found,
        readonly,
        view,
    } = now?;
    let at = OnDisk { found, git };
    let why = match &at.found {
        Found::Text(t) => {
            let ro = readonly.then_some(ReadOnlyWhy::Perm);
            return match ours {
                Some(root) => restored(b, want, root, &at, ro),
                None => {
                    let ro = ro.or(elsewhere.then_some(ReadOnlyWhy::Elsewhere));
                    Ok(skjal::Document::open_text(path, t, ro))
                }
            };
        }
        Found::Gone => {
            return match ours {
                Some(root) => restored(b, want, root, &at, None),
                None => Err(villa::Error::not_found("the file is gone")),
            };
        }
        Found::Unreadable { why, .. } => why,
    };
    if let Some(root) = ours.filter(|_| some) {
        match restored(b, want, root, &at, None) {
            Err(e) if e.kind() == villa::Kind::NotFound => {}
            done => return done,
        }
    }
    if let Some(view) = view {
        return Ok(view);
    }
    if *why != Unreadable::TooLarge {
        return Err(no_text(why));
    }
    let real = eitri::fs::canonicalize(b, path)?;
    // in a file that is another one now the byte of the place means nothing
    let from = want.from.as_ref().filter(|f| Some(f.stat) == want.stat);
    let start = |at: Option<skjal::Begins>| match at {
        Some(at) => skjal::Document::view_part(b, path, &real, at, HEAD_ROWS),
        None => skjal::Document::view_head(b, path, &real, HEAD_ROWS),
    };
    if want.first
        && let Ok(start) = start(from.map(|f| f.at))
    {
        answer_head(start);
    }
    skjal::Document::view_file(b, path, &real, stop)
}

/// The text SHOWN looks at what the file that WANT names has now. A text with nothing unsaved whose file cannot be edited
/// any more is a new document, or stays with the reason.
fn look_at(
    b: &saman::Blocking,
    want: &Wanted,
    shown: &Shown,
    stop: &saman::Cancel,
) -> villa::Result<Answer> {
    let path = want.path.as_path();
    let (now, git) = with_git(b, path, || now_of(b, (path, want.huge), true, stop));
    let Now { found, view, .. } = now?;
    let store = &shown.store;
    let clean = !is_unsaved(&store.doc_state(shown.doc)?);
    if clean && let Found::Unreadable { why, .. } = &found {
        return match view {
            Some(view) => Ok(Answer::Text(Box::new(view))),
            None => Err(no_text(why)),
        };
    }
    let len = |found: &Found| match found {
        Found::Text(t) => Some(t.text.len()),
        Found::Gone | Found::Unreadable { .. } => None,
    };
    let before = store.text_len(shown.doc)?;
    let cut = clean && len(&found).is_some_and(|now| now < before);
    if store.look(b, shown.doc, shown.began, &OnDisk { found, git })? == mynd::DiskLook::Old {
        return Ok(Answer::Old);
    }
    if let Some(root) = &want.journals
        && let Err(e) = store.give_back(b, shown.doc, root)
    {
        // it stays in the list of the kept texts
        tracing::warn!("a kept text of {} did not come back: {e}", path.display());
    }
    Ok(Answer::Looked { cut })
}

/// Whether the text of D stays when no tab shows it: it has something that the file has not. A file that is only gone
/// has nothing to keep.
fn keeps(d: &skjal::Document) -> bool {
    !matches!(d.state(), DocState::Conflicted { since: None, .. }) && d.keeps()
}

/// The watches that run CHANGED when the file at PATH changes, is made, moved over or removed, or when git has another
/// branch for it. The folder is watched and not the file, so that a file a program writes beside and renames over is heard
/// too. When the folder is not there, the nearest one above it is watched for the next part of the path, so that a folder
/// that is made again is heard. A watch ends with its folder, so each read makes them again.
pub(crate) fn watches(
    b: &saman::Blocking,
    path: &Path,
    changed: &(impl Fn() + Clone + Send + Sync + 'static),
) -> Vec<eitri::watch::Watch> {
    let mut files = vec![path.to_path_buf()];
    if let Ok(real) = eitri::fs::canonicalize(b, path)
        && real != path
    {
        files.push(real);
    }
    files.extend(git_dir(b, path).map(|git| git.join("HEAD")));
    files
        .iter()
        .filter_map(|file| watch_one(b, file, changed))
        .collect()
}

/// The watch of FILE's folder, or of the nearest folder above it that is there.
pub(crate) fn watch_one(
    b: &saman::Blocking,
    file: &Path,
    changed: &(impl Fn() + Clone + Send + Sync + 'static),
) -> Option<eitri::watch::Watch> {
    use eitri::watch::{Kinds, Spec};
    loop {
        // CHILD is the part of the path that the folder DIR holds: the file, or a folder that is still to be made
        let mut child = file;
        let mut dir = child.parent()?;
        while !eitri::fs::is_dir(b, dir) {
            child = dir;
            dir = child.parent()?;
        }
        let spec = Spec {
            path: dir.to_path_buf(),
            kinds: Kinds::CHANGES,
            recursive: false,
        };
        let (heard, folder, changed) = (child.to_path_buf(), dir.to_path_buf(), changed.clone());
        let watched = eitri::watch::watch_with(spec, move |e| {
            let gone = e.path == folder && e.kinds.intersects(Kinds::REMOVE_SELF);
            if e.path == heard || gone || e.kinds.intersects(Kinds::OVERFLOW) {
                changed();
            }
        });
        match watched {
            // made while the watch was put on the folder above: that one is watched instead
            Ok(_) if child != file && eitri::fs::is_dir(b, child) => {}
            Ok(w) => return Some(w),
            Err(err) => {
                tracing::warn!("a file is not watched: {err}");
                return None;
            }
        }
    }
}

/// What takes a closed file's watches and documents, to drop them.
type Closer = Arc<dyn Fn(Box<dyn std::any::Any + Send>) + Send + Sync>;

/// Drops WHAT on a thread of its own: the end of a watch or of a mapping of a folder that does not answer must not
/// stop the thread that draws.
fn drop_on_a_thread(what: Box<dyn std::any::Any + Send>) {
    match saman::spawn_thread("app:close-file", move |_| drop(what)) {
        Ok(thread) => drop(thread),
        Err(e) => tracing::warn!("a closed file is let go here: {e}"),
    }
}

bod::command! {
    id: "file.read-again",
    title: "Try again",
    doc: "Start a new read of the file that a tab waits for. A click on the words under \"Waiting for\" runs it.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::KeyOnly,
    handler: |_cx, _args| Ok(serde_json::json!({})),
}

bod::command! {
    id: "file.stop-wait",
    title: "Cancel",
    doc: "Close the tab that waits for its file. A click on the words under \"Waiting for\" runs it.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::KeyOnly,
    handler: |_cx, _args| Ok(serde_json::json!({})),
}

/// What a work on another thread gives goes to the UI thread through this.
#[derive(Clone)]
pub(crate) struct Back {
    tx: mpsc::Sender<Read>,
    post: Post<Msg>,
}

impl Back {
    /// THEN runs in a later turn of the UI thread.
    pub(crate) fn run(&self, then: impl FnOnce(&mut App) + Send + 'static) {
        saman::delivered(self.tx.send(Read::Done(Box::new(then))), "what a work gave");
        self.post.send(Msg::Pane);
    }
}

impl App {
    /// The tab whose place is PLACE.
    pub(crate) fn tab_of_place(&self, place: tafl::AnyObj) -> Option<TabId> {
        self.panes
            .tabs
            .iter()
            .find(|(_, t)| t.model.erase() == place)
            .map(|(id, _)| TabId(*id))
    }

    /// The file of tab TAB; none for a tab of another kind, or one that no pane showed yet.
    pub(crate) fn path_of_tab(&self, tab: TabId) -> Option<PathBuf> {
        self.panes.tabs.get(&tab.0)?.path.clone()
    }

    /// The files of the table that have a text, each with its document.
    pub(crate) fn open_texts(&self) -> Vec<(PathBuf, DocId)> {
        let texts = self.panes.files.iter();
        texts
            .filter_map(|(path, f)| match f.shows {
                Shows::Text(id) => Some((path.clone(), id)),
                Shows::Nothing | Shows::Why(_) => None,
            })
            .collect()
    }

    /// WORK, named NAME, runs off the UI thread after every job sent before it, and THEN takes what it gave, in a later
    /// turn of this thread.
    pub(crate) fn work_then<T: Send + 'static>(
        &self,
        name: &'static str,
        work: impl FnOnce(&saman::Blocking) -> villa::Result<T> + Send + 'static,
        then: impl FnOnce(&mut App, villa::Result<T>) + Send + 'static,
    ) {
        let back = self.back_here();
        self.io.run(name, move |b| {
            let got = work(b);
            back.run(move |app| then(app, got));
            Ok(())
        });
    }

    /// The way back to this thread, for work on another one.
    pub(crate) fn back_here(&self) -> Back {
        Back {
            tx: self.panes.tx.clone(),
            post: self.post.clone(),
        }
    }

    /// The first tab that shows PATH: window OS's own when it has one.
    pub(crate) fn tab_showing(&self, os: u64, path: &Path) -> villa::Result<TabId> {
        let shows = |t: &&Tab| t.path.as_deref() == Some(path);
        let tabs = &self.panes.tabs;
        tabs.iter()
            .find(|(_, t)| shows(t) && t.os == os)
            .or_else(|| tabs.iter().find(|(_, t)| shows(t)))
            .map(|(id, _)| TabId(*id))
            .ok_or_else(|| villa::Error::not_found("No tab shows this file."))
    }

    /// The tab that shows view VIEW.
    pub(crate) fn tab_of_view(&self, view: Obj<ViewModel>) -> Option<TabId> {
        self.panes
            .tabs
            .iter()
            .find(|(_, t)| t.view.get() == Some(view))
            .map(|(id, _)| TabId(*id))
            .or_else(|| self.tab_of_piece(view))
            .or_else(|| self.tab_of_past(view))
            .or_else(|| self.tab_of_field(view))
    }

    /// The window whose tab shows view VIEW.
    pub(crate) fn window_of_view(&self, view: Obj<ViewModel>) -> Option<u64> {
        let tab = self.tab_of_view(view)?;
        self.panes.tabs.get(&tab.0).map(|t| t.os)
    }

    /// The file that view VIEW shows, now or as it was.
    pub(crate) fn file_of_view(&self, view: Obj<ViewModel>) -> Option<PathBuf> {
        let mut tabs = self.panes.tabs.values();
        match tabs.find(|t| t.view.get() == Some(view)) {
            Some(t) => t.path.clone(),
            None => self.file_of_past(view),
        }
    }

    /// The tab whose view is to be in VIEW.
    pub(crate) fn tab_of_cell(&self, view: &Rc<Cell<Option<Obj<ViewModel>>>>) -> Option<TabId> {
        self.panes
            .tabs
            .iter()
            .find(|(_, t)| Rc::ptr_eq(&t.view, view))
            .map(|(id, _)| TabId(*id))
            .or_else(|| self.tab_of_field_cell(view))
    }

    /// The file of tab TAB, while it is read for the first time.
    pub(crate) fn first_read(&self, tab: TabId) -> Option<&Path> {
        let path = self.panes.tabs.get(&tab.0)?.path.as_deref()?;
        let file = self.panes.files.get(path)?;
        (matches!(file.shows, Shows::Nothing) && !file.reads.is_empty()).then_some(path)
    }

    /// What tab TAB's place shows, for its find card.
    pub(crate) fn find_model(&self, tab: u64) -> Option<Obj<Source>> {
        self.panes.tabs.get(&tab).map(|t| t.model)
    }

    /// Where tab TAB's view is, once the tab has one.
    pub(crate) fn view_cell(&self, tab: TabId) -> Option<Rc<Cell<Option<Obj<ViewModel>>>>> {
        self.panes.tabs.get(&tab.0).map(|t| t.view.clone())
    }

    /// The file of the tab of window OS that has the keys, and whether its text has them (else its tab in the strip or a
    /// word of its place); a test reads it.
    #[doc(hidden)]
    pub fn keys_in(&mut self, os: u64) -> Option<(PathBuf, bool)> {
        let (tab, text) = self.focused_tab(os)?;
        let path = self.panes.tabs.get(&tab.0)?.path.clone()?;
        Some((path, text))
    }

    /// Read the file of tab TAB again, when it still waits for it: its read before is abandoned.
    pub(crate) fn read_again(&mut self, tab: TabId) {
        let Some(path) = self.panes.tabs.get(&tab.0).and_then(|t| t.path.clone()) else {
            return;
        };
        let Some(file) = self.panes.files.get_mut(&path) else {
            return;
        };
        // the page of a file that may not be read has the words too
        if matches!(file.shows, Shows::Text(_)) {
            return;
        }
        file.not_before = None;
        self.start_read(path, Some(tab.0));
        self.say_held();
    }

    /// The file of tab TAB, which waited for the user, is read now.
    pub(crate) fn read_held(&mut self, tab: u64) {
        let Some(path) = self.panes.tabs.get(&tab).and_then(|t| t.path.clone()) else {
            return;
        };
        if self.text_at(&path).is_none() {
            self.start_read(path, Some(tab));
        }
        self.show_tab(tab);
        self.say_held();
    }

    /// The size of the file PATH and the time of its last change, as its last read began.
    pub(crate) fn stat_of(&self, path: &Path) -> Option<(u64, u64)> {
        self.panes.files.get(path)?.stat
    }

    /// Whether a text of a language gets a parse, now or when the grammars are there.
    pub(crate) fn colours_come(&self) -> bool {
        let p = &self.panes;
        !p.no_colours && (p.highlighting.is_some() || p.grammar_files.is_some())
    }

    /// Load the grammars that ENV's folders name, on a thread of their own: the views have their colours from the frame
    /// after they came.
    pub fn load_grammars(&mut self, env: &runstav::paths::Env) -> villa::Result<()> {
        let (lock, grammars) = grammar_paths(env);
        let dirs = (
            runstav::paths::data_dir(env),
            runstav::paths::config_dir(env),
        );
        self.panes.language_dirs = Some(dirs);
        self.load_grammars_from(lock, grammars)
    }

    /// The snapshot of the languages that the editor has now.
    pub(crate) fn languages(&self) -> &Arc<Languages> {
        &self.panes.languages
    }

    /// DOC with the language that its file's name says.
    fn named(&self, mut doc: skjal::Document) -> skjal::Document {
        let language = doc
            .binding
            .as_deref()
            .and_then(|p| self.panes.languages.language_of(p));
        if let Some(id) = language {
            doc.language = skjal::LanguageId(id.to_owned());
        }
        doc
    }

    /// The languages are LANGUAGES from now on: an open file whose language they name anew, or no more, changes.
    fn take_languages(&mut self, languages: Arc<Languages>) {
        self.panes.languages = languages;
        let open: Vec<(DocId, String)> = self
            .panes
            .files
            .iter()
            .filter_map(|(path, f)| match f.shows {
                Shows::Text(doc) => {
                    let name = self.panes.languages.language_of(path);
                    Some((doc, name.unwrap_or("text").to_owned()))
                }
                Shows::Nothing | Shows::Why(_) => None,
            })
            .collect();
        for (doc, name) in open {
            let docs = self.docs.documents();
            docs.set_language(doc, skjal::LanguageId(name));
        }
        // the status bar says the language of the file
        self.sync_chrome();
    }

    /// [`App::take_languages`], for a test.
    #[doc(hidden)]
    pub fn take_languages_for_test(&mut self, languages: Arc<Languages>) {
        self.take_languages(languages);
    }

    /// [`App::load_grammars`] from the lock LOCK and the libraries under GRAMMARS; a test names its own.
    #[doc(hidden)]
    pub fn load_grammars_from(&mut self, lock: PathBuf, grammars: PathBuf) -> villa::Result<()> {
        self.panes.parsers = Some(parser_pool()?);
        self.panes.grammar_files = Some((lock, grammars));
        self.read_grammars()
    }

    /// The grammars that colour now, once one read ended: for a test.
    #[doc(hidden)]
    pub fn grammar_names(&self) -> Option<Vec<String>> {
        let h = self.panes.highlighting.as_ref()?;
        Some(set_of(&h.grammars).into_iter().map(|(n, _)| n).collect())
    }

    /// Read the grammars again, off this thread, as a pack may have changed (the hub's bus says so, `app::packs`).
    pub(crate) fn read_grammars(&mut self) -> villa::Result<()> {
        let Some((lock, grammars)) = self.panes.grammar_files.clone() else {
            return Ok(());
        };
        // two starts did not come through: a grammar may be the cause, so none is loaded before a text needs one
        let Some((token, gate)) = self.restore.grammars() else {
            return Ok(());
        };
        self.panes.loads += 1;
        let number = self.panes.loads;
        let (tx, post) = (self.panes.tx.clone(), self.post.clone());
        let dirs = self.panes.language_dirs.clone();
        drop(saman::spawn_thread("app:grammars", move |b| {
            let _token = token;
            if let Some(gate) = gate {
                gate.wait();
            }
            // one read for the texts and the parsers: they change together
            let languages = match &dirs {
                Some((data, config)) => {
                    let release = skald::builtin::release_folder();
                    skald::builtin::read_now(b, data, config, release.as_deref())
                }
                None => skald::builtin::opened(),
            };
            let read = match Grammars::load_lock(b, &lock, &grammars) {
                Ok(g) => Read::Grammars(number, languages, Box::new(g)),
                Err(e) => {
                    tracing::warn!("the grammars were not loaded, so text has no colour: {e}");
                    Read::NoGrammars(number)
                }
            };
            saman::delivered(tx.send(read), "the grammars");
            post.send(Msg::Pane);
        })?);
        Ok(())
    }

    /// Load the grammars now, on this thread, for a picture: WAKE is what a finished parse calls. Whether they loaded;
    /// with none, the text of the picture has no colour.
    pub(crate) fn load_grammars_now(
        &mut self,
        b: &saman::Blocking,
        env: &runstav::paths::Env,
        wake: mynd::view::Wake,
    ) -> villa::Result<bool> {
        let (lock, grammars) = grammar_paths(env);
        let release = skald::builtin::release_folder();
        let languages = skald::builtin::read_now(
            b,
            &runstav::paths::data_dir(env),
            &runstav::paths::config_dir(env),
            release.as_deref(),
        );
        match Grammars::load_lock(b, &lock, &grammars) {
            Ok(g) => {
                self.take_languages(languages);
                self.panes.parsers = Some(parser_pool()?);
                self.colour_with(g, wake);
                Ok(true)
            }
            Err(e) => {
                tracing::warn!("the grammars were not loaded, so the picture has no colour: {e}");
                Ok(false)
            }
        }
    }

    /// The table holds DOC as the file PATH, with no read: a made-up state of a picture, put in before its tab opens.
    pub(crate) fn hold_made(&mut self, path: PathBuf, doc: skjal::Document) {
        let doc = self.named(doc);
        let id = self.docs.documents().open_text(doc);
        self.hold(path, Shows::Text(id), false);
    }

    /// [`App::hold_made`] for a file that was deleted while its text showed: the notice says so.
    pub(crate) fn hold_made_deleted(&mut self, path: PathBuf, doc: skjal::Document) {
        let doc = self.named(doc);
        let id = self.docs.documents().open_text(doc);
        self.say_deleted(&path);
        self.hold(path, Shows::Text(id), true);
        self.sync_chrome();
    }

    /// [`App::hold_made`] for a file with no text, for the reason WHY.
    pub(crate) fn hold_made_refused(&mut self, path: PathBuf, why: &str) {
        self.hold(path, Shows::Why(why.to_owned()), false);
    }

    /// [`App::hold_made`] for a file that could not be read for a reason of KIND.
    pub(crate) fn hold_made_not_read(&mut self, path: PathBuf, kind: villa::Kind) {
        self.hold_made_refused(path.clone(), "It could not be read.");
        if let Some(file) = self.panes.files.get_mut(&path) {
            file.refused = Some(kind);
        }
    }

    /// Tab TAB of window OS does not say yet that its file is still read: for a picture.
    pub(crate) fn hold_made_quiet(&mut self, os: u64, tab: TabId) {
        if let Some(t) = self.panes.tabs.get_mut(&tab.0) {
            t.quiet = Some((os, u64::MAX));
        }
        self.show_tab(tab.0);
    }

    /// [`App::hold_made`] for a file that is still read.
    pub(crate) fn hold_made_loading(&mut self, path: PathBuf) {
        self.hold(path, Shows::Nothing, false);
    }

    fn hold(&mut self, path: PathBuf, shows: Shows, gone: bool) {
        let mut file = File::new(shows);
        file.gone = gone;
        self.panes.files.insert(path, file);
    }

    fn say_deleted(&mut self, path: &Path) {
        self.post_about(
            path,
            "deleted",
            Level::Warning,
            "was deleted",
            Some(SHOWS_LAST.to_owned()),
        );
    }

    /// Whether the file PATH shows a text that is not saved.
    fn is_mine(&mut self, path: &Path) -> bool {
        let Some(Shows::Text(id)) = self.panes.files.get(path).map(|f| &f.shows) else {
            return false;
        };
        let id = *id;
        self.docs
            .documents()
            .text_doc(id, |d| is_unsaved(d.state()))
            .unwrap_or(false)
    }

    /// Why a text of the table that is not saved is only in memory: the first one that says so.
    pub(crate) fn text_trouble(&self) -> Option<skra::Trouble> {
        self.panes.files.values().find_map(|f| match f.shows {
            Shows::Text(id) => self
                .docs
                .docs()
                .text_doc(id, |d| is_unsaved(d.state()).then(|| d.trouble()).flatten())
                .unwrap_or_default(),
            Shows::Nothing | Shows::Why(_) => None,
        })
    }

    /// The files of the table whose text is not saved.
    pub(crate) fn unsaved_texts(&mut self) -> Vec<PathBuf> {
        let docs = self.docs.docs();
        self.panes
            .files
            .iter()
            .filter(|(_, f)| match f.shows {
                Shows::Text(id) => docs
                    .text_doc(id, |d| is_unsaved(d.state()))
                    .unwrap_or(false),
                Shows::Nothing | Shows::Why(_) => false,
            })
            .map(|(path, _)| path.clone())
            .collect()
    }

    /// Whether the text of the file PATH came back from the time before; none for a file that has no text here.
    pub(crate) fn text_came_back(&self, path: &Path) -> Option<bool> {
        match self.panes.files.get(path)?.shows {
            Shows::Text(id) => self
                .docs
                .docs()
                .text_doc(id, |d| !d.restored_carets().is_empty())
                .ok(),
            Shows::Nothing | Shows::Why(_) => None,
        }
    }

    /// The files whose text is saved and whose journal has not dropped yet what it may not keep of it.
    pub(crate) fn unsettled_texts(&self) -> Vec<PathBuf> {
        let files = self.panes.files.keys();
        files
            .filter(|path| self.after_save(path).is_some())
            .cloned()
            .collect()
    }

    /// The document of the file PATH, once it is read.
    pub(crate) fn text_at(&self, path: &Path) -> Option<DocId> {
        match self.panes.files.get(path)?.shows {
            Shows::Text(id) => Some(id),
            Shows::Nothing | Shows::Why(_) => None,
        }
    }

    /// What the journal of the open file PATH does now that all of its text is saved.
    pub(crate) fn after_save(&self, path: &Path) -> Option<skjal::AfterSave> {
        let docs = self.docs.docs();
        docs.text_doc(self.text_at(path)?, skjal::Document::after_save)
            .ok()?
    }

    /// [`App::after_save`], also when the journal kept already what a normal file keeps.
    pub(crate) fn saved_text(&self, path: &Path) -> Option<skjal::AfterSave> {
        let docs = self.docs.docs();
        docs.text_doc(self.text_at(path)?, skjal::Document::saved_text)
            .ok()?
    }

    /// Whether the table has the file PATH: its text, or a read of it.
    pub(crate) fn holds_file(&self, path: &Path) -> bool {
        self.panes.files.contains_key(path)
    }

    /// The files that are gone from the disk and whose text a tab still has.
    pub(crate) fn gone_paths(&self) -> std::collections::BTreeSet<PathBuf> {
        let files = self.panes.files.iter();
        files
            .filter(|(_, f)| f.gone)
            .map(|(path, _)| path.clone())
            .collect()
    }

    /// The tabs of files say what their file is: its icon, that it was deleted and that it is not saved. The one writer of
    /// the three.
    pub(crate) fn mark_file_tabs(&mut self) {
        let unsaved = self.unsaved_paths();
        let snap = self.workbench.snapshot(&mut self.engine);
        let want: Vec<(TabId, &'static str, String, Vec<String>, bool)> = snap
            .parts()
            .tabs
            .iter()
            .filter_map(|(id, t)| {
                let Ref::File { path, .. } = &t.r else {
                    return None;
                };
                let path = PathBuf::from(path_text::decode(path));
                let gone = self.panes.files.get(&path).is_some_and(|f| f.gone);
                let marks =
                    if gone || self.is_not_there(id.0, &path) || self.went_with_folder(&path) {
                        vec![GONE.to_owned()]
                    } else {
                        Vec::new()
                    };
                // the page of a Markdown file has the book and says so in its name
                use crate::markdown::page::{KIND, MARK, is_markdown};
                let marked = t.title.strip_suffix(MARK).filter(|b| is_markdown(b));
                let base = marked.unwrap_or(&t.title);
                let reads = t.kind == KIND;
                let title = if reads {
                    format!("{base}{MARK}")
                } else {
                    base.to_owned()
                };
                let icon = if reads {
                    "book-open"
                } else {
                    crate::explorer::file_icon(base)
                };
                let dirty = unsaved.contains(&path);
                (t.icon != icon || t.title != title || t.marks != marks || t.dirty != dirty)
                    .then_some((*id, icon, title, marks, dirty))
            })
            .collect();
        if want.is_empty() {
            return;
        }
        // a text that was brought back to the file's with no save
        let saved = |id: &TabId, dirty: bool| {
            let t = snap.parts().tabs.get(id)?;
            match &t.r {
                Ref::File { path, .. } if t.dirty && !dirty => {
                    Some(PathBuf::from(path_text::decode(path)))
                }
                _ => None,
            }
        };
        let mut saved = want
            .iter()
            .filter_map(|(id, _, _, _, dirty)| saved(id, *dirty));
        let ask = saved.any(|path| !self.private.asks_for(&path));
        let done = smidja::transact(&snap, |d| {
            for (id, icon, title, marks, dirty) in want {
                let fields = smidja::TabFields {
                    title: Some(title),
                    icon: Some(icon.to_owned()),
                    marks: Some(marks),
                    dirty: Some(dirty),
                    ..smidja::TabFields::default()
                };
                d.update_tab(id, fields)?;
            }
            Ok(())
        });
        match done {
            Ok(((), changes)) => self.workbench.write(&mut self.engine, &snap, &changes),
            Err(r) => tracing::debug!("the tabs were not marked: {r}"),
        }
        if ask {
            self.ask_private();
        }
    }

    /// Whether tab TAB came back and its file PATH did not.
    fn is_not_there(&self, tab: u64, path: &Path) -> bool {
        let file = self.panes.files.get(path);
        file.is_some_and(|f| f.refused == Some(villa::Kind::NotFound))
            && self.restore.place_for(tab, path).is_some()
    }

    /// Whether the file PATH is one that was deleted while it showed.
    fn is_gone(&self, path: &Path) -> bool {
        self.panes.files.get(path).is_some_and(|f| f.gone)
    }

    /// Open the file that the project was opened with in a tab of window OS, when it was a file: for a test, which starts
    /// with no remembered places.
    #[doc(hidden)]
    pub fn open_named_file(&mut self, os: u64) -> villa::Result<Changed> {
        match self.project_at(os).and_then(|p| p.file()) {
            Some(file) => {
                let file = file.to_path_buf();
                self.open_tab(os, &file, smidja::How::Pin)
            }
            None => Ok(Changed::Nothing),
        }
    }

    /// The file PATH shows in a tab of its own in window OS: for a test, which clicks no Explorer row.
    #[doc(hidden)]
    pub fn pin_file_tab(&mut self, os: u64, path: &Path) -> villa::Result<Changed> {
        self.open_tab(os, path, smidja::How::Pin)
    }

    /// The file PATH shows in the preview tab of window OS: for a test.
    #[doc(hidden)]
    pub fn preview_file_tab(&mut self, os: u64, path: &Path) -> villa::Result<Changed> {
        self.open_tab(os, path, smidja::How::Preview)
    }

    /// Closes the tab that shows PATH in window OS: for a test, which presses no tab.
    #[doc(hidden)]
    pub fn close_file_tab(&mut self, os: u64, path: &Path) -> villa::Result<()> {
        let tab = self.tab_showing(os, path)?;
        self.close_tab(os, tab)
            .map_err(|r| villa::Error::refused(r.to_string()))
    }

    /// CLOSER takes the watches and documents of closed files from now on: for a test.
    #[doc(hidden)]
    pub fn set_closer(
        &mut self,
        closer: impl Fn(Box<dyn std::any::Any + Send>) + Send + Sync + 'static,
    ) {
        self.panes.closer = Arc::new(closer);
    }

    /// Splits the group whose tab shows PATH to the right: a lone tab is then shown in both, so two tabs show the
    /// file. For a test.
    #[doc(hidden)]
    pub fn split_file_tab(&mut self, os: u64, path: &Path) -> villa::Result<()> {
        let tab = self.tab_showing(os, path)?;
        let group = self
            .workbench
            .snapshot(&mut self.engine)
            .parts()
            .groups
            .iter()
            .find(|(_, g)| g.active == Some(tab))
            .map(|(id, _)| *id)
            .ok_or_else(|| villa::Error::not_found("No group shows this tab."))?;
        self.intent(os, |d, _| {
            d.split(group, smidja::Side::Right, smidja::Origin::User)
                .map(|_| ())
        })
        .map_err(|r| villa::Error::refused(r.to_string()))?;
        // the keys go to the same document in the group that the split made active
        let to = self.current_tab(os);
        self.keys_to(os, to);
        Ok(())
    }

    /// Whether a read of the file PATH runs: a huge file shows its start while its whole is still read.
    #[doc(hidden)]
    pub fn is_reading(&self, path: &Path) -> bool {
        self.panes
            .files
            .get(path)
            .is_some_and(|f| !f.reads.is_empty())
    }

    /// How the table holds the file PATH: `loading`, `ready` or `failed`; none for a file no tab showed.
    pub fn pane_state(&self, path: &Path) -> Option<&'static str> {
        self.panes.files.get(path).map(|f| match f.shows {
            Shows::Nothing => "loading",
            Shows::Text(_) => "ready",
            Shows::Why(_) => "failed",
        })
    }

    /// The table matches the tabs: a tab that is gone takes its view, and its file when no other tab shows it; the
    /// tab that shows in each group has its place, and its file is read.
    pub(crate) fn sync_panes(&mut self) {
        let snap = self.workbench.snapshot(&mut self.engine);
        let parts = snap.parts();
        let gone: Vec<u64> = self
            .panes
            .tabs
            .keys()
            .copied()
            .filter(|id| !parts.tabs.contains_key(&TabId(*id)))
            .collect();
        // the OS window that shows each group
        let draft = snap.read();
        let windows: BTreeMap<_, u64> = self
            .wins
            .iter()
            .flat_map(|(os, w)| draft.groups(*w).into_iter().map(move |g| (g, *os)))
            .collect();
        let shown: Vec<(u64, u64, Option<PathBuf>)> = parts
            .groups
            .iter()
            .filter_map(|(g, x)| Some((windows.get(g).copied().unwrap_or(0), x.active?)))
            .filter_map(|(os, id)| {
                let path = match &parts.tabs.get(&id)?.r {
                    Ref::File { path, .. } => Some(PathBuf::from(path_text::decode(path))),
                    _ => None,
                };
                Some((id.0, os, path))
            })
            .collect();
        for id in gone {
            self.unbind_tab(id);
        }
        for id in self.clipboards() {
            if !parts.tabs.contains_key(&TabId(id)) {
                self.view_goes(id, None);
                self.unbind_clipboard(id);
                self.docs.documents().unregister(&source_name(id));
            }
        }
        for id in self.forget_tabs() {
            if !parts.tabs.contains_key(&TabId(id)) {
                self.unbind_forget(id);
                self.docs.documents().unregister(&source_name(id));
            }
        }
        for id in self.term_tabs() {
            if !parts.tabs.contains_key(&TabId(id)) {
                self.end_term_tab(id);
                self.docs.documents().unregister(&source_name(id));
            }
        }
        for id in self.rules_tabs() {
            if !parts.tabs.contains_key(&TabId(id)) {
                self.unbind_rules(id);
                self.docs.documents().unregister(&source_name(id));
            }
        }
        for id in self.extensions_tabs() {
            if !parts.tabs.contains_key(&TabId(id)) {
                self.unbind_extensions(id);
                self.docs.documents().unregister(&source_name(id));
            }
        }
        for id in self.code_tabs() {
            if !parts.tabs.contains_key(&TabId(id)) {
                self.unbind_code(id);
                self.docs.documents().unregister(&source_name(id));
            }
        }
        for id in self.console_tabs() {
            if !parts.tabs.contains_key(&TabId(id)) {
                self.unbind_console(id);
                self.docs.documents().unregister(&source_name(id));
            }
        }
        for id in self.reading_tabs() {
            if !parts.tabs.contains_key(&TabId(id)) {
                self.unbind_reading(id);
            }
        }
        for id in self.settings_tabs() {
            if !parts.tabs.contains_key(&TabId(id)) {
                self.unbind_settings(id);
                self.docs.documents().unregister(&source_name(id));
            }
        }
        for id in self.cards_tabs() {
            if !parts.tabs.contains_key(&TabId(id)) {
                self.unbind_cards(id);
                self.docs.documents().unregister(&source_name(id));
            }
        }
        for id in self.work_tabs() {
            if !parts.tabs.contains_key(&TabId(id)) {
                self.unbind_work(id);
                self.docs.documents().unregister(&source_name(id));
            }
        }
        for id in self.past_pages() {
            if !parts.tabs.contains_key(&TabId(id)) {
                self.view_goes(id, None);
                self.end_past(id);
                self.docs.documents().unregister(&source_name(id));
            }
        }
        for id in self.talk_tabs() {
            if !parts.tabs.contains_key(&TabId(id)) {
                self.view_goes(id, None);
                self.unbind_talk(id);
                self.docs.documents().unregister(&source_name(id));
            }
        }
        for id in self.reviews.tabs() {
            if !parts.tabs.contains_key(&TabId(id)) {
                self.view_goes(id, None);
                self.unbind_review(id);
                self.docs.documents().unregister(&source_name(id));
            }
        }
        self.hide_talks();
        self.reviews.hide();
        for (id, os, path) in shown {
            let page = parts.tabs.get(&TabId(id)).map(|t| &t.r);
            match page {
                // the place of a window that is not here yet is made when it is
                Some(Ref::Page { page_kind, .. }) if !self.windows.contains_key(&os) => {
                    tracing::debug!("the page {page_kind} waits for its window");
                }
                Some(Ref::Page { page_kind, .. }) if page_kind == crate::clipboard::act::PAGE => {
                    self.bind_clipboard(id, os, &source_name(id));
                }
                Some(Ref::Page { page_kind, .. }) if page_kind == crate::forget::PAGE => {
                    self.bind_forget(id, os, &source_name(id));
                }
                Some(Ref::Page { page_kind, .. }) if page_kind == crate::rules::PAGE => {
                    self.bind_rules(id, os, &source_name(id));
                }
                Some(Ref::Page { page_kind, key }) if page_kind == crate::terminal::PAGE => {
                    let terminal = key.as_deref().unwrap_or_default();
                    self.bind_term(id, os, &source_name(id), terminal);
                }
                Some(Ref::Page { page_kind, .. }) if page_kind == crate::extensions::PAGE => {
                    self.bind_extensions(id, os, &source_name(id));
                }
                Some(Ref::Page { page_kind, .. }) if page_kind == crate::debug::code::PAGE => {
                    self.bind_code(id, os, &source_name(id));
                }
                Some(Ref::Page { page_kind, .. }) if page_kind == crate::debug::console::PAGE => {
                    self.bind_console(id, os, &source_name(id));
                }
                Some(Ref::Page { page_kind, .. }) if page_kind == crate::settings::view::PAGE => {
                    self.bind_settings(id, os, &source_name(id));
                }
                Some(Ref::Page { page_kind, .. }) if page_kind == crate::work::PAGE => {
                    self.bind_work(id, os, &source_name(id));
                }
                Some(Ref::Page { page_kind, .. }) if page_kind == crate::cards::PAGE => {
                    self.bind_cards(id, os, &source_name(id));
                }
                Some(Ref::Page { page_kind, .. }) if page_kind == crate::history::act::PAGE => {
                    self.bind_past(id, os, &source_name(id));
                }
                Some(Ref::Page { page_kind, key })
                    if [crate::review::REVIEW, crate::review::CARD]
                        .contains(&page_kind.as_str()) =>
                {
                    let card = page_kind == crate::review::CARD;
                    let key = key.as_deref().unwrap_or_default();
                    self.bind_review((id, os), &source_name(id), card, key);
                }
                Some(Ref::Session { .. }) if !self.windows.contains_key(&os) => {
                    tracing::debug!("a conversation waits for its window");
                }
                Some(Ref::Session { id: session }) => {
                    self.bind_talk(id, os, &source_name(id), session);
                }
                Some(Ref::Buffer { id: buffer, .. }) => {
                    self.bind_tab(id, os, None);
                    let page = crate::guide::page(buffer);
                    if let Some(t) = self.panes.tabs.get_mut(&id) {
                        t.guide = page;
                    }
                    self.show_tab(id);
                }
                _ => {
                    self.bind_tab(id, os, path);
                    let kind = parts.tabs.get(&TabId(id)).map(|t| t.kind.as_str());
                    if kind == Some(crate::markdown::page::KIND) {
                        self.bind_reading(id, &crate::markdown::page::name_of(id));
                    } else {
                        self.unbind_reading(id);
                    }
                }
            }
        }
    }

    /// Each file that shows its text in a tab, with its document.
    pub(crate) fn file_texts(&self) -> impl Iterator<Item = (&Path, DocId)> {
        self.panes.files.iter().filter_map(|(path, file)| {
            let Shows::Text(doc) = &file.shows else {
                return None;
            };
            Some((path.as_path(), *doc))
        })
    }

    /// Each tab that shows a file, with its path and its view.
    pub(crate) fn tab_views(&self) -> impl Iterator<Item = (PathBuf, Obj<ViewModel>)> {
        self.panes.tabs.keys().filter_map(|id| {
            let tab = TabId(*id);
            Some((self.path_of_tab(tab)?, self.view_of_tab(tab)?))
        })
    }

    /// The view of tab TAB, once its file is ready.
    pub(crate) fn view_of_tab(&self, tab: TabId) -> Option<Obj<ViewModel>> {
        self.panes.tabs.get(&tab.0)?.view.get()
    }

    /// The page of the guide that tab TAB shows.
    pub(crate) fn guide_of_tab(&self, tab: TabId) -> Option<&'static crate::guide::Page> {
        self.panes.tabs.get(&tab.0)?.guide
    }

    /// The document of the file of tab TAB, once it is ready, or of its page of the guide.
    pub(crate) fn doc_of_tab(&self, tab: TabId) -> Option<DocId> {
        let t = self.panes.tabs.get(&tab.0)?;
        if let Some(page) = t.guide {
            return self.guide_text(page);
        }
        match self.panes.files.get(t.path.as_ref()?)? {
            File {
                shows: Shows::Text(doc),
                ..
            } => Some(*doc),
            _ => None,
        }
    }

    /// The window and the file of tab TAB, for a tab of a file.
    pub(crate) fn file_of_tab(&self, tab: TabId) -> Option<(u64, &Path)> {
        let t = self.panes.tabs.get(&tab.0)?;
        Some((t.os, t.path.as_deref()?))
    }

    /// WHAT is dropped on another thread: the end of a large text takes time.
    pub(crate) fn drop_later(&self, what: Box<dyn std::any::Any + Send>) {
        (self.panes.closer)(what);
    }

    /// Every place is let go: the documents were made again, and the views of the old ones are gone with them. The texts
    /// are not, so their files stay; one with no text is read again.
    pub(crate) fn reset_panes(&mut self) {
        let old = std::mem::take(&mut self.panes.tabs);
        let left = old.into_values().map(|t| (t.model, t.rows));
        self.panes.spare.extend(left);
        self.abandon_reads(|_| true);
        let (files, none): (BTreeMap<_, _>, BTreeMap<_, _>) = std::mem::take(&mut self.panes.files)
            .into_iter()
            .partition(|(_, f)| matches!(f.shows, Shows::Text(_)));
        self.panes.files = files;
        (self.panes.closer)(Box::new(
            none.into_values().map(|f| f.watches).collect::<Vec<_>>(),
        ));
        if let Some(h) = self.panes.highlighting.clone() {
            self.docs.documents().set_highlighting(h);
        }
        self.clipboard_again(source_name);
        self.forget_again(source_name);
        self.rules_again(source_name);
        self.extensions_again(source_name);
        self.code_again(source_name);
        self.console_again(source_name);
        self.terms_again(source_name);
        self.settings_again(source_name);
        self.work_again(source_name);
        self.cards_again(source_name);
        self.readings_again(crate::markdown::page::name_of);
        self.reviews_again(source_name);
        self.pasts_again(source_name);
        self.talks_again(source_name);
    }

    /// The files that no tab shows and that have nothing to keep are let go: a save ended, or the places were made again.
    pub(crate) fn let_go_files(&mut self) {
        let files: Vec<PathBuf> = self.panes.files.keys().cloned().collect();
        for path in files {
            self.release(Some(path));
        }
    }

    /// A save ended: its receipt lands. A file that did not take the text, or that another program changed while the save
    /// ran, is read at once: the changes on other lines come in, and for the rest the strip asks the user.
    pub(crate) fn save_ended(&mut self) {
        let ended = self.docs.documents().land_saves(&self.notices);
        let written = ended.iter().all(|(_, written)| *written);
        let store = self.docs.docs().store();
        let apart: Vec<PathBuf> = self
            .panes
            .files
            .iter_mut()
            .filter_map(|(path, f)| {
                let Shows::Text(id) = f.shows else {
                    return None;
                };
                let state = store.doc_state(id);
                let apart = matches!(state, Ok(DocState::Conflicted { .. }));
                if !apart || !ended.iter().any(|(doc, _)| *doc == id) {
                    return None;
                }
                f.not_before = None;
                Some(path.clone())
            })
            .collect();
        for path in apart {
            self.file_changed(path);
        }
        // before the files that close with it are let go: each is asked for once
        self.ask_private();
        self.let_go_files();
        self.mark_places(true);
        self.closing_goes_on(written);
    }

    fn unbind_tab(&mut self, id: u64) {
        // the place is for the closed tab, and for the project that is put away
        let path = self.panes.tabs.get(&id).and_then(|t| t.path.clone());
        self.view_goes(id, path.as_deref());
        self.end_past(id);
        self.restore.no_read(id);
        self.finds.drop_tab(id);
        let Some(t) = self.panes.tabs.remove(&id) else {
            return;
        };
        let docs = self.docs.documents();
        if let Some(v) = t.view.take() {
            docs.close_view(v);
        }
        docs.unregister(&source_name(id));
        self.panes.spare.push((t.model, t.rows));
        self.abandon_reads(|r| r.tab == Some(id));
        self.release(t.path);
        if let Some(page) = t.guide {
            let mut left = self.panes.tabs.values().filter_map(|t| t.guide);
            if !left.any(|p| std::ptr::eq(p, page)) {
                self.end_guide(page);
            }
        }
    }

    /// The one rule of a file's text and its read: they live together, while a tab of an open window shows the file.
    /// When none does, both go: the reads are ended, the text is closed and the note of a change is dropped, so that no
    /// file stays with its first part, or with a text from before a change, and no read for the rest. The next tab that
    /// shows PATH reads it again. A text that has more than the file ([`keeps`]) stays, with its watches.
    fn release(&mut self, path: Option<PathBuf>) {
        let Some(path) = path else {
            return;
        };
        let shown = self
            .panes
            .tabs
            .values()
            .any(|t| t.path.as_ref() == Some(&path) && self.windows.contains_key(&t.os));
        let stays = match self.panes.files.get(&path).map(|f| &f.shows) {
            Some(Shows::Text(id)) => self.docs.docs().text_doc(*id, keeps).unwrap_or(false),
            _ => false,
        };
        if shown || stays {
            return;
        }
        // the journal is let go on another thread, which says so after it: then the hub is asked
        let owes = self.private.is_left(&path) || self.after_save(&path).is_some();
        let link = self.link.clone().filter(|_| owes);
        let closed = link.map(|link| crate::private::Closed {
            link,
            path: path.clone(),
        });
        let Some(file) = self.panes.files.remove(&path) else {
            return;
        };
        self.code_closed(&path);
        for read in &file.reads {
            read.stop.cancel();
            self.asks.abandon(read.look);
        }
        // the tabs of closed windows lose their view of the text that goes
        let left: Vec<_> = self
            .panes
            .tabs
            .values()
            .filter(|t| t.path.as_ref() == Some(&path))
            .map(|t| (t.model, t.view.clone()))
            .collect();
        for (model, view) in left {
            if let Some(v) = view.take() {
                self.docs.documents().close_view(v);
            }
            self.clear_place(model);
        }
        let doc = match file.shows {
            Shows::Text(doc) => self.docs.documents().close_text(doc),
            Shows::Nothing | Shows::Why(_) => None,
        };
        if doc.is_some() {
            self.read_closed(Some(path));
        }
        // the word that it is closed goes last
        (self.panes.closer)(Box::new((file.watches, doc, closed)));
    }

    /// The file PATH, whose text the user let go, is read as one that no tab showed before: it has no text that can be
    /// edited.
    pub(crate) fn read_new(&mut self, path: &Path) {
        let tabs = self.tabs_of_file(path);
        let Some(file) = self.panes.files.get_mut(path) else {
            return;
        };
        let old = std::mem::replace(&mut file.shows, Shows::Nothing);
        (file.gone, file.again, file.not_before) = (false, false, None);
        for read in file.reads.drain(..) {
            read.stop.cancel();
            self.asks.abandon(read.look);
        }
        for tab in &tabs {
            self.end_past(*tab);
            let Some((model, view)) = self.panes.tabs.get(tab).map(|t| (t.model, t.view.clone()))
            else {
                continue;
            };
            if let Some(v) = view.take() {
                self.docs.documents().close_view(v);
            }
            self.clear_place(model);
        }
        if let Shows::Text(doc) = old {
            let doc = self.docs.documents().close_text(doc);
            (self.panes.closer)(Box::new(doc));
            self.read_closed(Some(path.to_path_buf()));
        }
        if tabs.is_empty() {
            self.release(Some(path.to_path_buf()));
        }
        for tab in tabs {
            self.start_read(path.to_path_buf(), Some(tab));
            self.show_tab(tab);
        }
        self.say_held();
    }

    /// The file PATH is read again at once: the user asks.
    pub(crate) fn look_again(&mut self, path: PathBuf) {
        if let Some(file) = self.panes.files.get_mut(&path) {
            file.not_before = None;
        }
        self.file_changed(path);
    }
    /// Files above BYTES are mapped and show their start first: for a test, which has no file of 64 MB.
    #[doc(hidden)]
    pub fn set_mapped_above(&mut self, bytes: u64) {
        self.panes.huge = bytes;
    }

    /// The next read of a huge file stops after its start until the one that is answered here waits too: for a test.
    #[doc(hidden)]
    pub fn hold_next_whole(&mut self) -> Arc<std::sync::Barrier> {
        let hold = Arc::new(std::sync::Barrier::new(2));
        self.panes.hold = Some(Arc::clone(&hold));
        hold
    }

    /// The file IO of the UI thread waits from here on until the caller waits on what is answered here too: for a test.
    #[doc(hidden)]
    pub fn hold_io(&mut self) -> Arc<std::sync::Barrier> {
        let hold = Arc::new(std::sync::Barrier::new(2));
        let held = Arc::clone(&hold);
        self.io.run("app:held", move |_| {
            held.wait();
            Ok(())
        });
        hold
    }

    /// The token that ends the read of the file PATH: for a test.
    #[doc(hidden)]
    pub fn pane_stop(&self, path: &Path) -> Option<saman::Cancel> {
        self.panes
            .files
            .get(path)
            .and_then(|f| f.reads.last())
            .map(|r| r.stop.clone())
    }

    /// How many reads were started: a test counts the reads of a file that changes all the time.
    #[doc(hidden)]
    pub fn pane_reads(&self) -> u64 {
        self.panes.ticket
    }

    /// Tab ID, which shows PATH, has its place; its file is read when no read has started. A preview tab that shows
    /// another file now keeps its place (the window's view holds it) and lets the old view go.
    fn bind_tab(&mut self, id: u64, os: u64, path: Option<PathBuf>) {
        let fresh = self.panes.tabs.get(&id).is_none_or(|t| t.path != path);
        if fresh {
            self.end_past(id);
        }
        match self.panes.tabs.get_mut(&id) {
            Some(t) if t.path != path => {
                t.os = os;
                let old = std::mem::replace(&mut t.path, path.clone());
                self.restore.other_file(id, path.as_deref());
                t.compare = None;
                let (model, view) = (t.model, t.view.take());
                if let Some(v) = view {
                    self.docs.documents().close_view(v);
                }
                self.clear_place(model);
                // the tab waits for its file before no more
                self.abandon_reads(|r| r.tab == Some(id));
                self.release(old);
            }
            Some(t) => t.os = os,
            None => {
                let (model, rows) = match self.panes.spare.pop() {
                    Some((m, rows)) => {
                        self.clear_place(m);
                        (m, rows)
                    }
                    None => {
                        let model = self.engine.write(Origin::Model, |w| {
                            w.insert(Source {
                                status: LOADING,
                                round: 0,
                                sentence: String::new(),
                                of: Keep(Of::default()),
                                find: false,
                                replace: false,
                                count: String::new(),
                            })
                        });
                        (model, compare::Rows::new(&mut self.engine))
                    }
                };
                let view = Rc::new(Cell::new(None));
                let words = (
                    self.finds.words(&mut self.engine, id),
                    self.finds.with(&mut self.engine, id),
                );
                install(
                    self.docs.documents(),
                    id,
                    model,
                    view.clone(),
                    (rows.list, words),
                );
                let tab = Tab {
                    path: path.clone(),
                    guide: None,
                    model,
                    view,
                    os,
                    quiet: None,
                    compare: None,
                    rows,
                };
                self.panes.tabs.insert(id, tab);
            }
        }
        // each tab that waits has a read of its own, so that a new click is never behind a read that hangs (a made
        // scene's file has none, and gets none); the tab of a closed window waits for nothing
        if let Some(path) = &path
            && self.windows.contains_key(&os)
            && !self.restore.is_held(id)
            && self
                .panes
                .files
                .get(path)
                .is_none_or(|f| fresh && matches!(f.shows, Shows::Nothing) && !f.reads.is_empty())
        {
            self.start_read(path.clone(), Some(id));
        }
        // a read that is on its way is said after a frame drawn for this ask: a fast one shows its text with no words
        // before it
        if fresh {
            let waits = path.as_ref().is_some_and(|p| {
                self.panes
                    .files
                    .get(p)
                    .is_some_and(|f| matches!(f.shows, Shows::Nothing) && !f.reads.is_empty())
            });
            let asked = self
                .windows
                .get(&os)
                .filter(|_| waits)
                .map(|w| (os, w.commits));
            if let Some(t) = self.panes.tabs.get_mut(&id) {
                t.quiet = asked;
            }
        } else if let Some(commits) = self.windows.get(&os).map(|w| w.commits)
            && let Some(t) = self.panes.tabs.get_mut(&id)
            && t.quiet.is_some_and(|(w, _)| w != os)
        {
            // the tab moved to another window: that one's frames say its wait
            t.quiet = Some((os, commits));
        }
        self.show_tab(id);
    }

    /// A tab of window OS waits to say its read after the frame COMMITS.
    pub(crate) fn panes_unsaid(&self, os: u64, commits: u64) -> bool {
        self.panes
            .tabs
            .values()
            .any(|t| t.quiet == Some((os, commits)))
    }

    /// Window OS showed its frame SHOWN: its tabs that were asked for before it say their wait now.
    pub(crate) fn say_tabs(&mut self, os: u64, shown: u64) -> bool {
        let due: Vec<u64> = self
            .panes
            .tabs
            .iter()
            .filter(|(_, t)| t.quiet.is_some_and(|(w, asked)| w == os && asked < shown))
            .map(|(id, _)| *id)
            .collect();
        for id in &due {
            if let Some(t) = self.panes.tabs.get_mut(id) {
                t.quiet = None;
            }
            self.show_tab(*id);
        }
        !due.is_empty()
    }

    /// The place MODEL holds nothing of the file before: its next round.
    fn clear_place(&mut self, model: Obj<Source>) {
        self.engine.write(Origin::Model, |w| {
            model.update(w, |s| {
                s.status = LOADING;
                s.round += 1;
                s.sentence = String::new();
                s.of = Keep(Of::default());
                s.find = false;
                s.count = String::new();
            });
        });
    }

    /// The reads of the files that WHICH names are abandoned.
    fn abandon_reads(&mut self, which: impl Fn(&FileRead) -> bool) {
        for file in self.panes.files.values_mut() {
            file.reads.retain(|r| {
                let out = which(r);
                if out {
                    r.stop.cancel();
                    self.asks.abandon(r.look);
                }
                !out
            });
        }
    }

    /// PATH is read, for tab TAB when one waits for it (its read before is abandoned); [`App::take_read`] takes the
    /// answer.
    fn start_read(&mut self, path: PathBuf, tab: Option<u64>) {
        if tab.is_some() {
            self.abandon_reads(|r| r.tab == tab);
        }
        let (look, now) = self.asks.ask();
        let file = self
            .panes
            .files
            .entry(path.clone())
            .or_insert_with(|| File::new(Shows::Nothing));
        file.again = false;
        file.reads.push(FileRead {
            look,
            tab,
            stop: saman::Cancel::new(),
            started: None,
            began: None,
        });
        if now {
            self.spawn_read(path, look);
        }
    }

    /// Start the thread of the read whose look is LOOK, when a file still has it.
    pub(crate) fn start_held_read(&mut self, look: u64) {
        let Some(path) = self
            .panes
            .files
            .iter()
            .find(|(_, f)| f.reads.iter().any(|r| r.look == look))
            .map(|(path, _)| path.clone())
        else {
            return;
        };
        self.spawn_read(path, look);
    }

    /// The window that waits for the read LOOK.
    pub(crate) fn window_of_read(&self, look: u64) -> Option<u64> {
        let read = self
            .panes
            .files
            .values()
            .find_map(|f| f.reads.iter().find(|r| r.look == look))?;
        self.panes.tabs.get(&read.tab?).map(|t| t.os)
    }

    /// The thread of LOOK ended: a read that it still is gave no answer, and its file says so. Whether one did.
    pub(crate) fn read_ended(&mut self, look: u64) -> bool {
        let mut lost = None;
        for (path, file) in &mut self.panes.files {
            let reads = file.reads.len();
            file.reads.retain(|r| r.look != look);
            if file.reads.len() < reads && file.reads.is_empty() {
                lost = Some(path.clone());
            }
        }
        let Some(path) = lost else {
            return false;
        };
        self.no_reader(&path, &"the read ended with no answer");
        for id in self.tabs_of_file(&path) {
            self.show_tab(id);
        }
        true
    }

    /// A window closed (its tabs stay in the workbench): the reads that its tabs waited for are abandoned, and the files
    /// that it showed are let go unless another open window shows them ([`App::release`]).
    pub(crate) fn abandon_closed_reads(&mut self) {
        let (windows, tabs) = (&self.windows, &self.panes.tabs);
        let closed: BTreeMap<u64, Option<PathBuf>> = tabs
            .iter()
            .filter(|(_, t)| !windows.contains_key(&t.os))
            .map(|(id, t)| (*id, t.path.clone()))
            .collect();
        self.abandon_reads(|r| r.tab.is_some_and(|t| closed.contains_key(&t)));
        for path in closed.into_values() {
            self.release(path);
        }
    }

    fn spawn_read(&mut self, path: PathBuf, look: u64) {
        self.panes.ticket += 1;
        let hold = self.panes.hold.take();
        let huge = self.panes.huge;
        let now = stund::Instant::now();
        let docs = self.docs.docs();
        let (shown, began) = match self.panes.files.get(&path).map(|f| &f.shows) {
            Some(Shows::Text(id)) => {
                let (editable, began) = docs
                    .text_doc(*id, |d| (!d.read_only(), d.disk()))
                    .unwrap_or_default();
                let shown = editable.then(|| Shown {
                    doc: *id,
                    store: docs.store(),
                    began,
                });
                (shown, began)
            }
            _ => (None, None),
        };
        let journals = self.unsaved.journals.clone();
        let notices = self.notices.clone();
        let tab = self.panes.files.get(&path).and_then(|f| {
            let read = f.reads.iter().find(|r| r.look == look)?;
            read.tab
        });
        let gate = self.restore.gate_of(tab);
        let place = tab.and_then(|tab| self.restore.place_for(tab, &path));
        let from = place.and_then(|p| match p.basis {
            Basis::File { size, mtime_ns } => Some(KeptAt {
                stat: (size, mtime_ns),
                at: skjal::Begins {
                    line: p.top.line as usize,
                    byte: p.top.byte,
                },
            }),
            Basis::Journal { .. } => None,
        });
        let Some(file) = self.panes.files.get_mut(&path) else {
            return;
        };
        let wait = file
            .not_before
            .map_or(Duration::ZERO, |t| t.saturating_duration_since(now));
        let mut want = Wanted {
            path: path.clone(),
            huge,
            first: matches!(file.shows, Shows::Nothing),
            from,
            stat: None,
            shown,
            journals,
            notices,
        };
        let Some(read) = file.reads.iter_mut().find(|r| r.look == look) else {
            return;
        };
        read.started = now.checked_add(wait);
        read.began = began;
        let stop = read.stop.clone();
        let (tx, post, at) = (self.panes.tx.clone(), self.post.clone(), path.clone());
        // made here and moved in: a thread that does not start says that it ended too
        let ends = Ends {
            post: post.clone(),
            look,
            done: None,
        };
        let started = saman::spawn_thread("app:open-file", move |b| {
            // dropped last: after the answer is sent
            let _ends = ends;
            // the store says first that this start reads files
            if let Some(gate) = gate {
                gate.wait();
            }
            if !wait.is_zero() {
                // a file that changes all the time (a log) is left alone for a pause after each read. No event says that
                // its writer is done, so this is a one-time wait, on the reading thread
                stund::sleep_blocking(wait);
                if stop.is_cancelled() {
                    return;
                }
            }
            let tell = {
                let (tx, post, at) = (tx.clone(), post.clone(), at.clone());
                move || {
                    saman::delivered(tx.send(Read::Changed(at.clone())), "a changed file");
                    post.send(Msg::Pane);
                }
            };
            // the watches are made before the read, so that no change falls between them
            let mut made = watches(b, &at, &tell);
            let stat = stat_now(b, &at);
            want.stat = stat;
            let answer = |got: villa::Result<Answer>, head, watches| {
                let read = Read::File {
                    path: at.clone(),
                    ticket: look,
                    got,
                    head,
                    watches,
                    stat,
                };
                saman::delivered(tx.send(read), "a file that was read");
                post.send(Msg::Pane);
            };
            let read = match &want.shown {
                Some(shown) => look_at(b, &want, shown, &stop),
                None => read_file(b, &want, &stop, |start| {
                    let start = Answer::Text(Box::new(start));
                    answer(Ok(start), true, std::mem::take(&mut made));
                    if let Some(hold) = hold {
                        hold.wait();
                    }
                })
                .map(|doc| Answer::Text(Box::new(doc))),
            };
            let read = read.map(|mut got| {
                if let Answer::Text(doc) = &mut got {
                    doc.declare(skjal::Declared::of(b, &at));
                }
                got
            });
            if !stop.is_cancelled() {
                answer(read, false, made);
            }
        });
        match started {
            Ok(thread) => drop(thread),
            Err(e) => {
                if let Some(file) = self.panes.files.get_mut(&path) {
                    file.reads.retain(|r| r.look != look);
                }
                self.no_reader(&path, &e);
            }
        }
    }

    /// No thread could be started to read the file PATH: a text that shows stays, and a notice says why it is old.
    fn no_reader(&mut self, path: &Path, e: &dyn std::fmt::Display) {
        let Some(file) = self.panes.files.get_mut(path) else {
            return;
        };
        let why = format!("The file could not be read: {e}");
        if matches!(file.shows, Shows::Text(_)) {
            self.not_read(path, &why);
        } else {
            file.shows = Shows::Why(why);
        }
    }

    /// VIEW has a view of the text DOC, when it has none yet. FILE: it is the file of this tab, whose place can wait for it.
    fn fill_view(
        &mut self,
        view: &Rc<Cell<Option<Obj<ViewModel>>>>,
        doc: DocId,
        file: Option<(u64, &Path)>,
    ) {
        if view.get().is_some() {
            return;
        }
        let opened = self.docs.documents().open_view(&mut self.engine, doc);
        match opened {
            Ok(v) if file.is_some_and(|(tab, path)| self.view_comes(tab, path, v)) => {
                view.set(Some(v));
            }
            Ok(v) => {
                let docs = self.docs.documents();
                // the cursor starts at the first character: its line has a surface. After a restart it is where the last
                // typing left it
                let at = docs
                    .text_doc(doc, |d| {
                        let last = d.restored_carets().last()?;
                        (last.head <= d.buffer().len_chars()).then_some(last.head)
                    })
                    .ok()
                    .flatten()
                    .unwrap_or(0);
                let me = docs.user_writer();
                let sel = skjal::Sel {
                    anchor: at,
                    head: at,
                };
                if let Err(e) = docs.set_cursors(&mut self.engine, v, me, &[sel]) {
                    tracing::warn!("the cursor of a view was not set: {e}");
                }
                if at != 0
                    && let Some((line, col)) = docs.view_cursor(v)
                {
                    docs.goto_line(&mut self.engine, v, line, col);
                }
                view.set(Some(v));
            }
            Err(e) => tracing::warn!("a view of a file was not opened: {e}"),
        }
    }

    /// Tab ID's place says what its file is now.
    pub(crate) fn show_tab(&mut self, id: u64) {
        let Some(t) = self.panes.tabs.get(&id) else {
            return;
        };
        let (model, view, os) = (t.model, t.view.clone(), t.os);
        let compares = t.compare.as_ref().is_some_and(|c| c.shown);
        let guide = t.guide;
        let path = t.path.clone();
        let named = |p: &Path| {
            let name = p.file_name().unwrap_or(p.as_os_str());
            name.to_string_lossy().into_owned()
        };
        let file = path.as_ref().map(|p| self.panes.files.get(p));
        let mut of = Of::default();
        // the text that the place is in is not there yet: only the first lines of a large file are
        let far = path.as_deref().is_some_and(|p| self.is_far(id, p));
        let (status, sentence) = match file {
            None => match guide {
                Some(page) => {
                    let doc = self.guide_doc(page);
                    self.fill_view(&view, doc, None);
                    (READY, String::new())
                }
                None => (FAILED, NOT_A_FILE.to_owned()),
            },
            Some(
                None
                | Some(File {
                    shows: Shows::Nothing,
                    ..
                }),
            ) if self.restore.is_held(id) => {
                of.name = path.as_deref().map(named).unwrap_or_default();
                (HELD, String::new())
            }
            Some(file) if far || file.is_none_or(|f| matches!(f.shows, Shows::Nothing)) => {
                let path = path.as_ref().filter(|_| t.quiet.is_none());
                let words = path.map(|p| p.to_string_lossy().into_owned());
                (LOADING, words.unwrap_or_default())
            }
            Some(Some(File {
                shows: Shows::Why(why),
                refused,
                ..
            })) => {
                let line = path
                    .as_deref()
                    .and_then(|p| self.restore.place_for(id, p))
                    .map(crate::restore::page::line_of);
                let short = |p: &Path| {
                    let rel = self.root_at(os).and_then(|root| p.strip_prefix(root).ok());
                    rel.unwrap_or(p).to_string_lossy().into_owned()
                };
                let page = match refused {
                    Some(villa::Kind::NotFound) => Some(NOT_THERE),
                    Some(villa::Kind::Refused) => Some(NO_RIGHT),
                    _ => None,
                };
                let shown = match (page, line, path.as_deref()) {
                    (Some(page), Some(line), Some(p)) => {
                        of = Of {
                            name: named(p),
                            path: short(p),
                            line,
                        };
                        (page, String::new())
                    }
                    _ => (FAILED, why.clone()),
                };
                self.restore.no_read(id);
                shown
            }
            // the arm above has each of these
            Some(
                None
                | Some(File {
                    shows: Shows::Nothing,
                    ..
                }),
            ) => (LOADING, String::new()),
            Some(Some(File {
                shows: Shows::Text(doc),
                ..
            })) => {
                let doc = *doc;
                self.fill_view(&view, doc, path.as_deref().map(|p| (id, p)));
                self.text_comes(id, os, doc);
                (READY, String::new())
            }
        };
        let status = if self.past.shows_in(id) {
            HISTORY
        } else if compares {
            COMPARE
        } else {
            status
        };
        self.engine.write(Origin::Model, |w| {
            model.update(w, |s| {
                if s.status != status || s.sentence != sentence || s.of.0 != of {
                    s.status = status;
                    s.sentence = sentence;
                    s.of = Keep(of);
                    s.round += 1;
                }
            });
        });
    }

    /// Whether tab TAB waits for a place in the file PATH that the part of the file which is there does not have.
    fn is_far(&self, tab: u64, path: &Path) -> bool {
        let (Some(place), Some(doc)) = (self.restore.place_for(tab, path), self.text_at(path))
        else {
            return false;
        };
        let top = place.top.line as usize;
        let outside = |d: &skjal::Document| {
            let (buf, from) = (d.buffer(), d.begins().line);
            buf.rope().is_pending() && !(from..from + buf.lines()).contains(&top)
        };
        self.docs.docs().text_doc(doc, outside).unwrap_or(false)
    }

    /// WATCHES, which nothing needs any more, are dropped off this thread.
    pub(crate) fn drop_watches(&self, watches: Vec<eitri::watch::Watch>) {
        if !watches.is_empty() {
            (self.panes.closer)(Box::new(watches));
        }
    }

    /// The file at PATH changed on disk: it is read again, after the read that runs when one does.
    fn file_changed(&mut self, path: PathBuf) {
        match self.panes.files.get_mut(&path) {
            Some(f) if !f.reads.is_empty() => f.again = true,
            Some(_) => self.start_read(path, None),
            None => {}
        }
    }

    /// The text ID of the file PATH knows what its file has: the tab and the notices say what the state says.
    pub(crate) fn looked(&mut self, path: &Path, id: DocId) {
        let Ok(state) = self.docs.docs().store().doc_state(id) else {
            return;
        };
        let gone = matches!(&state, DocState::Conflicted { why, .. } if why.is_gone());
        let was = self.is_gone(path);
        if let Some(file) = self.panes.files.get_mut(path) {
            file.tries = 0;
            file.gone = gone;
        }
        self.file_notice(path, "failed", None);
        // of a text that is not saved the strip says it
        if !gone || is_unsaved(&state) {
            self.file_notice(path, "deleted", None);
        } else if !was {
            self.say_deleted(path);
        }
    }

    /// Whether the text ID, which can be edited, has something that is not saved, or its file is not the one that it had
    /// when a read BEGAN.
    fn moved_on(&self, id: DocId, began: Option<[u8; 32]>) -> bool {
        let moved = |d: &skjal::Document| {
            let state = d.state();
            let saves = matches!(state, DocState::Saving { .. });
            !d.read_only() && (saves || is_unsaved(state) || d.disk() != began)
        };
        self.docs.docs().text_doc(id, moved).unwrap_or(false)
    }

    fn say_cut(&mut self, path: &Path) {
        let text = "The file is shorter now. It was read again.".to_owned();
        self.file_notice(path, "cut", Some(text));
    }

    /// The answer of the read with number TICKET of the file PATH.
    fn take_file(
        &mut self,
        path: PathBuf,
        ticket: u64,
        got: villa::Result<Answer>,
        head: bool,
        watches: Vec<eitri::watch::Watch>,
        stat: Option<(u64, u64)>,
    ) {
        let Some(file) = self
            .panes
            .files
            .get_mut(&path)
            .filter(|f| f.reads.iter().any(|r| r.look == ticket))
        else {
            (self.panes.closer)(Box::new((watches, got.ok())));
            return;
        };
        // the start of a large file carries the watches, its whole none
        if !watches.is_empty() {
            let before = std::mem::replace(&mut file.watches, watches);
            (self.panes.closer)(Box::new(before));
        }
        // a place in the file says which text it is a place in
        if std::mem::replace(&mut file.stat, stat) != stat {
            self.restore.mark(true);
        }
        file.refused = match &got {
            Err(e) if !matches!(file.shows, Shows::Text(_)) => Some(e.kind()),
            _ => None,
        };
        let began = file
            .reads
            .iter()
            .find(|r| r.look == ticket)
            .and_then(|r| r.began);
        if !head {
            let now = stund::Instant::now();
            let took = file
                .reads
                .iter()
                .find(|r| r.look == ticket)
                .and_then(|r| r.started)
                .map_or(Duration::ZERO, |t| now.saturating_duration_since(t));
            file.not_before = now.checked_add(pause_after(took));
            // it answered: its thread ends, and it is waited for no more
            file.reads.retain(|r| r.look != ticket);
        }
        // the first answer counts for every tab of the file
        for r in file.reads.iter().filter(|r| r.look != ticket) {
            r.stop.cancel();
            self.asks.abandon(r.look);
        }
        file.reads.retain(|r| r.look == ticket);
        // the read whose start shows is the file's from here: it ends with the file's last tab, not with the tab that
        // asked it
        for r in &mut file.reads {
            r.tab = None;
        }
        let mut again = !head && std::mem::take(&mut file.again);
        let deleted_before = file.gone;
        let (old, was_gone) = match file.shows {
            Shows::Text(id) => (Some(id), file.gone),
            _ => (None, false),
        };
        match got {
            Ok(Answer::Old) => again = true,
            Ok(Answer::Looked { cut }) => {
                if let Some(id) = old {
                    self.looked(&path, id);
                    self.say_no_colours(&path, id);
                }
                if cut && !was_gone {
                    self.say_cut(&path);
                }
            }
            // the text was typed in or saved since the look: the next one asks the user
            Ok(Answer::Text(doc)) if old.is_some_and(|id| self.moved_on(id, began)) => {
                (self.panes.closer)(doc);
                again = true;
            }
            Ok(Answer::Text(doc)) => {
                let doc = self.named(*doc);
                if let Some(file) = self.panes.files.get_mut(&path) {
                    file.tries = 0;
                }
                let size = doc.buffer().len_bytes();
                let docs = self.docs.documents();
                let (id, cut) = match old {
                    Some(id) => {
                        // the whole of a huge file is not shorter than its start
                        let cut = !was_gone
                            && docs
                                .text_doc(id, |d| d.buffer().len_bytes() > size)
                                .unwrap_or(false);
                        let before = docs.reload_text(&mut self.engine, doc);
                        (self.panes.closer)(Box::new(before));
                        self.pastes_lost(&path, id);
                        (id, cut)
                    }
                    None => (docs.open_text(doc), false),
                };
                self.set_file(&path, Shows::Text(id), false);
                self.retab();
                self.file_notice(&path, "failed", None);
                if old.is_none() {
                    self.unsaved.has_text(&path);
                    self.looked(&path, id);
                }
                if was_gone {
                    self.file_notice(&path, "deleted", None);
                }
                if cut {
                    self.say_cut(&path);
                }
                // the start of a large file is small: its whole says whether it is too large for colours
                if !head {
                    self.say_no_colours(&path, id);
                }
            }
            // the file changed under the read: when no watch said so, it is read again, a few times
            Err(e) if e.kind() == villa::Kind::Conflict => {
                if !again && !self.try_again(&path) {
                    let why = "The file changes too fast to be read.".to_owned();
                    match old {
                        Some(_) => self.not_read(&path, &why),
                        None => self.set_file(&path, Shows::Why(why), false),
                    }
                } else {
                    again = true;
                }
            }
            // a text that cannot be edited: one that can looks at the file itself
            Err(e) if old.is_some() && e.kind() == villa::Kind::NotFound => {
                if !was_gone {
                    if let Some(file) = self.panes.files.get_mut(&path) {
                        file.gone = true;
                    }
                    self.say_deleted(&path);
                }
            }
            // it was typed in since the look: the next one asks the user
            Err(_) if old.is_some() && self.is_mine(&path) => again = true,
            // a reload that fails keeps the text that shows
            Err(e) if old.is_some() => {
                self.not_read(&path, &reason(&e));
            }
            Err(e) => self.set_file(&path, Shows::Why(reason(&e)), false),
        }
        for tab in self.tabs_of_file(&path) {
            self.show_tab(tab);
        }
        // a text that was read again may have moved the cursor, which the status bar says; one that a restart brings back
        // is not saved
        if old.is_some() || deleted_before != self.is_gone(&path) || self.is_mine(&path) {
            self.sync_chrome();
            self.all_dirty();
        }
        if again {
            self.start_read(path, None);
        }
    }

    /// Whether the file PATH may be read once more after a read that it changed under.
    fn try_again(&mut self, path: &Path) -> bool {
        self.panes.files.get_mut(path).is_some_and(|f| {
            f.tries += 1;
            f.tries <= TRIES
        })
    }

    /// The read of the file PATH that runs ends as one that the file changed under: for a test, which cannot time a
    /// write into a read.
    #[doc(hidden)]
    pub fn conflict_a_read(&mut self, path: &Path) {
        let Some(ticket) = self
            .panes
            .files
            .get(path)
            .and_then(|f| f.reads.last())
            .map(|r| r.look)
        else {
            return;
        };
        let changed = villa::Error::conflict("the file changed under the read");
        let path = path.to_path_buf();
        let stat = self.stat_of(&path);
        self.take_file(path, ticket, Err(changed), false, Vec::new(), stat);
        // as the turn that takes a read does (`App::poll_hub`): the windows draw again
        self.all_dirty();
    }

    fn set_file(&mut self, path: &Path, shows: Shows, gone: bool) {
        if let Some(file) = self.panes.files.get_mut(path) {
            file.shows = shows;
            file.gone = gone;
        }
    }

    fn tabs_of_file(&self, path: &Path) -> Vec<u64> {
        self.panes
            .tabs
            .iter()
            .filter(|(_, t)| t.path.as_deref() == Some(path))
            .map(|(id, _)| *id)
            .collect()
    }

    /// Say TEXT about the file PATH under the word ABOUT, or take that notice away when TEXT is none.
    fn file_notice(&mut self, path: &Path, about: &str, text: Option<String>) {
        self.post_about(path, about, Level::Info, "", text);
    }

    /// A later read of the file PATH, whose text shows, failed for the reason WHY.
    fn not_read(&mut self, path: &Path, why: &str) {
        let text = format!("{why} {SHOWS_LAST}");
        self.post_about(path, "failed", Level::Info, "could not be read", Some(text));
    }

    /// [`App::file_notice`] at LEVEL; the title is the file's name, then WHAT happened to it.
    fn post_about(
        &mut self,
        path: &Path,
        about: &str,
        level: Level,
        what: &str,
        text: Option<String>,
    ) {
        let name = path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        self.notices.post(Notice {
            source: "view".into(),
            level,
            title: format!("{name} {what}").trim_end().to_owned(),
            clear: text.is_none(),
            text: text.unwrap_or_default(),
            // path text, so that two names that look alike are two notices
            key: Some(DedupTag(format!("{about}:{}", path_text::encode(path)))),
            ..Notice::default()
        });
    }

    /// A file that is too large for colours says so, once for a session.
    fn say_no_colours(&mut self, path: &Path, doc: DocId) {
        let Some(limit) = self.panes.highlighting.as_ref().map(|h| h.limit) else {
            return;
        };
        let off = self.docs.documents().text_doc(doc, |d| {
            (d.language.0 != "text")
                .then(|| mynd::HighlightOff::above_limit(d.buffer().len_bytes() as u64, limit))
                .flatten()
        });
        if let Ok(Some(off)) = off
            && self.panes.told.say(&off)
        {
            let text = "This file is too large for syntax colours.".to_owned();
            self.file_notice(path, "no-colours", Some(text));
        }
    }

    /// Take what the reading threads read (never waits). An answer for a file that was closed meanwhile is dropped.
    pub(crate) fn take_read(&mut self) {
        while let Ok(read) = self.panes.rx.try_recv() {
            match read {
                Read::Grammars(number, languages, g) => {
                    // only the newest read counts, and only when it changes what colours
                    if number == self.panes.loads {
                        self.panes.no_colours = false;
                        // a parser may have been built since
                        self.colours_again();
                        let changed = languages != self.panes.languages;
                        if changed {
                            self.take_languages(languages);
                        }
                        if changed || self.colours_change(&g) {
                            let post = self.post.clone();
                            self.colour_with(*g, Arc::new(move || post.send(Msg::Pane)));
                        }
                    }
                }
                Read::NoGrammars(number) => {
                    if number == self.panes.loads && self.panes.highlighting.is_none() {
                        self.panes.no_colours = true;
                        self.docs.documents().drop_guards(None);
                    }
                }
                Read::File {
                    path,
                    ticket,
                    got,
                    head,
                    watches,
                    stat,
                } => self.take_file(path, ticket, got, head, watches, stat),
                Read::Changed(path) => self.file_changed(path),
                Read::Done(then) => then(self),
            }
        }
        // a read that answered abandoned the others, which may have waited for a place
        self.say_held();
    }

    /// Whether GRAMMARS differs from what colours now: a grammar came, went or was built anew.
    fn colours_change(&self, grammars: &Grammars) -> bool {
        let now = self.panes.highlighting.as_ref();
        now.is_none_or(|h| set_of(&h.grammars) != set_of(grammars))
    }

    fn colour_with(&mut self, grammars: Grammars, wake: mynd::view::Wake) {
        let Some(pool) = self.panes.parsers.as_ref().map(|p| p.handle()) else {
            return;
        };
        let limit = self
            .settings()
            .get::<i64>("view.highlight-above")
            .map_or(0, |n| u64::try_from(n).unwrap_or(0));
        self.colour_under(grammars, pool, limit, wake);
    }

    /// Colours by GRAMMARS from now on, for a test: files above LIMIT bytes show none.
    #[doc(hidden)]
    pub fn colour_now(&mut self, grammars: Grammars, limit: u64) -> villa::Result<()> {
        let parsers = match &self.panes.parsers {
            Some(parsers) => parsers.clone(),
            None => parser_pool()?,
        };
        let pool = parsers.handle();
        self.panes.parsers = Some(parsers);
        self.colour_under(grammars, pool, limit, Arc::new(|| {}));
        Ok(())
    }

    fn colour_under(
        &mut self,
        grammars: Grammars,
        pool: saman::Handle,
        limit: u64,
        wake: mynd::view::Wake,
    ) {
        let h = mynd::Highlighting {
            grammars: Arc::new(grammars),
            languages: self.panes.languages.clone(),
            pool,
            limit,
            wake,
        };
        self.panes.highlighting = Some(h.clone());
        self.docs.documents().set_highlighting(h);
        // a file that was read before the grammars came has not been told why it has no colour
        let shown: Vec<(PathBuf, DocId)> = self
            .panes
            .files
            .iter()
            .filter_map(|(path, f)| match f.shows {
                Shows::Text(doc) => Some((path.clone(), doc)),
                Shows::Nothing | Shows::Why(_) => None,
            })
            .collect();
        for (path, doc) in shown {
            self.say_no_colours(&path, doc);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::Sender;

    /// A file that counts what is read of it.
    struct Counted(u64);

    impl std::io::Read for Counted {
        fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
            into.fill(0);
            self.0 += into.len() as u64;
            Ok(into.len())
        }
    }

    #[test]
    fn a_binary_file_is_known_before_the_rest_of_it_is_read() {
        let mut file = Counted(0);
        assert!(!is_text(&head_of(&mut file).expect("the head")));
        assert!(file.0 <= SNIFF as u64, "{} bytes read", file.0);
    }

    #[test]
    fn a_read_whose_tab_is_closed_ends_without_reading_on() {
        let mut file = tempfile::tempfile().expect("a file");
        let stop = saman::Cancel::new();
        stop.cancel();
        assert!(read_to_limit(&mut file, Vec::new(), 10, &stop).is_err());
    }

    #[test]
    fn a_read_that_took_long_is_followed_by_a_long_pause() {
        assert_eq!(pause_after(Duration::ZERO), GAP);
        assert_eq!(pause_after(Duration::from_secs(7)), Duration::from_secs(7));
    }

    #[test]
    fn the_newest_read_of_the_grammars_wins() {
        saman::entry(|b| {
            let lock = stig::var("DRGNX_PACK_LOCK").expect("the check sets DRGNX_PACK_LOCK");
            let dir = stig::var("DRGNX_PACK_GRAMMARS").expect("the check sets DRGNX_PACK_GRAMMARS");
            let g = Grammars::load_lock(b, Path::new(&lock), Path::new(&dir)).expect("grammars");
            let mut app = App::new(b).expect("an app");
            app.colour_now(g, 1).expect("colours");
            let now = app.grammar_names();
            app.panes.loads = 2;
            let old = Read::Grammars(1, skald::builtin::opened(), Box::default());
            saman::delivered(app.panes.tx.send(old), "the old read");
            app.take_read();
            assert_eq!(app.grammar_names(), now, "an older read is dropped");
            let new = Read::Grammars(2, skald::builtin::opened(), Box::default());
            saman::delivered(app.panes.tx.send(new), "the new read");
            app.take_read();
            assert_eq!(app.grammar_names(), Some(Vec::new()));
        })
        .expect("the test's thread");
    }

    /// Proves: a parse that holds its thread until its time ends does not hold the parse of another file.
    #[test]
    fn a_parse_that_holds_a_thread_does_not_hold_the_next_one() {
        let parsers = parser_pool().expect("a pool");
        let ended = saman::Cancel::new();
        let until = ended.clone();
        let (started, began) = mpsc::channel();
        let slow = parsers.spawn("test:slow-parse", async move {
            saman::delivered(started.send(()), "the test");
            // as a parse does: in one poll, until it is stopped
            while !until.is_cancelled() {
                std::thread::yield_now();
            }
        });
        let (done, next) = mpsc::channel();
        saman::entry(|b| {
            saman::recv_timeout(b, &began, Duration::from_secs(10)).expect("the first starts");
            let fast = parsers.spawn("test:fast-parse", async move {
                saman::delivered(done.send(()), "the test");
            });
            let ran = saman::recv_timeout(b, &next, Duration::from_secs(10));
            ended.cancel();
            drop(fast);
            ran.expect("the next one runs while the first one holds its thread");
        })
        .expect("the test's thread");
        drop(slow);
    }

    /// A value that says on which thread it is dropped.
    struct Where(Sender<std::thread::ThreadId>);

    impl Drop for Where {
        fn drop(&mut self) {
            saman::delivered(self.0.send(std::thread::current().id()), "the test");
        }
    }

    #[test]
    fn what_a_closed_file_held_is_dropped_on_a_thread_of_its_own() {
        let (tx, rx) = mpsc::channel();
        drop_on_a_thread(Box::new(Where(tx)));
        let there = saman::entry(|b| saman::recv_timeout(b, &rx, Duration::from_secs(10)))
            .expect("entry")
            .expect("the drop ends");
        assert_ne!(there, std::thread::current().id(), "the drop ran here");
    }
}

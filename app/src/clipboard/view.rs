//! The Clipboard views: one for each window that has it open. [`Views`] keeps what the user chose in each (the search, the
//! filter, the selected row), and [`App::sync_clipboard`] brings what it draws to the pieces, the deletions and the target
//! of now. It runs at the end of each turn, so it needs no timer and no event of its own, and with no view open it does
//! nothing.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, mpsc};

use mynd::Obj;
use mynd::view::{TextPos, ViewModel};
use saman::Cancel;
use skald::builtin::Languages;
use skjal::{Document, LanguageId};
use skra::DocId;
use skra::pieces::{NoDisk, Origin};
use skra::places::{self, Kept};
use smidja::TabId;
use tafl::{AnyObj, Engine, SlabId, Splice};
use vefr::Bias;

use super::change::Edit;
use super::closed::Closed;
use super::marks::{Marks, ordinal};
use super::owner::{Act, now_ms};
use super::page::{self, Core, Mark, Page, PieceRow};
use super::rows::{self, Filter, Here, Kind, Question, Row, RowId};
use super::small::Small;
use super::target::Target;
use crate::frame::App;
use crate::link::Msg;
use crate::models::Keep;
use crate::parts::{ENTER, Says, plural};

/// A search through more bytes than this runs on a thread of its own.
const SEARCH_HERE: usize = 256 << 10;
/// A text of more bytes than this is read into its view on a thread of its own, only its first part is marked, and it
/// cannot be edited.
pub(super) const TEXT_HERE: usize = 1 << 20;
/// So many places of the words are marked in the text of the piece, and in a row.
const MARKS: usize = 1000;
const ROW_MARKS: usize = 100;
/// So many lines of the text show below the list.
const LINES: usize = 10;
/// An origin of more characters is cut where there are no columns.
const LONG: usize = 18;

/// What a thread of a view found.
enum Came {
    Rows(Vec<Row>),
    Text(Box<Document>),
}

/// The tab, the number of the search or the text, and what came.
type Find = (u64, u64, Came);

/// A search that runs.
struct Waits {
    number: u64,
    cancel: Cancel,
    /// The place of the row that is selected then; none: the selected one stays.
    first: Option<usize>,
}

impl Drop for Waits {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// What a button or a row asks: its command, its object, and which press in a row it was.
pub(super) struct Press {
    pub os: u64,
    pub id: String,
    pub arg: Option<AnyObj>,
    pub count: u32,
}

/// The deletions of an open text, as they were at its version.
struct Texts {
    version: u64,
    /// The project and the file.
    place: (PathBuf, PathBuf),
    rows: Vec<Row>,
}

/// Where the text of a piece was.
pub(super) struct Place {
    pub tab: TabId,
    pub line: usize,
    /// A copied text, which may be there still.
    pub text: Option<Arc<str>>,
    /// The step that took the text away.
    pub step: Option<skra::EventId>,
}

pub(crate) struct Views {
    /// By the tab.
    pub(super) open: BTreeMap<u64, View>,
    /// The models of the closed views, and of the rows and the marks that no view shows.
    spare: Vec<Core>,
    spare_rows: Vec<Obj<PieceRow>>,
    spare_marks: Vec<Obj<Mark>>,
    slab: Option<SlabId>,
    texts: BTreeMap<DocId, Texts>,
    /// The deletions of the files that are not open.
    pub(crate) closed: Closed,
    /// Another number after each change of `texts` and `closed`.
    pub(super) deletions: u64,
    /// The marked rows of each window.
    pub(super) marks: BTreeMap<u64, Marks>,
    /// The texts of each window that had the keys, the last one last ([`super::target`]).
    pub(crate) targets: BTreeMap<u64, Vec<TabId>>,
    pub(super) presses: VecDeque<Press>,
    came: (mpsc::Sender<Find>, mpsc::Receiver<Find>),
    /// The last number that a search or a text has.
    last: u64,
    /// The place that a tab shows once its file is read.
    pub(super) place: Option<Place>,
    /// The name of the desktop; empty when it says none.
    pub(crate) desktop: String,
}

impl Default for Views {
    fn default() -> Views {
        Views {
            open: BTreeMap::new(),
            spare: Vec::new(),
            spare_rows: Vec::new(),
            spare_marks: Vec::new(),
            slab: None,
            texts: BTreeMap::new(),
            deletions: 0,
            closed: Closed::default(),
            marks: BTreeMap::new(),
            targets: BTreeMap::new(),
            presses: VecDeque::new(),
            came: mpsc::channel(),
            last: 0,
            place: None,
            desktop: stig::var(stig::DESKTOP_VAR)
                .and_then(|names| names.rsplit(':').next().map(str::to_owned))
                .unwrap_or_default(),
        }
    }
}

/// What a preview shows: the text of a row, or the marked rows at a revision of the marks.
enum Shown {
    Row(Arc<str>),
    Marks(u64),
}

/// A text that shows in view VIEW as a preview.
struct Preview {
    view: Obj<ViewModel>,
    what: Shown,
    /// With the indent of its place.
    indent: bool,
}

impl Preview {
    fn is(&self, other: &Preview) -> bool {
        let same = match (&self.what, &other.what) {
            (Shown::Row(a), Shown::Row(b)) => Arc::ptr_eq(a, b),
            (Shown::Marks(a), Shown::Marks(b)) => a == b,
            _ => false,
        };
        same && self.view == other.view && self.indent == other.indent
    }
}

/// What goes when the user says yes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Asks {
    /// The pinned row.
    Row(RowId),
    /// Each piece that has no pin.
    All,
    /// The new words of the edit.
    Edit,
}

/// One view.
pub(super) struct View {
    pub os: u64,
    pub core: Core,
    pub filter: Filter,
    /// Only the project of the window.
    pub here: bool,
    /// The user did nothing in it yet, and the text of another program is perhaps still read: the newest row is selected.
    pub opened: bool,
    /// Its tab is the one that the window works in.
    front: bool,
    pub filters_open: bool,
    pub text_open: bool,
    pub more_open: bool,
    /// It is the small list over the text, and no tab.
    pub small: Option<Small>,
    /// The lines of a piece get the indent of the place where it goes in.
    pub indent: bool,
    /// The search came here with the row that was selected in another view: that row stays selected.
    pub brings: bool,
    /// The row that was selected when the view was left. It is selected again when it comes into the list, unless the user
    /// selects one before.
    back: Option<RowId>,
    /// What the user is asked about before it goes.
    pub asks: Option<Asks>,
    /// The user pressed Enter while a search ran; true when the keys stay.
    pub enter: Option<bool>,
    /// What the user has to know now; the next key ends it.
    pub line: String,
    /// The selected row, and where it was: when it goes, the row that comes to its place is selected.
    pub picked: Option<RowId>,
    at: usize,
    /// The list has to show the selection of `picked`.
    pub select: bool,
    /// All rows, and those that the question has.
    pub all: Vec<Row>,
    listed: Vec<Row>,
    /// What `all` was made from.
    seen: Option<(u64, u64, Here)>,
    /// What `listed` answers; with `waits`, what it will answer.
    asked: Option<Question>,
    waits: Option<Waits>,
    /// `listed` is not drawn yet.
    stale: bool,
    /// The objects of `listed`, each with the number of its row.
    own: Vec<(u64, Obj<PieceRow>)>,
    /// The text of the piece that shows or is on its way, its document, and the number it waits for.
    pub shown: Option<(RowId, Arc<str>)>,
    pub doc: Option<DocId>,
    text_no: u64,
    text_waits: Option<u64>,
    /// The words that are marked in the text, and the marks.
    pub marked: Vec<String>,
    marks: Vec<Obj<Mark>>,
    /// The revision of the window's marked rows that is drawn.
    marks_seen: u64,
    /// The user edits the text of the selected piece.
    pub edit: Option<Edit>,
    /// The user gives this row a name.
    pub naming: Option<RowId>,
    /// What shows in the target as a preview.
    preview: Option<Preview>,
    said: String,
    /// An act said something in this turn, which the preview after it does not talk over.
    spoke: bool,
    drawn: Page,
}

fn blank_row() -> PieceRow {
    PieceRow {
        heading: String::new(),
        icon: "copy",
        named: false,
        gone: false,
        text: String::new(),
        marks: Keep(Vec::new()),
        lines: String::new(),
        origin: String::new(),
        long: false,
        time: String::new(),
        says: String::new(),
        mark: PieceRow::NO_BOXES,
    }
}

fn blank_page() -> Page {
    Page {
        empty: true,
        none: String::new(),
        none_more: String::new(),
        look_in: false,
        filter: 0,
        here: false,
        strip: String::new(),
        paused: false,
        text_no: 0,
        text_rows: 0,
        line_high: 0,
        first_line: 1,
        from: String::new(),
        place: false,
        note: String::new(),
        note_failed: false,
        everywhere: false,
        act: "Paste".to_owned(),
        act_cmd: "clipboard.paste",
        act_off: true,
        no_text: true,
        asks: Says::default(),
        asks_no: "",
        asks_yes: "",
        outside: false,
        desktop: String::new(),
        filters_open: false,
        text_open: false,
        more_open: false,
        said: String::new(),
        place_key: String::new(),
        delete_key: String::new(),
        back_key: String::new(),
        when: String::new(),
        replace: false,
        indent: false,
        passive: false,
        older_key: String::new(),
        indent_key: String::new(),
        replace_key: String::new(),
        act_key: ENTER.to_owned(),
        edit_key: String::new(),
        pin_key: String::new(),
        pinned: false,
        has_marks: false,
        editing: false,
        naming: false,
    }
}

impl View {
    fn new(os: u64, core: Core) -> View {
        View {
            os,
            core,
            filter: Filter::All,
            here: false,
            opened: true,
            front: false,
            filters_open: false,
            text_open: false,
            more_open: false,
            small: None,
            indent: false,
            brings: false,
            back: None,
            asks: None,
            enter: None,
            line: String::new(),
            picked: None,
            at: 0,
            select: true,
            all: Vec::new(),
            listed: Vec::new(),
            seen: None,
            asked: None,
            waits: None,
            stale: true,
            own: Vec::new(),
            shown: None,
            doc: None,
            text_no: 0,
            text_waits: None,
            marked: Vec::new(),
            marks: Vec::new(),
            marks_seen: 0,
            edit: None,
            naming: None,
            preview: None,
            said: String::new(),
            spoke: false,
            drawn: blank_page(),
        }
    }

    /// What it keeps. The row at the top is not kept while the user did nothing: the next start has the newest one there.
    pub(crate) fn kept(&self) -> Kept {
        let View {
            filter,
            here,
            opened,
            picked,
            back,
            // each is of one moment, or what the user types
            front: _,
            filters_open: _,
            text_open: _,
            more_open: _,
            small: _,
            indent: _,
            brings: _,
            asks: _,
            enter: _,
            line: _,
            naming: _,
            edit: _,
            // made from the pieces
            os: _,
            core: _,
            at: _,
            select: _,
            all: _,
            listed: _,
            seen: _,
            asked: _,
            waits: _,
            stale: _,
            own: _,
            shown: _,
            doc: _,
            text_no: _,
            text_waits: _,
            marked: _,
            marks: _,
            marks_seen: _,
            preview: _,
            said: _,
            spoke: _,
            drawn: _,
        } = self;
        let chosen = back.or(picked.filter(|_| !opened));
        Kept::Clipboard(places::Clipboard {
            chosen: chosen.and_then(|id| match id {
                RowId::Piece(id) => Some(places::Piece::Kept(id)),
                RowId::Deletion(doc, event) => Some(places::Piece::Deleted(doc, event)),
                RowId::NotKept => None,
            }),
            filter: Filter::ALL.iter().position(|f| f == filter).unwrap_or(0) as u8,
            here: *here,
        })
    }

    /// It had KEPT when it was left.
    fn come_back(&mut self, kept: &places::Clipboard) {
        let filter = Filter::ALL.get(usize::from(kept.filter));
        self.filter = filter.copied().unwrap_or(Filter::All);
        self.here = kept.here;
        self.back = kept.chosen.map(|p| match p {
            places::Piece::Kept(id) => RowId::Piece(id),
            places::Piece::Deleted(doc, event) => RowId::Deletion(doc, event),
        });
        self.opened = self.back.is_none();
    }

    /// The selected row.
    pub fn row(&self) -> Option<&Row> {
        self.listed.get(self.at)
    }

    pub fn has_rows(&self) -> bool {
        !self.listed.is_empty()
    }

    /// Whether the rows of the question are still looked for.
    pub fn waits(&self) -> bool {
        self.waits.is_some()
    }

    /// The row of the object IT.
    pub fn row_of(&self, it: AnyObj) -> Option<RowId> {
        self.listed.get(self.place_of(it)?).map(|r| r.id)
    }

    /// Where the row of the object IT is now: the rows can be other ones than those that are drawn.
    fn place_of(&self, it: AnyObj) -> Option<usize> {
        let it = it.downcast::<PieceRow>()?;
        let at = self.own.iter().position(|(_, o)| *o == it)?;
        let n = self.own[at].0;
        if self.listed.get(at).is_some_and(|r| number(r.id) == n) {
            return Some(at);
        }
        self.listed.iter().position(|r| number(r.id) == n)
    }

    /// A screen reader says WHAT, also when it is what it said last.
    pub fn say(&mut self, what: String) {
        let again = self.said == what;
        self.said = if again { format!("{what} ") } else { what };
        self.spoke = true;
    }

    /// The preview shows again at the next sync, at the cursors of then.
    pub fn preview_again(&mut self) {
        self.preview = None;
    }

    /// ID is the selected row.
    fn pick(&mut self, id: Option<RowId>) {
        if self.picked != id {
            self.picked = id;
            self.asks = None;
            self.naming = None;
            self.line.clear();
        }
    }

    /// The list has ROWS now. The selected row stays the selected one, wherever it is now; with FIRST that row is.
    fn list(&mut self, rows: Vec<Row>, first: Option<usize>) {
        self.listed = rows;
        self.stale = true;
        let back = self.back;
        if let Some(at) = self.listed.iter().position(|r| Some(r.id) == back) {
            (self.at, self.back, self.select) = (at, None, true);
            self.pick(self.row().map(|r| r.id));
            return;
        }
        let picked = self.picked.filter(|_| first.is_none());
        let at = picked.and_then(|id| self.listed.iter().position(|r| r.id == id));
        if let Some(at) = at {
            self.at = at;
            return;
        }
        let last = self.listed.len().saturating_sub(1);
        self.at = first.unwrap_or(self.at).min(last);
        self.pick(self.row().map(|r| r.id));
        self.select = true;
    }

    /// The row ID is the selected one, when it is in the list or comes there.
    pub fn choose(&mut self, id: RowId) {
        self.pick(Some(id));
        (self.opened, self.back) = (false, None);
        self.select = true;
        if let Some(at) = self.listed.iter().position(|r| r.id == id) {
            self.at = at;
        }
    }

    /// The rows of the list.
    pub fn rows(&self) -> &[Row] {
        &self.listed
    }

    /// The object of the row at AT of the list, once it is drawn.
    pub fn object_at(&self, at: usize) -> Option<Obj<PieceRow>> {
        let n = number(self.listed.get(at)?.id);
        self.own.iter().find(|(m, _)| *m == n).map(|(_, o)| *o)
    }

    /// What the user has to know of ROW, a deleted piece or a deletion: that a file has its text in its history.
    pub fn still_in(&self, row: &Row) -> Option<String> {
        let file = match row.kind {
            Kind::Deleted => row.place().1,
            Kind::Gone => {
                let mut deleted = self.all.iter().filter(|r| r.kind == Kind::Deleted);
                deleted.find(|r| r.text.contains(&*row.text))?.place().1
            }
            _ => None,
        };
        file.map(|f| format!("It is still in the history of {}.", name_of(f)))
    }
}

/// A stable number for a row: it keeps its object while it is in the list.
fn number(id: RowId) -> u64 {
    let mut h = DefaultHasher::new();
    id.hash(&mut h);
    h.finish()
}

/// The name of the file or the folder PATH.
pub(super) fn name_of(path: &Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    name.to_string_lossy().into_owned()
}

/// The language of LANGUAGES that the name of the file PATH says.
fn language<'a>(languages: &'a Languages, path: Option<&Path>) -> Option<&'a str> {
    path.and_then(|p| languages.language_of(p))
}

/// The place of the text with the number NO, a piece from the file PATH, which no other document has, and its language.
fn place(languages: &Languages, no: u64, path: Option<&Path>) -> (PathBuf, LanguageId) {
    let name = path.map_or_else(|| "text".to_owned(), name_of);
    let place = Path::new("clipboard").join(no.to_string()).join(name);
    (
        place,
        LanguageId(language(languages, path).unwrap_or("text").to_owned()),
    )
}

/// TEXT as a document that nobody can change, at its [`place`].
fn made(languages: &Languages, no: u64, path: Option<&Path>, text: &str) -> Document {
    let (place, language) = place(languages, no, path);
    let mut doc = Document::made(&place, text);
    doc.language = language;
    doc
}

/// The places FOUND (bytes, in order) of TEXT in characters.
fn in_chars(text: &str, found: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let (mut byte, mut chars) = (0, 0);
    let mut to = |at: usize| {
        chars += text[byte..at].chars().count();
        byte = at;
        chars
    };
    found.iter().map(|(a, z)| (to(*a), to(*z))).collect()
}

/// How many lines ROW has, in words.
pub(super) fn lines_of(row: &Row) -> String {
    plural(row.lines().unwrap_or(1), "line")
}

/// The number of the small list of window OS. The tabs, which count from 0, never get there.
pub(crate) fn small_of(os: u64) -> u64 {
    (1 << 63) | os
}

/// Whether TAB is the number of a small list.
pub(super) fn is_small(tab: u64) -> bool {
    tab >> 63 == 1
}

/// The press of the Enter in window OS that waited; STAY: the keys stay in the list.
fn enter(os: u64, stay: bool) -> Press {
    let id = if stay {
        "clipboard.paste-stay"
    } else {
        "clipboard.paste"
    };
    Press {
        os,
        id: id.to_owned(),
        arg: None,
        count: 1,
    }
}

impl Views {
    /// Models for a view: those of a closed one, or new ones.
    fn core(&mut self, e: &mut Engine) -> Core {
        if let Some(core) = self.spare.pop() {
            return core;
        }
        let slab = *self.slab.get_or_insert_with(|| {
            e.slab(tafl::InstanceKey {
                doc: "clipboard".into(),
                path: Arc::from(&[][..]),
            })
        });
        let (rows, marks) = (e.list::<PieceRow>(), e.list::<Mark>());
        Core {
            page: e.write(tafl::Origin::Model, |w| w.insert(blank_page())),
            rows,
            marks,
            words: e.state(slab, String::new()),
            name: e.state(slab, String::new()),
            text: Rc::new(Cell::new(None)),
        }
    }

    /// The deletions of all files are read again: a text was deleted from them.
    pub(crate) fn read_again(&mut self) {
        self.texts.clear();
        self.closed.clear();
        self.deletions += 1;
    }

    /// The deletions of the open texts are from TIME_MS, for a picture that is the same at each time of the day.
    pub(crate) fn hold_deletions_at(&mut self, time_ms: u64) {
        for text in self.texts.values_mut() {
            for row in &mut text.rows {
                row.time_ms = time_ms;
            }
        }
        self.deletions += 1;
    }
}

impl App {
    /// Tab TAB of window OS has the Clipboard view, in the document NAME.
    pub(crate) fn bind_clipboard(&mut self, tab: u64, os: u64, name: &str) {
        if let Some(v) = self.clip.open.get_mut(&tab) {
            let from = std::mem::replace(&mut v.os, os);
            if from != os {
                // another window has other marks
                (v.seen, v.marks_seen) = (None, u64::MAX);
            }
            return;
        }
        let core = self.clip.core(&mut self.engine);
        page::install(self.docs.documents(), name, tab, &core);
        let mut v = View::new(os, core);
        if let Some(Kept::Clipboard(kept)) = self.page_comes(tab) {
            v.come_back(&kept);
        }
        self.clip.open.insert(tab, v);
    }

    /// What the Clipboard view of tab TAB keeps.
    pub(crate) fn clipboard_kept(&self, tab: u64) -> Option<Kept> {
        self.clip.open.get(&tab).map(View::kept)
    }

    /// The small list SMALL of window OS is there, in the document NAME, which draws it with INSTALL.
    pub(super) fn bind_small(
        &mut self,
        os: u64,
        name: &str,
        small: Small,
        install: impl FnOnce(&mut mynd::Documents, &str, u64, &Core),
    ) {
        let core = self.clip.core(&mut self.engine);
        install(self.docs.documents(), name, small_of(os), &core);
        let mut v = View::new(os, core);
        v.small = Some(small);
        self.clip.open.insert(small_of(os), v);
    }

    /// Tab TAB is gone, and its Clipboard view with it. What was deleted there cannot come back.
    pub(crate) fn unbind_clipboard(&mut self, tab: u64) {
        let Some(mut v) = self.clip.open.remove(&tab) else {
            return;
        };
        self.end_edit(&mut v, true);
        self.end_clip_preview(&mut v);
        self.close_piece(&mut v);
        self.mark_text(&mut v, &[]);
        v.listed.clear();
        self.write_rows(&mut v, &Here::default(), &[]);
        let core = v.core.clone();
        self.engine.write(tafl::Origin::Model, |w| {
            core.page.update(w, |m| *m = blank_page());
            core.words.set(w, String::new());
            core.name.set(w, String::new());
        });
        self.pieces.take(Act::ViewClosed(tab));
        self.clip.spare.push(core);
    }

    /// Window OS closes: its Clipboard goes, and its targets.
    pub(crate) fn close_clipboards(&mut self, os: u64) {
        let open = self.clip.open.iter().filter(|(_, v)| v.os == os);
        for tab in open.map(|(tab, _)| *tab).collect::<Vec<_>>() {
            self.unbind_clipboard(tab);
        }
        self.clip.targets.remove(&os);
        self.clip.marks.remove(&os);
    }

    /// The tabs that have a Clipboard view.
    pub(crate) fn clipboards(&self) -> Vec<u64> {
        let open = self.clip.open.keys().copied();
        open.filter(|tab| !is_small(*tab)).collect()
    }

    /// The documents were made again: each view is installed in the new ones, and its text gets a view there. The small
    /// lists were over the old ones.
    pub(crate) fn clipboard_again(&mut self, name: impl Fn(u64) -> String) {
        let small = self.clip.open.keys().copied().filter(|tab| is_small(*tab));
        for tab in small.collect::<Vec<_>>() {
            self.unbind_clipboard(tab);
        }
        // an edited text has no view in the new ones
        let open = self.clip.open.values_mut();
        let edits: Vec<_> = open.filter_map(|v| v.edit.take()).collect();
        for edit in edits {
            if let Err(why) = self.keep_edit(&edit) {
                tracing::warn!("an edited text is no piece: {why}");
            }
        }
        for (tab, v) in &mut self.clip.open {
            v.core.text.set(None);
            (v.shown, v.preview, v.select) = (None, None, true);
            if let Some(doc) = v.doc.take() {
                drop(self.docs.documents().close_text(doc));
            }
            page::install(self.docs.documents(), &name(*tab), *tab, &v.core);
        }
    }

    /// Whether tab TAB has a Clipboard view.
    pub(crate) fn is_clipboard(&self, tab: TabId) -> bool {
        self.clip.open.contains_key(&tab.0)
    }

    /// The tab whose Clipboard view shows the text of its piece in view VIEW.
    pub(crate) fn tab_of_piece(&self, view: Obj<ViewModel>) -> Option<TabId> {
        let mut open = self.clip.open.iter();
        open.find(|(_, v)| v.core.text.get() == Some(view))
            .map(|(tab, _)| TabId(*tab))
    }

    /// The view of the text of the piece in tab TAB.
    pub(crate) fn piece_view(&self, tab: TabId) -> Option<Obj<ViewModel>> {
        self.clip.open.get(&tab.0)?.core.text.get()
    }

    /// The tab of the Clipboard view of window OS that takes the keys: the small list, else the one that has the focus, or
    /// the one that the window works in while the focus is nowhere.
    pub(crate) fn clip_at(&self, os: u64) -> Option<u64> {
        let small = self.clip.open.get_key_value(&small_of(os));
        if let Some((small, _)) = small.filter(|(tab, v)| self.has_clip_keys(**tab, v)) {
            return Some(*small);
        }
        let mine = |(tab, v): &(&u64, &View)| v.os == os && !is_small(**tab);
        let mut open = self.clip.open.iter().filter(mine);
        let docs = self.docs.docs();
        let nowhere = docs.focused(os).is_none() && docs.wanted_view(os).is_none();
        let tab = if nowhere {
            open.find(|(_, v)| v.front)
        } else {
            open.find(|(tab, v)| self.has_clip_keys(**tab, v))
        };
        tab.map(|(tab, _)| *tab)
    }

    /// Whether the keys of the view's window are in the view V of tab TAB.
    pub(super) fn has_clip_keys(&self, tab: u64, v: &View) -> bool {
        if let Some(small) = &v.small {
            return !small.passive;
        }
        let docs = self.docs.docs();
        let view = docs.keys_view(v.os);
        if view.is_some() && view == v.core.text.get() {
            return true;
        }
        let Some(b) = docs.focused(v.os) else {
            return false;
        };
        let mine = [page::tag, page::list, page::alone, page::button, page::name];
        docs.tag(b)
            .is_some_and(|t| mine.iter().any(|f| f(tab) == t))
            || docs
                .focus_press(v.os)
                .is_some_and(|(cmd, _)| cmd.0.starts_with("clipboard."))
    }

    /// The project of window OS, and the day now.
    fn clip_here(&self, os: u64) -> Here {
        Here {
            project: self.root_at(os).map(Path::to_path_buf),
            day: stund::local(now_ms() / 1000).day,
        }
    }

    /// The project that a piece of the file PATH is from: a file outside the open project is of its folder.
    pub(crate) fn project_of(&self, path: &Path) -> PathBuf {
        let root = self.open_projects.holding(path).map(|p| p.root());
        root.or(path.parent()).unwrap_or(path).to_path_buf()
    }

    /// The newest deletion that the list of the Clipboard has, whether it is open or not.
    pub(super) fn newest_deletion(&mut self) -> Option<Row> {
        self.read_deletions();
        let texts = &self.clip.texts;
        let open = |path: &Path| texts.values().any(|t| t.place.1 == path);
        let mut rows = self.clip.closed.rows(self.pieces.limits(), open);
        rows.extend(texts.values().flat_map(|t| t.rows.iter().cloned()));
        rows.into_iter().max_by_key(|r| r.time_ms)
    }

    /// The words that the search of V looks for in vain, which the History of the project may have.
    pub(super) fn words_for_history(&self, v: &View) -> Option<String> {
        let asked = v.asked.as_ref().filter(|q| q.searches())?;
        let none = v.listed.is_empty() && !v.waits() && v.edit.is_none();
        let there = self.project_at(v.os).is_some() && self.has_history();
        (none && there).then(|| asked.words.trim().to_owned())
    }

    /// The deletions of the open texts, read again for each text that changed.
    fn read_deletions(&mut self) {
        let open = self.open_texts();
        let before = self.clip.texts.len();
        self.clip
            .texts
            .retain(|doc, _| open.iter().any(|(_, d)| d == doc));
        let mut changed = self.clip.texts.len() != before;
        for (path, id) in open {
            let place = (self.project_of(&path), path);
            let old = self.clip.texts.get(&id).filter(|o| o.place == place);
            let read = self.docs.docs().text_doc(id, |d| {
                let version = d.buffer().local_version();
                if old.is_some_and(|o| o.version == version) {
                    return None;
                }
                // the texts of a deletion that is known are not joined again
                let same = |x: &skjal::Deletion<'_>| {
                    let long = x.parts.iter().map(|p| p.len() + 1).sum::<usize>();
                    let mut rows = old?.rows.iter();
                    rows.find(|r| {
                        r.id == RowId::Deletion(id, x.id)
                            && r.time_ms == x.time_ms
                            && r.text.len() + 1 == long
                    })
                };
                let rows = d
                    .deletions()
                    .map(|x| match same(&x) {
                        Some(row) => row.clone(),
                        None => Row::deletion(id, &x, &place.0, &place.1),
                    })
                    // the text with a token in it is still in the undo steps, but the list does not show it
                    .filter(|r| !stig::secret::content(r.text.as_bytes()))
                    .collect();
                Some((version, rows))
            });
            if let Ok(Some((version, rows))) = read {
                let texts = Texts {
                    version,
                    place,
                    rows,
                };
                self.clip.texts.insert(id, texts);
                changed = true;
            }
        }
        self.clip.deletions += u64::from(changed);
    }

    /// Each Clipboard view shows what is so now; whether one of them changed.
    pub(crate) fn sync_clipboard(&mut self, b: &saman::Blocking) -> bool {
        let shown = self.show_place() | self.end_yanks();
        if self.clip.open.is_empty() {
            // the texts can be large, and nobody reads them now
            self.clip.texts.clear();
            self.clip.closed.clear();
            return shown;
        }
        self.read_deletions();
        self.read_all_closed();
        let mut changed = shown;
        let tabs: Vec<u64> = self.clip.open.keys().copied().collect();
        for tab in tabs {
            let Some(mut v) = self.clip.open.remove(&tab) else {
                continue;
            };
            changed |= self.sync_view(b, tab, &mut v);
            if is_small(tab) {
                self.clip.open.insert(tab, v);
                continue;
            }
            let (os, keys) = (v.os, self.has_clip_keys(tab, &v));
            v.front = self.current_tab(os) == Some(TabId(tab));
            // the tab with the keys is the one that its window works in
            let moves = keys && !v.front && self.docs.docs().wanted_view(os).is_none();
            v.front |= moves;
            self.clip.open.insert(tab, v);
            if moves {
                self.work_in_tab(os, TabId(tab));
                changed = true;
            }
        }
        changed
    }

    /// The threads of the views have something: whether a row or a text came. An Enter that waited for the rows is a
    /// press now.
    pub(crate) fn take_clip_finds(&mut self) -> bool {
        let mut closed = std::mem::take(&mut self.clip.closed);
        let mut some = closed.take(|path| self.is_private(path));
        self.clip.closed = closed;
        self.clip.deletions += u64::from(some);
        while let Ok((tab, number, came)) = self.clip.came.1.try_recv() {
            let Some(v) = self.clip.open.get_mut(&tab) else {
                continue;
            };
            match came {
                Came::Rows(rows) => {
                    let Some(w) = v.waits.take_if(|w| w.number == number) else {
                        continue;
                    };
                    v.list(rows, w.first);
                    if let Some(stay) = v.enter.take() {
                        self.clip.presses.push_back(enter(v.os, stay));
                    }
                }
                Came::Text(doc) => {
                    if v.text_waits.take_if(|n| *n == number).is_none() {
                        continue;
                    }
                    let Some(mut v) = self.clip.open.remove(&tab) else {
                        continue;
                    };
                    self.show_piece(&mut v, *doc);
                    self.clip.open.insert(tab, v);
                }
            }
            some = true;
        }
        some
    }

    fn sync_view(&mut self, b: &saman::Blocking, tab: u64, v: &mut View) -> bool {
        let group = page::tag(tab);
        if !v.select {
            let docs = self.docs.docs();
            let on = docs.selected_item(&mut self.engine, v.os, &group);
            if let Some(at) = on.and_then(|o| v.place_of(o)) {
                v.at = at;
                let on = v.row().map(|r| r.id);
                if v.picked != on {
                    v.back = None;
                }
                v.pick(on);
            }
        }
        let here = self.clip_here(v.os);
        let seen = (self.pieces.revision(), self.clip.deletions, here.clone());
        let fresh = v.seen.as_ref() != Some(&seen);
        if fresh {
            let texts = &self.clip.texts;
            let open = |path: &Path| texts.values().any(|t| t.place.1 == path);
            let mut deleted = self.clip.closed.rows(self.pieces.limits(), open);
            deleted.extend(texts.values().flat_map(|t| t.rows.iter().cloned()));
            v.all = rows::gather(&self.pieces, tab, deleted, &v.all);
            v.seen = Some(seen);
            if let Some(marks) = self.clip.marks.get_mut(&v.os) {
                let all: HashSet<RowId> = v
                    .all
                    .iter()
                    .filter(|r| r.has_text())
                    .map(|r| r.id)
                    .collect();
                marks.keep(|id| all.contains(&id));
            }
        }
        let marks = self.clip.marks.get(&v.os).map_or(0, Marks::revision);
        if v.marks_seen != marks {
            (v.marks_seen, v.stale) = (marks, true);
        }
        let question = Question {
            words: self.engine.peek(v.core.words),
            filter: v.filter,
            project: v.here.then(|| here.project.clone().unwrap_or_default()),
            by_time: v.small.is_some(),
        };
        let new = v.asked.as_ref() != Some(&question);
        if new || fresh {
            self.look_through(tab, v, question, new);
        }
        v.opened &= self.copies.looks();
        if !v.opened
            && !v.waits()
            && let Some(stay) = v.enter.take()
        {
            // the rows that the Enter waited for are here
            self.clip.presses.push_back(enter(v.os, stay));
            self.post.send(Msg::Clipboard);
        }
        let words = v.asked.as_ref().map(Question::found_words);
        let words = words.unwrap_or_default();
        let mut changed = v.stale;
        if v.stale {
            // the list goes with its last row: what is typed next is a search
            let docs = self.docs.documents();
            let on = docs.focused(v.os).and_then(|b| docs.tag(b));
            let listed = on.is_some_and(|t| t == page::list(tab) || t == page::alone(tab));
            if v.listed.is_empty() && listed {
                docs.focus_field(v.os, &group);
            }
            self.write_rows(v, &here, &words);
        }
        if std::mem::take(&mut v.select)
            && let Some((_, o)) = v.own.get(v.at)
        {
            let docs = self.docs.documents();
            docs.select_in_group(v.os, &group, o.key());
            docs.reveal_selection(&mut self.engine, v.os, &group);
            changed = true;
        }
        if v.small.is_none() {
            changed |= self.sync_piece(tab, v, &words);
        }
        let target = self.clip_target(v.os);
        let keys = self.has_clip_keys(tab, v);
        changed |= self.sync_preview(v, target.as_ref().filter(|_| keys));
        v.spoke = false;
        let page = self.page_of(b, v, &here, target.as_ref());
        if page != v.drawn {
            v.drawn = page.clone();
            let obj = v.core.page;
            self.engine
                .write(tafl::Origin::Model, |w| obj.update(w, |m| *m = page));
            changed = true;
        }
        changed
    }

    /// The rows that QUESTION has come into the list, at once or from a thread; NEW: the user asked it just now.
    fn look_through(&mut self, tab: u64, v: &mut View, question: Question, new: bool) {
        // the small list starts at the row after the one that a paste takes
        let start = usize::from(v.small.is_some());
        let first = if new && v.asked.is_some() {
            v.back = None;
            (!std::mem::take(&mut v.brings)).then_some(0)
        } else if new || v.opened {
            Some(start)
        } else {
            v.waits.as_ref().and_then(|w| w.first)
        };
        // and with marks at the first marked one
        let own = v
            .small
            .filter(|s| !s.passive)
            .and(self.clip.marks.get(&v.os));
        let first = match own.and_then(Marks::first) {
            Some(mark) if first == Some(start) && (v.asked.is_none() || v.opened) => {
                (v.picked, v.at, v.select) = (Some(mark), start, true);
                None
            }
            _ => first,
        };
        v.waits = None;
        v.asked = Some(question.clone());
        let bytes: usize = v.all.iter().map(|r| r.text.len()).sum();
        if question.searches() && bytes > SEARCH_HERE {
            self.clip.last += 1;
            let (number, cancel) = (self.clip.last, Cancel::new());
            let (tx, post) = (self.clip.came.0.clone(), self.post.clone());
            let (all, asked, stop) = (v.all.clone(), question.clone(), cancel.clone());
            let started = saman::spawn_thread("app:clipboard-search", move |_| {
                if let Some(found) = asked.pick(&all, &stop)
                    && tx.send((tab, number, Came::Rows(found))).is_ok()
                {
                    post.send(Msg::Clipboard);
                }
            });
            match started {
                Ok(_) => {
                    v.waits = Some(Waits {
                        number,
                        cancel,
                        first,
                    });
                    return;
                }
                Err(e) => tracing::error!("the search of the clipboard has no thread: {e}"),
            }
        }
        if let Some(found) = question.pick(&v.all, &Cancel::new()) {
            v.list(found, first);
        }
    }

    /// The list draws the rows of V.
    fn write_rows(&mut self, v: &mut View, here: &Here, words: &[String]) {
        v.stale = false;
        let mut over = String::new();
        let mut drawn = Vec::with_capacity(v.listed.len());
        let marks = self.clip.marks.get(&v.os).filter(|m| !m.is_empty());
        let boxes = marks.is_some();
        for row in &v.listed {
            let heading = if v.small.is_some() {
                here.day_of(row)
            } else {
                here.heading(row)
            };
            let first = heading != over;
            if first {
                over.clone_from(&heading);
            }
            // the small list counts the marked ones that are pasted already
            let mark = marks.and_then(|m| match &v.small {
                Some(_) => m.step(row.id).map(|s| s.0),
                None => m.number(row.id),
            });
            let text = here.words(row);
            let origin = here.origin(row);
            let model = PieceRow {
                heading: if first { heading } else { String::new() },
                icon: match row.kind {
                    _ if row.pinned => "pin",
                    Kind::Copied => "copy",
                    Kind::Cut => "scissors",
                    Kind::Deleted => "delete",
                    Kind::Gone => "trash-2",
                    Kind::NotKept(_) => "info",
                },
                named: row.name.is_some() || !row.has_text(),
                gone: row.kind == Kind::Gone,
                marks: Keep(if row.has_text() {
                    rows::hits(&text, words, ROW_MARKS)
                } else {
                    Vec::new()
                }),
                text,
                lines: row.lines().map_or_else(String::new, |n| plural(n, "line")),
                // a pinned row says its name, not where it is from
                origin: if row.pinned {
                    String::new()
                } else {
                    origin.clone()
                },
                long: !row.pinned && origin.chars().count() > LONG,
                time: if row.pinned {
                    String::new()
                } else {
                    rows::time(row)
                },
                says: match mark {
                    Some(n) => format!("{} Marked, {}.", here.says(row), ordinal(n)),
                    None => here.says(row),
                },
                mark: match mark {
                    _ if !boxes => PieceRow::NO_BOXES,
                    _ if !row.has_text() => PieceRow::NO_BOX,
                    n => n.unwrap_or(0) as u64,
                },
            };
            drawn.push((number(row.id), model));
        }
        let held: HashMap<u64, Obj<PieceRow>> = v.own.iter().copied().collect();
        let (spare, list) = (&mut self.clip.spare_rows, v.core.rows);
        let own = self.engine.write(tafl::Origin::Model, |w| {
            let mut own = Vec::with_capacity(drawn.len());
            for (n, model) in drawn {
                let o = match held.get(&n).copied().or_else(|| spare.pop()) {
                    Some(o) => {
                        o.update(w, |m| *m = model);
                        o
                    }
                    None => w.insert(model),
                };
                own.push((n, o));
            }
            crate::models::order(w, list, &v.own, &own);
            // a text that is gone is in no model
            let kept: HashSet<u64> = own.iter().map(|(n, _)| *n).collect();
            for (_, o) in v.own.iter().filter(|(n, _)| !kept.contains(n)) {
                o.update(w, |m| *m = blank_row());
                spare.push(*o);
            }
            own
        });
        v.own = own;
    }

    /// The view of the text shows the text of the selected row, with the WORDS marked. An edit goes on while its row is the
    /// selected one; else its text is a new piece.
    fn sync_piece(&mut self, tab: u64, v: &mut View, words: &[String]) -> bool {
        if let Some(edit) = &v.edit {
            if v.picked == Some(edit.row.id) {
                return self.read_edit(v);
            }
            self.end_edit(v, true);
            // the list has the new piece at the next turn
            self.post.send(Msg::Clipboard);
        }
        let row = v.row().filter(|r| r.has_text());
        let want = row.map(|r| (r.id, Arc::clone(&r.text)));
        let path = row.and_then(|r| r.place().1.map(Path::to_path_buf));
        let same = match (&v.shown, &want) {
            (Some(a), Some(b)) => a.0 == b.0 && Arc::ptr_eq(&a.1, &b.1),
            (None, None) => true,
            _ => false,
        };
        if same {
            let again = v.marked != words && v.doc.is_some();
            if again {
                self.mark_text(v, words);
            }
            return again;
        }
        self.close_piece(v);
        v.marked = words.to_vec();
        v.shown = want;
        let Some((_, text)) = v.shown.clone() else {
            return true;
        };
        self.clip.last += 1;
        let no = self.clip.last;
        let languages = self.languages().clone();
        if text.len() <= TEXT_HERE {
            self.show_piece(v, made(&languages, no, path.as_deref(), &text));
            return true;
        }
        let (tx, post) = (self.clip.came.0.clone(), self.post.clone());
        let started = saman::spawn_thread("app:clipboard-text", move |_| {
            let doc = Box::new(made(&languages, no, path.as_deref(), &text));
            if tx.send((tab, no, Came::Text(doc))).is_ok() {
                post.send(Msg::Clipboard);
            }
        });
        match started {
            Ok(_) => v.text_waits = Some(no),
            Err(e) => tracing::error!("a text of the clipboard has no thread: {e}"),
        }
        true
    }

    /// The text of ROW is in the view V, and takes edits.
    pub(super) fn show_editor(&mut self, v: &mut View, row: &Row) {
        self.clip.last += 1;
        let languages = self.languages().clone();
        let place = place(&languages, self.clip.last, row.place().1);
        let mut doc = Document::open_bytes(&place.0, row.text.as_bytes(), None);
        doc.language = place.1;
        self.show_piece(v, doc);
    }

    /// DOC is the text that the view V shows.
    fn show_piece(&mut self, v: &mut View, doc: Document) {
        let docs = self.docs.documents();
        let id = docs.open_text(doc);
        match docs.open_view(&mut self.engine, id) {
            Ok(view) => {
                // its cursor is at the first character: it shows when the text gets the keys
                let me = docs.user_writer();
                let start = skjal::Sel { anchor: 0, head: 0 };
                if let Err(e) = docs.set_cursors(&mut self.engine, view, me, &[start]) {
                    tracing::warn!("the cursor of a text of the clipboard was not set: {e}");
                }
                self.clip.last += 1;
                v.core.text.set(Some(view));
                (v.doc, v.text_no) = (Some(id), self.clip.last);
                let words = v.marked.clone();
                self.mark_text(v, &words);
            }
            Err(e) => {
                tracing::error!("a text of the clipboard has no view: {e}");
                drop(docs.close_text(id));
            }
        }
    }

    /// The view V shows no text.
    pub(super) fn close_piece(&mut self, v: &mut View) {
        (v.shown, v.text_waits, v.text_no) = (None, None, 0);
        let docs = self.docs.documents();
        if let Some(view) = v.core.text.take() {
            docs.close_view(view);
        }
        let doc = v.doc.take().and_then(|doc| docs.close_text(doc));
        if let Some(doc) = doc {
            self.drop_later(Box::new(doc));
        }
    }

    /// The places of WORDS in the text of V are marked, and the first one shows.
    fn mark_text(&mut self, v: &mut View, words: &[String]) {
        v.marked = words.to_vec();
        let mut places = Vec::new();
        let mut first = None;
        if let (Some(doc), Some((_, text))) = (v.doc, &v.shown) {
            let mut end = text.len().min(TEXT_HERE);
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            let part = &text[..end];
            let found = rows::hits(part, words, MARKS);
            first = found
                .first()
                .map(|(at, _)| part[..*at].matches('\n').count());
            let found = in_chars(part, &found);
            let read = self.docs.docs().text_doc(doc, |d| {
                let b = d.buffer();
                let mark = |(from, to): &(usize, usize)| Mark {
                    from: TextPos(b.anchor(*from, Bias::Right)),
                    to: TextPos(b.anchor(*to, Bias::Left)),
                };
                found.iter().map(mark).collect::<Vec<_>>()
            });
            places = read.unwrap_or_default();
        }
        let (spare, list) = (&mut self.clip.spare_marks, v.core.marks);
        let own = &mut v.marks;
        self.engine.write(tafl::Origin::Model, |w| {
            let gone = own.split_off(own.len().min(places.len()));
            if !gone.is_empty() {
                let keys = gone.iter().map(|o| o.key()).collect();
                list.splice(w, Splice::Remove { keys });
                spare.extend(gone);
            }
            let mut places = places.into_iter();
            for (o, place) in own.iter().zip(places.by_ref()) {
                o.update(w, |m| *m = place);
            }
            let after = own.last().map(|o| o.key());
            let more: Vec<Obj<Mark>> = places
                .map(|place| match spare.pop() {
                    Some(o) => {
                        o.update(w, |m| *m = place);
                        o
                    }
                    None => w.insert(place),
                })
                .collect();
            if !more.is_empty() {
                let items = more.iter().map(|o| o.model_ref()).collect();
                list.splice(w, Splice::Insert { after, items });
                own.extend(more);
            }
        });
        if let (Some(line), Some(view)) = (first, v.core.text.get()) {
            let docs = self.docs.documents();
            docs.goto_line(&mut self.engine, view, line, 0);
        }
    }

    /// The TARGET (none: the keys are not in the view) shows the text of the selected row as a paste would put it there. A
    /// small list whose first rows can still change shows none.
    fn sync_preview(&mut self, v: &mut View, target: Option<&Target>) -> bool {
        let small = v.small.as_ref();
        let none = small.is_some_and(|s| s.field || s.passive || v.opened);
        let target = target.filter(|t| !none && t.shows && t.off.is_none());
        let marks = self.clip.marks.get(&v.os);
        let shown = if self.marked(v).is_empty() {
            let edited = v.edit.as_ref().map(|e| &e.text);
            let text = edited.or_else(|| v.row().filter(|r| r.has_text()).map(|r| &r.text));
            text.map(|t| Shown::Row(Arc::clone(t)))
        } else {
            marks.map(|m| Shown::Marks(m.revision()))
        };
        let Some((t, what)) = target.zip(shown) else {
            return self.end_clip_preview(v);
        };
        let now = Preview {
            view: t.view,
            what,
            indent: v.indent,
        };
        if v.preview.as_ref().is_some_and(|p| p.is(&now)) {
            return false;
        }
        if v.preview.as_ref().is_some_and(|p| p.view != t.view) {
            self.end_clip_preview(v);
        }
        let Some(goes) = self.goes(v, Some(t.view)) else {
            return self.end_clip_preview(v);
        };
        let languages = self.languages().clone();
        let language = language(&languages, goes.row.place().1).unwrap_or("text");
        let docs = self.docs.documents();
        let parts = goes.parts_at(docs, t.view, v.indent);
        let text = (&*goes.row.text, parts.as_deref());
        let done = docs.show_preview(&mut self.engine, t.view, text, language);
        if goes.one_each {
            docs.number_preview(t.view);
        }
        // one that failed is not tried again at each turn
        v.preview = Some(now);
        match done {
            Ok(()) if !v.spoke => {
                let line = docs.view_cursor(t.view).map_or(1, |(line, _)| line + 1);
                v.say(format!("Shown in {}, line {line}, not pasted yet.", t.name));
            }
            Ok(()) => {}
            Err(e) => tracing::debug!("a piece has no preview: {e}"),
        }
        true
    }

    /// The preview of V ends; whether there was one.
    pub(super) fn end_clip_preview(&mut self, v: &mut View) -> bool {
        let Some(p) = v.preview.take() else {
            return false;
        };
        self.docs.documents().end_preview(&mut self.engine, p.view);
        true
    }

    /// [`App::end_clip_preview`] of the view of tab TAB.
    pub(super) fn end_preview_of(&mut self, tab: u64) {
        let v = self.clip.open.get_mut(&tab);
        if let Some(p) = v.and_then(|v| v.preview.take()) {
            self.docs.documents().end_preview(&mut self.engine, p.view);
        }
    }

    /// What the view V shows beside its rows.
    fn page_of(&self, b: &saman::Blocking, v: &View, here: &Here, target: Option<&Target>) -> Page {
        let scale = self.scale_of(v.os);
        let line = self.fonts.metrics(b, stafr::Role::Code, &scale).line_height;
        let row = v.row();
        let kind = row.map(|r| r.kind);
        let text = row.filter(|r| r.has_text());
        let small = v.small.as_ref();
        let marks = self.marked(v).len();
        let step = self.clip.marks.get(&v.os).filter(|_| small.is_some());
        let step = step.zip(row).and_then(|(m, r)| m.step(r.id));
        let what = match (step, marks) {
            (Some((n, of)), _) => Some(format!("{n} of {of}")),
            (None, 0) => None,
            (None, 1) => Some("the marked piece".to_owned()),
            (None, n) => Some(format!("{n} pieces")),
        };
        let paste = |t: Option<&Target>| match (&what, t) {
            (Some(what), Some(t)) if marks > 1 && self.cursors_in(t.view) == marks => {
                format!("Paste {what}, one for each cursor")
            }
            (Some(what), _) => format!("Paste {what}"),
            (None, Some(t)) if small.is_none() => format!("Paste into {}", t.name),
            _ => "Paste".to_owned(),
        };
        let field = small.is_some_and(|s| s.field);
        let own = marks > 0 || v.edit.is_some();
        let (act, act_cmd, act_off) = match (kind, target) {
            (_, Some(t)) if own => (paste(target), "clipboard.paste", t.off.is_some()),
            (_, None) if own => {
                let words = what.map_or_else(|| "Copy".to_owned(), |w| format!("Copy {w}"));
                (words, "clipboard.paste", false)
            }
            _ if field && kind != Some(Kind::Gone) => {
                (paste(None), "clipboard.paste", text.is_none())
            }
            (Some(Kind::Gone), _) => ("Bring back".to_owned(), "clipboard.bring-back", false),
            (Some(_), Some(t)) => (paste(target), "clipboard.paste", t.off.is_some()),
            (Some(Kind::NotKept(_)), None) => ("Copy".to_owned(), "clipboard.copy", true),
            (Some(_), None) => ("Copy".to_owned(), "clipboard.copy", false),
            (None, _) => (paste(target), "clipboard.paste", true),
        };
        let off = target.and_then(|t| t.off.clone());
        let still = row.and_then(|r| v.still_in(r));
        let note = Some(v.line.clone()).filter(|l| !l.is_empty());
        let note = note
            .or_else(|| still.clone().filter(|_| kind == Some(Kind::Gone)))
            .or_else(|| row.and_then(rows::note))
            .or_else(|| off.filter(|_| text.is_some()));
        let (asks, asks_no, asks_yes) = match (v.asks, row) {
            (Some(Asks::Row(id)), Some(r)) if r.id == id => {
                let more = if small.is_some() {
                    "There is no way back after this list closes."
                } else {
                    "Enter brings it back until you close the Clipboard. After that there is no way back."
                };
                let what = format!("Delete \u{201c}{}\u{201d}?", here.words(r));
                (Says::asks(what, more), "Keep it", "Delete")
            }
            (Some(Asks::All), _) => {
                let what = match self.pieces.unpinned().len() {
                    1 => "Delete the 1 piece that is not pinned?".to_owned(),
                    n => format!("Delete all {n} pieces?"),
                };
                let more = "There is no way back. Pinned pieces stay.";
                (Says::asks(what, more), "Keep them", "Delete")
            }
            (Some(Asks::Edit), _) => {
                let more =
                    "Your new words go, and there is no way back. The piece stays as it was.";
                let says = Says::asks("Drop your edit?", more);
                (says, "Keep editing", "Drop the edit")
            }
            _ => (Says::default(), "", ""),
        };
        let (none, none_more) = self.why_none(v);
        let (from, when) = text.map(|r| here.from_line(r)).unwrap_or_default();
        let desktop = match self.clip.desktop.as_str() {
            "" => String::new(),
            name => format!(" ({name})"),
        };
        Page {
            empty: v.all.is_empty()
                && !v.waits()
                && !v.asked.as_ref().is_some_and(|q| q.searches()),
            none,
            none_more,
            look_in: self.words_for_history(v).is_some(),
            filter: Filter::ALL.iter().position(|f| *f == v.filter).unwrap_or(0) as u64,
            here: v.here,
            strip: self.not_kept_words(),
            paused: self.pieces.paused(),
            text_no: v.text_no,
            text_rows: match text {
                Some(_) if v.edit.is_some() => LINES as u64,
                Some(r) => r.lines().unwrap_or(1).min(LINES) as u64,
                None => 0,
            },
            line_high: (line.0 as f32 / scale.effective() * 100.0).ceil() as u64,
            first_line: row.map_or(1, Row::first_line),
            from,
            when,
            place: text.is_some_and(|r| matches!(r.origin, Some(Origin::File { .. }))),
            everywhere: still.is_some() && note == still,
            note_failed: note.is_some() && note == row.and_then(rows::failed),
            note: note.unwrap_or_default(),
            act,
            act_cmd,
            act_off,
            no_text: text.is_none(),
            asks,
            asks_no,
            asks_yes,
            outside: self.settings().get(OUTSIDE).unwrap_or_default(),
            desktop: format!("On this desktop{desktop}, drgnx cannot see their older copies."),
            filters_open: v.filters_open,
            text_open: v.text_open && text.is_some(),
            more_open: v.more_open,
            said: v.said.clone(),
            place_key: self.chord_of("clipboard.show-place"),
            // the short names of the keys, as on the keyboard
            delete_key: self.chord_of("clipboard.delete").replace("Delete", "Del"),
            back_key: self.chord_of("clipboard.back").replace("Escape", "Esc"),
            act_key: if v.edit.is_some() {
                self.chord_of("clipboard.paste").replace("Enter", ENTER)
            } else {
                ENTER.to_owned()
            },
            edit_key: self.chord_of("clipboard.edit"),
            pin_key: self.chord_of("clipboard.pin"),
            pinned: row.is_some_and(|r| r.pinned),
            has_marks: marks > 0,
            editing: v.edit.is_some(),
            naming: v.naming.is_some(),
            replace: small.is_some() && self.last_paste(v.os).is_some(),
            indent: v.indent,
            passive: small.is_some_and(|s| s.passive),
            older_key: match self.chord_of("edit.paste-older") {
                none if none.is_empty() => self.chord_of("edit.yank-older"),
                key => key,
            },
            indent_key: self.chord_of("clipboard.indent"),
            replace_key: self.chord_of("clipboard.replace"),
        }
    }

    /// Why the list of V has no row, and what more the user can know.
    fn why_none(&self, v: &View) -> (String, String) {
        let none = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        if !v.listed.is_empty() || v.waits() {
            return none("", "");
        }
        let asked = v.asked.as_ref().filter(|q| q.searches());
        if let Some(q) = asked {
            let words = format!("No piece has \u{201c}{}\u{201d}.", q.words.trim());
            if v.filter != Filter::Deleted {
                return (words, String::new());
            }
            let more = "Deletions below 20 characters are only in History. So are the changes of agents in files that \
                        you did not open.";
            return (words, more.to_owned());
        }
        let stays = match self.settings().get::<i64>("history.days") {
            Ok(days) => format!(
                "Deleted text stays here for {}.",
                plural(days.unsigned_abs() as usize, "day")
            ),
            Err(_) => String::new(),
        };
        let stays = stays.as_str();
        match (v.filter, v.here) {
            (Filter::All, false) => none("", ""),
            (Filter::All, true) => none("Nothing from this project yet.", ""),
            (Filter::Copied, false) => none("Nothing copied yet.", ""),
            (Filter::Copied, true) => none("Nothing copied in this project yet.", ""),
            (Filter::Deleted, false) => none("Nothing deleted yet.", stays),
            (Filter::Deleted, true) => none("Nothing deleted in this project yet.", stays),
            (Filter::Outside, false) => none("Nothing from outside yet.", ""),
            (Filter::Outside, true) => none("Nothing from outside in this project yet.", ""),
            (Filter::Pinned, false) => none("Nothing pinned yet.", ""),
            (Filter::Pinned, true) => none("Nothing pinned in this project yet.", ""),
        }
    }

    /// Why the pieces are not kept now; empty when they are.
    fn not_kept_words(&self) -> String {
        if self.pieces.paused() {
            return "Nothing new is kept now.".to_owned();
        }
        let who = match self.pieces.no_disk() {
            // the live editor always has a folder: only a test or a scene has none
            None | Some(NoDisk::NoFolder) => return String::new(),
            Some(NoDisk::OtherProgram) => "another drgnx has it",
            Some(NoDisk::Newer { .. }) => "a newer drgnx wrote it",
            Some(NoDisk::Trouble(why)) => {
                return format!("New pieces stay only until drgnx closes: {why}.");
            }
        };
        format!("History is not kept here: {who}. New pieces stay only until drgnx closes.")
    }
}

/// The setting of the switch for the copies of other programs.
pub(super) const OUTSIDE: &str = "clipboard.outside";

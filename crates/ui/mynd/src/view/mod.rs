//! The view block (docs/develop/ui.md, "The view block"): a document's rows from `skuggsja`'s display map over the one
//! document set, decorations mapped through edits by `vefr` anchors, the IME's preedit as an inlay, the accessible text
//! runs, and excerpts as a view over several documents.
//!
//! The documents, the views' cursors and the excerpt sets are the [`crate::DocStore`]'s, which `Documents` holds a
//! handle to ([`Texts`]); the UI reads through it and writes only through its one writer: `DocStore::step` for what the
//! user types (`edit.rs`), `DocStore::write` for [`Documents::edit`] and the excerpts. Each edit is one version on the
//! store's bus;
//! [`Documents::follow`] (at each frame's start, and after the UI's own edit) takes the changes and gives the version to
//! every [`ViewModel`] and [`ExcerptsModel`] over a changed document. The UI keeps only what is its own: each pane's
//! display map (keyed by its buffer's `local_version`: a map older than its buffer is synced before it is read) and the
//! IME's preedit.

mod a11y;
mod by_text;
mod code;
mod columns;
mod complete;
mod deco;
mod edit;
mod excerpts;
mod fit;
mod found;
mod ghost;
mod ime;
mod lines;
mod many;
mod marks;
mod motion;
mod nav;
mod paste;
mod picture;
mod place;
mod preview;
mod rows;
pub(crate) mod words;

use std::collections::{BTreeSet, HashMap};
use std::time::Duration;

use kvardi::Lp;
use skjal::{Document, Excerpts, Sel, Wrap};
use skra::{DocId, WriterId};
use skuggsja::DisplayMap;
pub use skuggsja::highlight::Wake;
use skuggsja::highlight::{HighlightOff, Highlighter};
use tafl::{AnyList, AnyObj, Engine, Formula, Key, List, Obj, Origin, SlabId, Stage, State};
use vefr::Edit;

pub use code::{Mark, Spot};
pub use complete::{Before, Besides, Held, is_word};
pub use deco::{Deco, Ranged, TextPos};
pub(crate) use deco::{RangeFn, range_fn};
pub use edit::Erase;
pub use found::{FindAt, FindScan, Found, PLACES_MOST};
pub use ghost::Ghost;
pub use lines::{Indent, LineOp, indent_of, tab_unit};
pub use many::{Look, LookPlace, Looked, Scan, Scanned, TooMany, cursors_word, thousands};
pub use marks::{Dot as MarkDot, Marks, Stop as MarkStop};
pub(crate) use motion::class;
pub use motion::{Grip, Motion, Pointed, Press, Taken};
pub use nav::{BarGrab, ScrollBy};
pub use paste::{PASTE_MAX, PastePlace};
pub(crate) use rows::{ViewIn, piece_id};

use crate::block::{BlockId, Kind, Size, Tree};
use crate::host::Documents;
use crate::layout::LpRect;
use crate::ui::Ui;

tafl::model! {
    /// One pane's look at a document: its document's id, and versions its readers depend on (the text's, bumped by
    /// every edit; the cursors', bumped by every cursor move). The pane itself (cursors, scroll, folds) is in
    /// `Documents`, keyed by this object.
    pub struct ViewModel { pub doc: u64, pub version: u64, pub cursors: u64 }
}

tafl::model! {
    /// A set of excerpts: its version is bumped by every edit of a document it shows.
    pub struct ExcerptsModel { pub version: u64 }
}

/// One view's pane, the UI's part of it: its model, the store's number of its `skjal` view, its display map (synced to
/// its buffer's `local_version` before a read), and the IME's composition in progress (display-only).
pub(crate) struct Pane {
    pub obj: Obj<ViewModel>,
    pub n: u64,
    pub map: Option<DisplayMap>,
    /// What the map was made for (a new width or cell makes it again).
    pub cfg: Option<skuggsja::DisplayCfg>,
    pub preedit: Option<String>,
    /// The dots in the text: each stands before a char and is no part of the document.
    pub line_dots: Vec<(usize, marks::Dot)>,
    /// What the last frame drew: what a scroll, a click and the app need. None before the first frame.
    pub seen: Option<Seen>,
    /// Where the columns of the rows of the last frame are.
    pub rows: columns::Rows,
    /// The cursor is to show at the next frame: the column that was at the left edge when it moved.
    pub reveal: Option<usize>,
    /// How far above the view's top the row at its top starts: a scroll by pixels stands between two rows.
    pub under: Under,
    /// Texts that show at the ends of lines and are no part of the document.
    pub ghosts: ghost::Ghosts,
    /// What the last good draw stood on: what a text that is read again is found by.
    pub kept: Option<nav::Kept>,
    /// Where the view is to be, for what cannot be done yet. A scroll, a click or a jump of the user ends it.
    pub start: Option<Start>,
    /// The column that Up and Down keep for each cursor, in the order of the cursors, set by the first of them; any other
    /// move and a press end them.
    pub goal: Vec<u32>,
    /// The mark is set: the moves select from it.
    pub mark: bool,
    /// What the commands for several cursors keep.
    pub many: many::Many,
    /// How many times the user's cursors were put somewhere: an edit is not counted.
    pub placed: u64,
    /// What the view shows at its cursors before it is in the text.
    pub preview: Option<preview::Preview>,
    /// The copy of the text that the last frame drew, when it drew a preview: what a press reads.
    pub through: Option<preview::Through>,
    /// The text is two texts in one, and how its lines are drawn.
    pub looks: Option<std::sync::Arc<picture::Looks>>,
    /// The row at the top of a view of words ([`ViewBlock::words`]): it is scrolled by its rows, not by its lines.
    pub down: u64,
    /// The part of a column that a sideways scroll has not moved yet.
    pub wheel_side: f32,
    /// What the find card marks in this view.
    pub found: Option<found::Found>,
    /// The lines under the places of the text that have a problem (`code::Documents::set_problems`).
    pub(crate) problems: Vec<code::Marked>,
}

/// The part of the row at a view's top that a scroll by pixels has put above the view. It holds only while the view is
/// as that scroll left it: any other scroll, or a move of the main cursor onto that row, shows the row whole again (the
/// keys go by whole lines).
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub(crate) struct Under {
    /// Logical px, less than a row.
    pub px: f32,
    /// The row at the top when the scroll ended, and the char of the main cursor then.
    pub top: u64,
    pub head: Option<usize>,
}

/// Where a view goes when it can.
#[derive(Clone, Debug)]
pub(crate) enum Start {
    /// A jump to a line.
    Jump {
        /// The line and column that the text does not reach yet: a part of a huge file shows while its whole is read.
        to: Option<(usize, usize)>,
        /// The line that is to be in the view at its next frame: no frame drew the view yet, so nobody knows how many rows
        /// it has.
        line: Option<usize>,
    },
    /// The place of an earlier time, while only a part of the text is there ([`Documents::start_at`]).
    Place(Box<skra::places::Place>),
}

/// What a view's last frame drew, logical px.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Seen {
    /// The rows that are whole in the view, and all the rows of the display: a fold is one, a wrapped line is several. The
    /// scroll bar, the marks on it and each scroll count these rows, not the lines of the file.
    pub rows: u64,
    pub total: u64,
    pub line_h: f32,
    /// How far above the view's top the first row was drawn, at a whole device px.
    pub up: f32,
    /// How wide the room at the left of the text is.
    pub left: f32,
    /// The left edge of the text's first column, and the view's top.
    pub x: f32,
    pub y: f32,
    /// How wide the text is: it ends before the strip of the scroll bar.
    pub width: f32,
    /// How high the view is, and how high its scroll bar's thumb is (0 with no bar).
    pub height: f32,
    pub thumb: f32,
    /// How long one device px is: the thumb is painted at whole ones ([`rows::thumb_offset`]).
    pub px: f32,
    /// The left edge of the scroll bar, when the view has one.
    pub bar_x: Option<f32>,
    /// The bar at the lower edge, when a line is wider than the view.
    pub across: Option<Across>,
}

/// The bar at the lower edge of a view, logical px.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Across {
    /// Its top.
    pub y: f32,
    /// The columns of the widest line with one for the cursor after it, and those that the view shows.
    pub cols: u32,
    pub fit: u32,
    /// How long its thumb is, and how wide a column is.
    pub thumb: f32,
    pub cell: f32,
}

impl Seen {
    /// Whether the height Y is on the bar at the lower edge or under it.
    pub fn on_across(&self, y: f32) -> bool {
        self.across.is_some_and(|a| y >= a.y)
    }
}

/// One excerpt set: its model and the store's number of it.
pub(crate) struct Set {
    pub obj: Obj<ExcerptsModel>,
    pub n: u64,
}

/// What a view drew in the last frame, for hits, a11y and tests: its rows (row, text, rect), its decorations, the
/// other writers' name tags, the caret, all the user's carets and their marks on the scroll bar (logical px, window
/// coordinates).
#[derive(Clone, Default, Debug)]
pub(crate) struct Drawn {
    pub rows: Vec<(u64, String, LpRect)>,
    pub decos: Vec<(Deco, LpRect, Option<AnyObj>)>,
    pub tags: Vec<(String, LpRect)>,
    /// The texts at the ends of lines that are no part of the document.
    pub ghosts: Vec<(String, LpRect)>,
    /// Where the dots in the lines are, and the char that each stands before.
    pub line_dots: Vec<(LpRect, usize)>,
    pub caret: Option<LpRect>,
    pub carets: Vec<LpRect>,
    pub marks: Vec<LpRect>,
    /// The rows of a preview.
    pub preview: Vec<LpRect>,
    /// The blocks of lines that came in from the disk, a bar where lines went away, and their marks on the scroll bar.
    pub came: Vec<LpRect>,
    pub came_marks: Vec<LpRect>,
    /// The lines of a picture that have a ground, and the marks of its places on the scroll bar.
    pub looks: Vec<(usize, skjal::history::Kind, LpRect)>,
    pub look_marks: Vec<LpRect>,
    /// The last of `rows` is the empty line after the text's last newline.
    pub tail: bool,
}

/// Whether the empty place after a last newline of DOC is a line: it is where text can be typed.
pub(super) fn last_empty(doc: &Document) -> bool {
    !doc.read_only()
}

/// The lines of DOC that a view draws.
pub(super) fn drawn_lines(doc: &Document) -> usize {
    skuggsja::shown_lines(doc.buffer(), last_empty(doc)).max(1)
}

/// The documents' text as the UI holds it: the store (the one owner of the documents, the views and the excerpt sets),
/// its bus followed, the panes and excerpt sets by model, the writers' names, what each view drew, and the saves on
/// the pool.
pub(crate) struct Texts {
    pub store: crate::DocStore,
    pub sub: straumr::Subscription,
    pub panes: HashMap<Key, Pane>,
    pub sets: HashMap<Key, Set>,
    pub names: HashMap<WriterId, String>,
    pub drawn: HashMap<BlockId, Drawn>,
    pub saves: Vec<crate::save::Pending>,
    /// The marks of a debugger, by document ([`crate::Documents::set_marks`]).
    pub marks: HashMap<skra::DocId, marks::Marks>,
    /// The place in a column of marks that the pointer is on, by window: the view and the line (from 1).
    pub hover_mark: HashMap<u64, (tafl::Key, usize)>,
    /// What a save that finished calls, so the app's loop wakes and lands it ([`crate::Documents::on_save_done`]).
    pub save_wake: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    /// What colours the views' text ([`crate::Documents::set_highlighting`]); none: plain text.
    pub colour: Option<Highlighting>,
    /// Each document's highlighting, made at its first draw. It follows its buffer's `local_version`.
    pub highlights: HashMap<DocId, Highlighter>,
    /// What the first parse of a text has until it ends ([`crate::Documents::guard_parse`]).
    pub guards: HashMap<DocId, Vec<skuggsja::highlight::Guard>>,
    /// The models of closed views, for the next ones: the engine keeps a model for its life.
    pub spare: Vec<Obj<ViewModel>>,
    /// What the last copy took from several cursors: a paste of the same text gives each cursor its part.
    pub copied: Option<Taken>,
    /// How wide the letters of a text of words are, and for which scale and which fonts.
    pub letters: Option<((u32, u64), skuggsja::wrap::Words)>,
    /// Which texts wrap their lines, unless the user chose for a view ([`crate::Documents::set_wrap_rule`]).
    pub wrap: WrapRule,
}

/// Which texts wrap their long lines: every one, or those of the languages named.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WrapRule {
    pub all: bool,
    pub languages: Vec<String>,
}

impl WrapRule {
    fn of(&self, language: &str) -> Wrap {
        if self.all || self.languages.iter().any(|l| l == language) {
            Wrap::Soft
        } else {
            Wrap::Off
        }
    }
}

/// What the views' text is coloured with: the grammars, the snapshot of the languages, the pool that parses, the size
/// above which a file is plain text, and what a finished parse calls so that a frame is drawn.
#[derive(Clone)]
pub struct Highlighting {
    pub grammars: std::sync::Arc<skald::registry::Grammars>,
    pub languages: std::sync::Arc<skald::builtin::Languages>,
    pub pool: saman::Handle,
    pub limit: u64,
    pub wake: Wake,
}

impl Texts {
    /// The UI's part over STORE, following its bus from now.
    pub fn over(store: crate::DocStore) -> Texts {
        let sub = store.follow();
        Texts {
            store,
            sub,
            panes: HashMap::new(),
            sets: HashMap::new(),
            names: HashMap::new(),
            drawn: HashMap::new(),
            saves: Vec::new(),
            marks: HashMap::new(),
            hover_mark: HashMap::new(),
            save_wake: None,
            colour: None,
            highlights: HashMap::new(),
            guards: HashMap::new(),
            spare: Vec::new(),
            copied: None,
            letters: None,
            wrap: WrapRule::default(),
        }
    }
}

impl Default for Texts {
    fn default() -> Texts {
        Texts::over(crate::DocStore::new())
    }
}

impl Texts {
    /// The view of pane PANE wraps as the user chose for it, else as the rule says for its language. A view that starts
    /// to wrap has nothing to the side.
    pub(super) fn apply_wrap(&mut self, pane: Key) {
        let Some(n) = self.panes.get(&pane).map(|p| p.n) else {
            return;
        };
        let rule = &self.wrap;
        self.store.update(|s| {
            let crate::store::State { docs, views, .. } = s;
            let Some(view) = views.get_mut(&n) else {
                return;
            };
            let Ok(doc) = docs.get(view.doc) else {
                return;
            };
            let want = view.chosen_wrap.unwrap_or_else(|| rule.of(&doc.language.0));
            if view.wrap != want {
                view.wrap = want;
                view.scroll.top_sub = 0;
            }
            if want == Wrap::Soft {
                view.scroll.left_col = 0;
            }
        });
    }
}

impl Documents {
    /// Each view, and the input, goes by RULES from the next frame on; whether that changed.
    pub fn set_rules(&mut self, e: &mut Engine, rules: crate::Rules) -> bool {
        let was = std::mem::replace(&mut self.shared.rules, rules);
        if was.blink_time != rules.blink_time {
            let views: Vec<BlockId> = self.tree.ids().collect();
            for b in views {
                if let Some(Kind::View(v)) = self.tree.get_mut(b).map(|n| &mut n.kind) {
                    v.blink = blink_of(e, v.slab, v.focus, rules.blink_time);
                }
            }
        }
        was != rules
    }

    /// Each open text, and each one that comes in later, has tabs of TAB columns.
    pub fn set_tab(&mut self, tab: u32) {
        self.text.store.update(|s| s.docs.set_tab(tab));
    }

    /// Each open text has tabs of as many columns as TAB_OF says of its file; whether one changed.
    pub fn retab(&mut self, tab_of: impl Fn(Option<&std::path::Path>) -> u32) -> bool {
        let mut changed = false;
        self.text.store.update(|s| changed = s.docs.retab(&tab_of));
        changed
    }

    /// The whole text of view V when it is another one than the one SEEN tells; SEEN then tells this one.
    pub fn changed_text(&self, v: Obj<ViewModel>, seen: &mut u64) -> Option<String> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let n = self.pane(v).ok()?.n;
        let st = self.text.store.state();
        let view = st.view(n).ok()?;
        let doc = st.docs.get(view.doc).ok()?;
        let mut hasher = DefaultHasher::new();
        (view.doc, doc.version()).hash(&mut hasher);
        let now = hasher.finish().max(1);
        if std::mem::replace(seen, now) == now {
            return None;
        }
        let buf = doc.buffer();
        Some(buf.slice(0..buf.len_chars()))
    }

    /// The tab width of the open text of FILE, for a test.
    #[doc(hidden)]
    pub fn tab_of(&self, file: &std::path::Path) -> Option<u32> {
        let st = self.text.store.state();
        let found = st.docs.iter().find(|d| d.binding.as_deref() == Some(file));
        found.map(skjal::Document::tab)
    }

    /// Which texts wrap their lines from now on; whether that changed.
    pub fn set_wrap_rule(&mut self, rule: WrapRule) -> bool {
        let changed = self.text.wrap != rule;
        self.text.wrap = rule;
        changed
    }

    /// The user turns the wrap of view V to what it is not; the new state.
    pub fn toggle_wrap(&mut self, v: Obj<ViewModel>) -> Option<bool> {
        let key = v.key();
        self.text.apply_wrap(key);
        let n = self.text.panes.get(&key)?.n;
        let soft = self.text.store.state().view(n).ok()?.wrap == Wrap::Soft;
        let next = if soft { Wrap::Off } else { Wrap::Soft };
        self.text.store.update(|s| {
            if let Some(view) = s.views.get_mut(&n) {
                view.chosen_wrap = Some(next);
            }
        });
        self.text.apply_wrap(key);
        Some(!soft)
    }
}

/// What a view block shows: one view, or a set of excerpts.
#[derive(Clone, Copy)]
pub(crate) enum Source {
    View(Obj<ViewModel>),
    Excerpts(Obj<ExcerptsModel>),
}

/// A decoration set as the block holds it: its kind and its ranges, read from the set's items.
pub(crate) type DecoSet = (Deco, Formula<Vec<deco::Range>>);

/// What stands left of a view's text.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Gutter {
    None,
    /// The number of each line, from 1.
    File,
    /// The numbers from `first` on, of a text that was taken out of a file.
    Part {
        first: usize,
    },
    /// Nothing: the text is words, not the lines of a file ([`ViewBlock::words`]).
    Words,
}

impl Gutter {
    /// The number of the first line.
    fn first(self) -> usize {
        match self {
            Gutter::Part { first } => first,
            Gutter::None | Gutter::File | Gutter::Words => 1,
        }
    }
}

/// A view block's own data.
pub(crate) struct ViewKind {
    pub src: Source,
    pub read_only: bool,
    pub gutter: Gutter,
    pub decos: Vec<DecoSet>,
    /// Whether the view has its window's focus (the frame writes it).
    pub focus: State<bool>,
    /// The caret's blink phase: on while the view is unfocused (it reads the clock only while focused).
    pub blink: Formula<bool>,
    /// The caret does not blink: the frame does not read `blink`.
    pub steady: bool,
    /// A text of a file: the host's values say whether it has line numbers and whether its caret blinks.
    pub file: bool,
    /// The slab of its instance, for a new `blink`.
    slab: SlabId,
}

/// A view block just built: its modifiers and decorations are set through this.
pub struct ViewBlock<'b> {
    tree: &'b mut Tree,
    e: &'b mut Engine,
    slab: SlabId,
    id: BlockId,
}

impl ViewBlock<'_> {
    pub fn id(&self) -> BlockId {
        self.id
    }

    fn kind(&mut self) -> Option<&mut ViewKind> {
        match self.tree.get_mut(self.id).map(|n| &mut n.kind) {
            Some(Kind::View(v)) => Some(v),
            _ => None,
        }
    }

    fn mods(self, f: impl FnOnce(&mut crate::block::Mods)) -> Self {
        if let Some(n) = self.tree.get_mut(self.id) {
            f(&mut n.mods);
        }
        self
    }

    /// The view takes no edit from the user (its document may still change).
    pub fn read_only(mut self) -> Self {
        if let Some(v) = self.kind() {
            v.read_only = true;
        }
        // a caret that takes no text does not blink
        self.steady()
    }

    /// The caret does not blink: it reads no clock, so it arms no timer.
    pub fn steady(mut self) -> Self {
        if let Some(v) = self.kind() {
            v.steady = true;
        }
        self
    }

    /// The view shows a text of a file: it has line numbers and a caret that blinks only where [`crate::Rules`] say so.
    pub fn file_text(mut self) -> Self {
        if let Some(v) = self.kind() {
            v.file = true;
            v.gutter = Gutter::File;
        }
        self
    }

    /// A gutter with each line's number stands left of the text.
    pub fn line_numbers(mut self) -> Self {
        if let Some(v) = self.kind() {
            v.gutter = Gutter::File;
        }
        self
    }

    /// The text is a part of a file, whose first line has the number FIRST there: the gutter of [`Self::line_numbers`]
    /// with the file's numbers. Its cursor shows only while the view has the focus, because nothing is typed there.
    pub fn line_numbers_from(mut self, first: usize) -> Self {
        if let Some(v) = self.kind() {
            v.gutter = Gutter::Part { first };
        }
        self
    }

    /// The text is words: it has the letters of the interface, and with no height of its own the view is as high as its rows
    /// and at most MOST rows high. Its document has a view of [`Documents::open_words`].
    pub fn words(mut self, most: usize) -> Self {
        if let Some(v) = self.kind() {
            v.gutter = Gutter::Words;
        }
        self.mods(|m| m.max_rows = Some(most))
    }

    /// What a view of [`Self::words`] says while it is empty.
    pub fn hint(self, h: &str) -> Self {
        let h = h.to_string();
        self.mods(|m| m.hint = Some(h))
    }

    /// What the view is to its host ([`Documents::tag`]).
    pub fn tag(self, t: &str) -> Self {
        let t = t.to_string();
        self.mods(|m| m.tag = Some(t))
    }

    /// Decorate the view with SET's ranges as KIND: each item's range comes from its type's [`Ranged`], and a
    /// [`Deco::Presented`] item is drawn as its type's presentation (its menu and its default command work on it).
    pub fn decorate<T: Ranged>(mut self, set: List<T>, kind: Deco) -> Self {
        let f = deco::ranges_of(self.e, self.slab, set);
        if let Some(v) = self.kind() {
            v.decos.push((kind, f));
        }
        self
    }

    /// Decorate with SET, whose item type is known by name only (Luau's), its ranges from RANGE.
    pub(crate) fn decorate_any(mut self, set: AnyList, range: deco::RangeFn, kind: Deco) -> Self {
        let f = deco::ranges_any(self.e, self.slab, set, range);
        if let Some(v) = self.kind() {
            v.decos.push((kind, f));
        }
        self
    }

    pub fn width(self, s: impl Into<Size>) -> Self {
        let s = s.into();
        self.mods(|m| m.width = Some(s))
    }

    pub fn height(self, s: impl Into<Size>) -> Self {
        let s = s.into();
        self.mods(|m| m.height = Some(s))
    }

    /// The view's name for an assistive technology.
    pub fn label(self, l: &str) -> Self {
        let l = l.to_string();
        self.mods(|m| m.label = Some(l))
    }
}

impl Documents {
    /// Add document D to the store; its id.
    pub fn open_text(&mut self, d: Document) -> DocId {
        self.text.store.open(d)
    }

    /// F over document ID, read under the store's lock (one read: F must not call the store).
    pub fn text_doc<R>(&self, id: DocId, f: impl FnOnce(&Document) -> R) -> villa::Result<R> {
        Ok(f(self.text.store.state().docs.get(id)?))
    }

    /// PROBE is what a look at the folder of the journal of document ID found ([`Document::probed`]).
    pub fn probed(&mut self, id: DocId, probe: Option<skra::Probe>) {
        self.text.store.update(|s| {
            if let Ok(d) = s.docs.get_mut(id) {
                d.probed(probe);
            }
        });
    }

    /// The text of the views is coloured with H from the next frame on. A text whose grammars and queries H did not
    /// change keeps its colours; each other one is parsed again.
    pub fn set_highlighting(&mut self, h: Highlighting) {
        self.text
            .highlights
            .retain(|_, x| x.same_texts(&h.languages) && x.same_grammars(&h.grammars));
        self.text.colour = Some(h);
    }

    /// Document ID is of LANGUAGE from now on, as the languages of the editor changed; one whose language changed is
    /// coloured anew.
    pub fn set_language(&mut self, id: DocId, language: skjal::LanguageId) {
        let mut changed = false;
        self.text.store.update(|s| {
            if let Ok(d) = s.docs.get_mut(id)
                && d.language != language
            {
                d.language = language;
                changed = true;
            }
        });
        if changed {
            self.text.highlights.remove(&id);
        }
    }

    /// GUARD is dropped when the first parse of document DOC has ended, or when there is none, or it began already.
    pub fn guard_parse(&mut self, doc: DocId, guard: skuggsja::highlight::Guard) {
        if !self.text.highlights.contains_key(&doc) {
            self.text.guards.entry(doc).or_default().push(guard);
        }
    }

    /// The guards of the parses that did not start go: of document DOC, or of all with none.
    pub fn drop_guards(&mut self, doc: Option<DocId>) {
        match doc {
            Some(doc) => drop(self.text.guards.remove(&doc)),
            None => self.text.guards.clear(),
        }
    }

    /// Why document DOC shows no colour, when its parse ran past its time, or the closed process gives it none.
    pub fn colour_stopped(&self, doc: DocId) -> Option<HighlightOff> {
        let off = self.text.highlights.get(&doc)?.off()?;
        matches!(
            off,
            HighlightOff::TooCostly { .. } | HighlightOff::Private | HighlightOff::Closed { .. }
        )
        .then(|| off.clone())
    }

    /// The documents that were drawn and that a closed process colours.
    pub fn closed_texts(&mut self) -> Vec<DocId> {
        let drawn = self.text.highlights.iter_mut();
        drawn
            .filter_map(|(id, h)| h.remote().is_some().then_some(*id))
            .collect()
    }

    /// ACT on the colours of document DOC, brought to its text as it is now.
    pub fn with_colours<T>(
        &mut self,
        doc: DocId,
        act: impl FnOnce(&mut Highlighter, &vefr::Buffer) -> T,
    ) -> Option<T> {
        let store = self.text.store.clone();
        let state = store.state();
        let buf = state.docs.get(doc).ok()?.buffer();
        let colours = self.text.highlights.get_mut(&doc)?;
        colours.sync(buf);
        Some(act(colours, buf))
    }

    /// Whether the colours of a text or of a preview are still on their way: the wake of [`Highlighting`] says when they
    /// are there, and the next frame draws them.
    pub fn colours_wait(&self) -> bool {
        let mut previews = self.text.panes.values().filter_map(|p| p.preview.as_ref());
        self.text.highlights.values().any(Highlighter::waits)
            || previews.any(preview::Preview::waits)
    }

    /// View V is gone.
    pub fn close_view(&mut self, v: Obj<ViewModel>) {
        if let Some(p) = self.text.panes.remove(&v.key()) {
            self.text.store.remove_view(p.n);
            self.text.spare.push(p.obj);
        }
    }

    /// Document DOC is gone, with its views and its highlighting. The document is given back, so that the owner lets it
    /// go where the end of its file's mapping may wait.
    pub fn close_text(&mut self, doc: DocId) -> Option<Document> {
        let old = self.text.store.remove_doc(doc);
        self.text.highlights.remove(&doc);
        self.text.guards.remove(&doc);
        let st = self.text.store.state();
        let spare = &mut self.text.spare;
        self.text.panes.retain(|_, p| {
            let there = st.view(p.n).is_ok();
            if !there {
                spare.push(p.obj);
            }
            there
        });
        old
    }

    /// A new view of document DOC: its model object, which `Ui::view` shows.
    pub fn open_view(&mut self, e: &mut Engine, doc: DocId) -> villa::Result<Obj<ViewModel>> {
        let n = self.text.store.open_view(doc)?;
        let obj = match self.text.spare.pop() {
            Some(obj) => {
                e.write(Origin::Model, |w| {
                    obj.update(w, |m| {
                        m.doc = doc.0;
                        m.version += 1;
                        m.cursors += 1;
                    });
                });
                obj
            }
            None => e.write(Origin::Model, |w| {
                w.insert(ViewModel {
                    doc: doc.0,
                    version: 0,
                    cursors: 0,
                })
            }),
        };
        self.text.panes.insert(
            obj.key(),
            Pane {
                obj,
                n,
                map: None,
                cfg: None,
                preedit: None,
                line_dots: Vec::new(),
                seen: None,
                rows: columns::Rows::default(),
                reveal: None,
                under: Under::default(),
                ghosts: ghost::Ghosts::default(),
                wheel_side: 0.0,
                found: None,
                problems: Vec::new(),
                kept: None,
                start: None,
                goal: Vec::new(),
                mark: false,
                many: many::Many::default(),
                placed: 0,
                preview: None,
                through: None,
                looks: None,
                down: 0,
            },
        );
        Ok(obj)
    }

    /// A new set of excerpts: its model object, which `Ui::excerpts` shows.
    pub fn open_excerpts(&mut self, e: &mut Engine, x: Excerpts) -> Obj<ExcerptsModel> {
        let n = self.text.store.open_set(x);
        let obj = e.write(Origin::Model, |w| w.insert(ExcerptsModel { version: 0 }));
        self.text.sets.insert(obj.key(), Set { obj, n });
        obj
    }

    /// Edit ED by BY in the document of view V, through the one writer ([`crate::DocStore::edit`]); the edit's version.
    pub fn edit(
        &mut self,
        b: &saman::Blocking,
        e: &mut Engine,
        v: Obj<ViewModel>,
        by: WriterId,
        ed: Edit,
    ) -> villa::Result<u64> {
        let doc = self.view_doc(v)?;
        self.write_text(b, e, doc, by, vec![ed])
    }

    /// The document store: a handle to the one owner of the documents, for another thread (an extension's).
    pub fn store(&self) -> crate::DocStore {
        self.text.store.clone()
    }

    /// Documents over STORE.
    pub fn with_store(store: crate::DocStore) -> Documents {
        Documents::with_text(Texts::over(store))
    }

    /// New documents over the text of OLD: its store with the user's writer, and the saves on their way with what they
    /// wake. The views of OLD are gone; no text is.
    pub fn succeed(old: &mut Documents) -> Documents {
        let store = old.text.store.clone();
        let mut text = Texts::over(store.clone());
        text.spare = std::mem::take(&mut old.text.spare);
        for p in std::mem::take(&mut old.text.panes).into_values() {
            store.remove_view(p.n);
            text.spare.push(p.obj);
        }
        text.names = std::mem::take(&mut old.text.names);
        text.wrap = std::mem::take(&mut old.text.wrap);
        text.saves = std::mem::take(&mut old.text.saves);
        text.save_wake = old.text.save_wake.clone();
        text.copied = old.text.copied.take();
        Documents::with_text(text)
    }

    /// Take the store's changes from the bus: each view and excerpt set over a changed document gets the version of
    /// the last change taken (all of them after a lag the bus could not serve: a resync names the store's version).
    /// Never waits.
    pub fn follow(&mut self, e: &mut Engine) {
        let mut all = false;
        let mut changed: BTreeSet<DocId> = BTreeSet::new();
        let mut at = None;
        while let Some(d) = self.text.sub.try_next() {
            match d {
                straumr::Delivery::Change(c) => {
                    at = Some(c.version);
                    if let straumr::Delta::Docs { ids } = &c.delta {
                        changed.extend(ids.iter().filter_map(|s| s.parse().ok()).map(DocId));
                    }
                }
                straumr::Delivery::Resync(r) => {
                    all = true;
                    at = Some(r.head.version);
                }
            }
        }
        let Some(version) = at else {
            return;
        };
        let only = (!all).then_some(&changed);
        let (views, xs) = {
            let st = self.text.store.state();
            let views: Vec<Obj<ViewModel>> = self
                .text
                .panes
                .values()
                .filter(|p| {
                    st.view(p.n)
                        .is_ok_and(|v| only.is_none_or(|c| c.contains(&v.doc)))
                })
                .map(|p| p.obj)
                .collect();
            let xs: Vec<Obj<ExcerptsModel>> = self
                .text
                .sets
                .values()
                .filter(|s| st.set(s.n).is_ok_and(|x| st.shows(x, only)))
                .map(|s| s.obj)
                .collect();
            (views, xs)
        };
        e.write(Origin::User, |w| {
            for v in views {
                v.update(w, |m| m.version = version);
            }
            for x in xs {
                x.update(w, |m| m.version = version);
            }
        });
    }

    /// The number the store gave view V (the extension API's name for it; numbers start at 1, so 0 is no view).
    pub fn view_number(&self, v: Obj<ViewModel>) -> u64 {
        self.text.panes.get(&v.key()).map_or(0, |p| p.n)
    }

    /// The document view V shows.
    pub fn view_doc(&self, v: Obj<ViewModel>) -> villa::Result<DocId> {
        let n = self.pane(v)?.n;
        Ok(self.text.store.state().view(n)?.doc)
    }

    /// View V's pane.
    pub(crate) fn pane(&self, v: Obj<ViewModel>) -> villa::Result<&Pane> {
        self.text
            .panes
            .get(&v.key())
            .ok_or_else(|| villa::Error::not_found("That view is not open."))
    }

    /// The edits EDS by BY in document DOC through the one writer (`DocStore::write`). Then the UI follows the bus, so
    /// every view over DOC has the new version before this returns. The edit's version.
    pub(crate) fn write_text(
        &mut self,
        b: &saman::Blocking,
        e: &mut Engine,
        doc: DocId,
        by: WriterId,
        eds: Vec<Edit>,
    ) -> villa::Result<u64> {
        let written = self.text.store.write(b, doc, by, eds);
        self.follow(e);
        written
    }

    /// Put BY's selections in view V. A step of the user's that is still growing ends: the cursors moved. More than
    /// [`skjal::CURSORS_MOST`] are refused.
    pub fn set_cursors(
        &mut self,
        e: &mut Engine,
        v: Obj<ViewModel>,
        by: WriterId,
        sels: &[Sel],
    ) -> villa::Result<()> {
        let most = self.shared.rules.cursors_most;
        if sels.len() > most {
            return Err(villa::Error::refused(format!(
                "A view has at most {} cursors.",
                thousands(most)
            )));
        }
        let n = self.pane(v)?.n;
        self.text.store.update(|s| {
            let doc = s.view(n)?.doc;
            let crate::store::State {
                docs, views, me, ..
            } = s;
            let d = docs.get_mut(doc)?;
            if by == *me {
                d.seal(by, true);
            }
            if let Some(view) = views.get_mut(&n) {
                view.cursors.set(by, d.buffer(), sels);
            }
            if by == *me
                && let Some(main) = sels.first()
            {
                d.went_to_char(main.head);
            }
            Ok::<(), villa::Error>(())
        })?;
        if by == self.user_writer()
            && let Some(p) = self.text.panes.get_mut(&v.key())
        {
            p.placed += 1;
        }
        e.write(Origin::User, |w| v.update(w, |m| m.cursors += 1));
        Ok(())
    }

    /// How many times a move or a press put the user's cursors of view V somewhere: with the same number they are where an
    /// edit left them.
    pub fn cursors_placed(&self, v: Obj<ViewModel>) -> u64 {
        self.pane(v).map_or(0, |p| p.placed)
    }

    /// BY's selections in view V now.
    pub fn cursors_of(&self, v: Obj<ViewModel>, by: WriterId) -> villa::Result<Vec<Sel>> {
        let n = self.pane(v)?.n;
        let st = self.text.store.state();
        let view = st.view(n)?;
        view.cursors.get(by, st.docs.get(view.doc)?.buffer())
    }

    /// The user's writer: the IME's and the keys' edits are its.
    pub fn set_user_writer(&mut self, by: WriterId) {
        self.text.store.update(|s| s.me = by);
    }

    /// The writer of what comes from the disk.
    pub fn set_disk_writer(&mut self, by: WriterId) {
        self.text.store.update(|s| s.disk = by);
    }

    /// The user's writer.
    pub fn user_writer(&self) -> WriterId {
        self.text.store.me()
    }

    /// Writer BY's name, shown on its cursors' name tags.
    pub fn name_writer(&mut self, by: WriterId, name: &str) {
        self.text.names.insert(by, name.to_string());
    }

    /// The rows view block B drew in the last frame: (row, text, rect).
    pub fn view_rows(&self, b: BlockId) -> Vec<(u64, String, LpRect)> {
        self.text
            .drawn
            .get(&b)
            .map(|d| d.rows.clone())
            .unwrap_or_default()
    }

    /// The decorations view block B drew in the last frame.
    pub fn view_decorations(&self, b: BlockId) -> Vec<(Deco, LpRect)> {
        self.text
            .drawn
            .get(&b)
            .map(|d| d.decos.iter().map(|x| (x.0, x.1)).collect())
            .unwrap_or_default()
    }

    /// The other writers' name tags view block B drew in the last frame.
    pub fn name_tags(&self, b: BlockId) -> Vec<(String, LpRect)> {
        self.text
            .drawn
            .get(&b)
            .map(|d| d.tags.clone())
            .unwrap_or_default()
    }

    /// Where view block B drew the user's main caret in the last frame (none: blinked off, or unfocused).
    pub fn caret(&self, b: BlockId) -> Option<LpRect> {
        self.text.drawn.get(&b).and_then(|d| d.caret)
    }

    /// Where view block B drew the user's carets in the last frame: all of them blink together, and in a file without the
    /// focus they stay.
    pub fn carets(&self, b: BlockId) -> Vec<LpRect> {
        let drawn = self.text.drawn.get(&b);
        drawn.map(|d| d.carets.clone()).unwrap_or_default()
    }

    /// The marks of the user's cursors that view block B drew on its scroll bar in the last frame.
    pub fn cursor_marks(&self, b: BlockId) -> Vec<LpRect> {
        let drawn = self.text.drawn.get(&b);
        drawn.map(|d| d.marks.clone()).unwrap_or_default()
    }

    /// Where view block B drew the lines that came in from the disk in the last frame (a block of them, or the bar where
    /// lines went away), and their marks on its scroll bar.
    pub fn from_disk(&self, b: BlockId) -> (Vec<LpRect>, Vec<LpRect>) {
        let drawn = self.text.drawn.get(&b);
        drawn
            .map(|d| (d.came.clone(), d.came_marks.clone()))
            .unwrap_or_default()
    }

    /// How many edits the one writer wrote.
    pub fn edits_written(&self) -> u64 {
        self.text.store.writes()
    }

    /// The object of the presented decoration of view block B under AT (window logical px), in the last frame.
    pub(crate) fn deco_at(&self, b: BlockId, at: (Lp, Lp)) -> Option<AnyObj> {
        self.text
            .drawn
            .get(&b)?
            .decos
            .iter()
            .rev()
            .find_map(|(d, r, o)| {
                (*d == Deco::Presented && r.contains(at))
                    .then_some(*o)
                    .flatten()
            })
    }

    /// View block B's source.
    pub(crate) fn view_kind(&self, b: BlockId) -> Option<&ViewKind> {
        match self.tree.get(b).map(|n| &n.kind) {
            Some(Kind::View(v)) => Some(v),
            _ => None,
        }
    }
}

impl<'a> Ui<'a> {
    /// A view of V's document: its rows, its cursors and decorations, text input when focused.
    pub fn view(&mut self, v: Obj<ViewModel>) -> ViewBlock<'_> {
        self.view_of(Source::View(v))
    }

    /// A view over X's excerpts: their rows, each from its own document.
    pub fn excerpts(&mut self, x: Obj<ExcerptsModel>) -> ViewBlock<'_> {
        self.view_of(Source::Excerpts(x))
    }

    pub(crate) fn view_of(&mut self, src: Source) -> ViewBlock<'_> {
        let focus = self.e.state(self.slab, false);
        let blink = blink_of(self.e, self.slab, focus, self.shared.rules.blink_time);
        let slab = self.slab;
        let id = self.tree.add(
            self.inst,
            Some(self.parent),
            Kind::View(ViewKind {
                src,
                read_only: false,
                gutter: Gutter::None,
                decos: Vec::new(),
                focus,
                blink,
                steady: false,
                file: false,
                slab,
            }),
        );
        ViewBlock {
            tree: &mut *self.tree,
            e: &mut *self.e,
            slab: self.slab,
            id,
        }
    }
}

/// Whether the caret of a view with FOCUS is on: on for TIME, then off for as long.
fn blink_of(e: &mut Engine, slab: SlabId, focus: State<bool>, time: Duration) -> Formula<bool> {
    let clock = e.clock(time);
    e.formula(slab, Stage::Formula, move |r| {
        // the clock is read only while focused, so an unfocused view arms no timer
        !focus.get(r) || (clock.get(r).as_millis() / time.as_millis().max(1)).is_multiple_of(2)
    })
}

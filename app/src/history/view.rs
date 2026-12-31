//! The History views of the editor: what each one asks ([`super::job`]), and what it draws ([`super::page`]). A view is in
//! the tab of its file, in the place of the text, or a page of its own for the project. One job runs at a time for a view:
//! what the user asks meanwhile is the next one, and the old picture stays until the new one is here.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use mynd::Obj;
use mynd::view::ViewModel;
use runstav::methods::agents::Sessions;
use runstav::methods::files::Privacy;
use runstav::methods::history::{MARKS_MAX_LIMIT, MarkKind, Marks, MarksParams};
use skald::builtin::Languages;
use skjal::{Document, LanguageId};
use skra::places::{self, Kept};
use skra::{DocId, WriterId};
use smidja::TabId;
use tafl::{AnyObj, Engine};
use vefr::{Anchor, Rope};

use super::act::Ready;
use super::job::{
    Done, HubKind, HubMark, HubMarks, Item, Job, Look, RowId, Sign, Taken, Text, Want, judged,
};
use super::page::{self, Core, HistoryRow, Page};
use super::source::Held;
use super::words::{self, Mode};
use crate::edit::now_ms;
use crate::explorer::DEADLINE;
use crate::frame::App;
use crate::link::Link;
use crate::parts::Says;
use crate::strip::name_of;

/// A list with more rows than this has its notes under it, not under its last row.
const SHORT: usize = 16;
/// The hub is asked for the names of so many agents of a project, those of the newest rows.
const NAMELESS: usize = 32;

const AGAIN: &str = "The text changed here. Look again.";

/// The changes that the list has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Span {
    /// Those of a part of the file.
    Selection,
    #[default]
    File,
    Project,
}

/// How a view starts.
#[derive(Default)]
pub(super) struct Start {
    pub picked: Option<RowId>,
    pub words: String,
    pub mode: Mode,
    /// The part of the text that was selected.
    pub part: Option<(Anchor, Anchor)>,
}

/// What a tab shows as soon as the file in it is read.
pub(super) enum Pending {
    History(Start),
    /// The text of a file that was made again.
    Fill(String),
}

pub(super) struct Press {
    pub os: u64,
    pub id: String,
}

/// All History views, by the number of their tab.
#[derive(Default)]
pub(crate) struct Pasts {
    pub(super) open: BTreeMap<u64, View>,
    slab: Option<tafl::SlabId>,
    spare: Vec<Core>,
    spare_rows: Vec<Obj<HistoryRow>>,
    /// The number of the last job and of the last answer of the hub.
    last: u64,
    /// It goes up when a history was deleted: each view reads again.
    pub(crate) again: u64,
    /// What was taken out of each file in this run of the editor.
    pub(super) taken: BTreeMap<PathBuf, Vec<Taken>>,
    pub(super) presses: VecDeque<Press>,
    pub(super) ready: VecDeque<Ready>,
    /// An undo in the selection runs, and so many more keys came for it.
    pub(super) undo: Option<u32>,
    pub(super) pending: Option<(TabId, Pending)>,
    /// The names of agents that the hub said: a writer has one name in all views.
    names: BTreeMap<WriterId, String>,
    /// The made-up history of a picture.
    pub(super) held: Option<Arc<Held>>,
}

pub(super) struct View {
    pub os: u64,
    pub core: Core,
    /// The file of the tab; none: the page of the project.
    pub file: Option<PathBuf>,
    pub span: Span,
    pub part: Option<(Anchor, Anchor)>,
    pub mode: Mode,
    /// The selected row. This is the one truth: a change of the list's selection writes it.
    pub picked: Option<RowId>,
    pub choices: BTreeMap<usize, bool>,
    /// The rows whose single changes show.
    pub parts: BTreeSet<RowId>,
    /// The place of the picture that F7 went to last.
    pub spot: usize,
    /// The history that the user is asked about: a file, or with true all files under a folder.
    pub asks: Option<(PathBuf, bool)>,
    pub more: bool,
    /// An Enter waits for the answer.
    pub enter: bool,
    /// The text changed at the place that shows, and the user did not say yet that this was seen.
    pub look_again: bool,
    /// The tab that the page goes back to.
    pub back: Option<TabId>,
    /// It is what its window works in.
    pub front: bool,
    /// The list goes to the selected row at the next look.
    pub select: bool,
    asked: Option<Want>,
    running: Option<u64>,
    pub done: Option<Arc<Done>>,
    error: Option<String>,
    /// It is in the place of the text of its file.
    covers: bool,
    /// The answer is the one to what is asked now.
    pub settled: bool,
    /// The time in the search field that was gone to already.
    at_time: Option<String>,
    /// What the list had selected at the last look.
    listed: Option<AnyObj>,
    /// The text of a new picture.
    fresh: Option<Box<Document>>,
    doc: Option<DocId>,
    /// What the text shows: the row and the mode.
    shown: Option<(Option<RowId>, Mode)>,
    text_no: u64,
    items: Arc<Vec<Item>>,
    own: Vec<(u64, Obj<HistoryRow>)>,
    /// The note under the last row, and the day that the rows were drawn on.
    drawn_for: (String, i64),
    drawn: Page,
    hub: Arc<HubMarks>,
    hub_no: u64,
    /// The hub was asked for the file with this text on the disk.
    hub_for: Option<Option<[u8; 32]>>,
    /// The agents in the rows of a project that have no name yet, each one with a file that it wrote; and whether the hub was
    /// asked for them.
    nameless: Vec<(WriterId, PathBuf)>,
    names_asked: bool,
    private: Option<Privacy>,
}

impl View {
    fn new(os: u64, core: Core, file: Option<PathBuf>) -> View {
        View {
            os,
            core,
            span: if file.is_some() {
                Span::File
            } else {
                Span::Project
            },
            file,
            part: None,
            mode: Mode::GoBack,
            picked: None,
            choices: BTreeMap::new(),
            parts: BTreeSet::new(),
            spot: 0,
            asks: None,
            more: false,
            enter: false,
            look_again: false,
            back: None,
            front: true,
            select: true,
            asked: None,
            running: None,
            done: None,
            error: None,
            covers: false,
            settled: false,
            at_time: None,
            listed: None,
            fresh: None,
            doc: None,
            shown: None,
            text_no: 0,
            items: Arc::default(),
            own: Vec::new(),
            drawn_for: (String::new(), 0),
            drawn: page::blank_page(),
            hub: Arc::default(),
            hub_no: 0,
            hub_for: None,
            nameless: Vec::new(),
            names_asked: false,
            private: None,
        }
    }

    /// What it keeps for a window with the project ROOT. UNDER is the place in the text of its file.
    pub(crate) fn kept(&self, root: Option<&Path>, under: Option<places::Place>) -> Kept {
        let View {
            file,
            mode,
            picked,
            parts,
            // a part of the text is a selection of one moment: the list comes back with all changes of the file
            span: _,
            part: _,
            // what the user is in the middle of
            choices: _,
            spot: _,
            asks: _,
            more: _,
            enter: _,
            look_again: _,
            back: _,
            at_time: _,
            // read again
            os: _,
            core: _,
            front: _,
            select: _,
            asked: _,
            running: _,
            done: _,
            error: _,
            covers: _,
            settled: _,
            listed: _,
            fresh: _,
            doc: _,
            shown: _,
            text_no: _,
            items: _,
            own: _,
            drawn_for: _,
            drawn: _,
            hub: _,
            hub_no: _,
            hub_for: _,
            nameless: _,
            names_asked: _,
            private: _,
        } = self;
        Kept::History(places::History {
            file: file.as_deref().map(|f| places::Path::of(f, root)),
            chosen: picked.as_ref().map(|k| k.kept(root)),
            mode: Mode::ALL.iter().position(|m| m == mode).unwrap_or(0) as u8,
            open: parts.iter().map(|k| k.kept(root)).collect(),
            under,
        })
    }

    /// It had KEPT in a window with the project ROOT when it was left.
    fn come_back(&mut self, kept: &places::History, root: Option<&Path>) {
        let chosen = kept.chosen.as_ref().map(|s| RowId::back(s, root));
        self.pick(chosen);
        let mode = Mode::ALL.get(usize::from(kept.mode));
        self.mode = mode.copied().unwrap_or_default();
        self.parts = kept.open.iter().map(|s| RowId::back(s, root)).collect();
    }

    /// It starts as START says.
    fn start(&mut self, start: Start) {
        self.span = match start.part {
            Some(_) => Span::Selection,
            None => Span::File,
        };
        self.part = start.part;
        self.mode = start.mode;
        self.pick(start.picked);
        (self.front, self.asks) = (true, None);
    }

    /// There is something to show in the place of the text.
    pub fn is_ready(&self) -> bool {
        self.done.is_some() || self.error.is_some()
    }

    pub fn look(&self) -> Option<&Look> {
        self.done.as_deref().map(|d| &d.look)
    }

    /// The rows, and the place of the selected one.
    pub fn rows(&self) -> (&[Item], Option<usize>) {
        let at = self
            .items
            .iter()
            .position(|i| Some(&i.key) == self.picked.as_ref());
        (&self.items, at)
    }

    /// The row KEY is the selected one. What the user chose for the one before goes.
    pub fn pick(&mut self, key: Option<RowId>) {
        self.picked = key;
        self.look_anew();
        self.select = true;
    }

    /// The picture is another one from now on.
    pub fn look_anew(&mut self) {
        self.choices.clear();
        (self.look_again, self.enter, self.spot) = (false, false, 0);
    }

    /// The object of the row at AT of the list.
    pub(super) fn object_at(&self, at: usize) -> Option<Obj<HistoryRow>> {
        self.own.get(at).map(|(_, o)| *o)
    }

    /// The row of the object IT.
    pub(super) fn key_of(&self, it: AnyObj) -> Option<RowId> {
        let at = self.own.iter().position(|(_, o)| o.erase() == it)?;
        Some(self.items.get(at)?.key.clone())
    }
}

/// The text of the picture NO of the file PATH, which no other document has and nobody can change.
fn made(languages: &Languages, no: u64, path: Option<&Path>, text: &str) -> Document {
    let name = path.map_or_else(|| "text".to_owned(), name_of);
    let place = Path::new("history").join(no.to_string()).join(name);
    let mut doc = Document::made(&place, text);
    let language = path.and_then(|p| languages.language_of(p));
    doc.language = LanguageId(language.unwrap_or("text").to_owned());
    doc
}

/// The numbers by which the models of ITEMS are known: each one another.
fn numbers(items: &[Item]) -> Vec<u64> {
    let mut taken = HashSet::with_capacity(items.len());
    let number = |item: &Item| {
        let mut h = DefaultHasher::new();
        item.key.hash(&mut h);
        h.finish()
    };
    items
        .iter()
        .map(|item| {
            let mut n = number(item);
            while !taken.insert(n) {
                n = n.wrapping_add(1);
            }
            n
        })
        .collect()
}

/// WORDS with a large letter at the start.
fn sentence(words: &str) -> String {
    let mut chars = words.chars();
    chars
        .next()
        .map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
}

/// `Go back to this save` as what Enter does: `goes back to this save`.
fn does(act: &str) -> String {
    let (verb, rest) = act.split_once(' ').unwrap_or((act, ""));
    let verb = verb.to_lowercase();
    let end = if verb == "go" { "es" } else { "s" };
    format!("{verb}{end} {rest}")
}

/// The row ITEM, the number N of ALL, for a screen reader.
fn says(item: &Item, n: usize, all: usize) -> String {
    let time = words::clock(item.time_ms).1;
    let words = sentence(&item.words);
    if !item.is_change() {
        return format!("Mark: {}, {time}.", item.words);
    }
    let place = match item.more.strip_prefix("line ") {
        Some(line) => format!("at line {line}"),
        None => format!("in {}", item.more),
    };
    format!("{words} {place}, {time}. {n} of {all}.")
}

/// What the hub knows of the file PATH (its name in the project ROOT), and its word on the file.
async fn ask_hub(link: &Link, root: &Path, path: &Path) -> (Option<HubMarks>, Option<Privacy>) {
    let word = crate::private::word_of(link, path.to_path_buf()).await;
    (marks_of(link, root, path).await, word)
}

async fn marks_of(link: &Link, root: &Path, path: &Path) -> Option<HubMarks> {
    let rel = path.strip_prefix(root).ok()?;
    let params = MarksParams {
        worktree: root.to_string_lossy().into_owned(),
        path: rel.to_string_lossy().into_owned(),
        since_ms: None,
        limit: Some(MARKS_MAX_LIMIT),
    };
    let told = link
        .hub()
        .call::<_, Marks>("history/marks", &params, DEADLINE);
    let marks = match told.await {
        Ok(told) => told.marks,
        Err(e) => {
            tracing::debug!("the hub did not say what it knows of a file: {e}");
            return None;
        }
    };
    let mut out = HubMarks::default();
    let mut writers = Vec::new();
    for m in marks {
        let kind = match m.kind {
            MarkKind::Commit => m.sha.map(HubKind::Commit),
            MarkKind::Tests => Some(HubKind::Tests {
                passed: m.passed.unwrap_or(0),
                failed: m.failed.unwrap_or(0),
            }),
            MarkKind::Agent => {
                let hex = m.writer.as_deref();
                let writer = hex.and_then(|w| u128::from_str_radix(w, 16).ok());
                writers.extend(writer.map(|w| WriterId(w.to_be_bytes())).zip(m.session));
                None
            }
        };
        out.marks.extend(kind.map(|kind| HubMark {
            time_ms: m.time_ms,
            kind,
        }));
    }
    if !writers.is_empty() {
        let none = serde_json::json!({});
        let told = link
            .hub()
            .call::<_, Sessions>("agents/list", &none, DEADLINE);
        let sessions = told.await.map(|s| s.sessions).unwrap_or_else(|e| {
            tracing::debug!("the hub did not say the names of its agents: {e}");
            Vec::new()
        });
        for (writer, session) in writers {
            let Some(s) = sessions.iter().find(|s| s.id == session) else {
                continue;
            };
            let agent = s.agent.as_ref().and_then(|a| a["name"].as_str());
            if let Some(name) = s.name.clone().or_else(|| agent.map(str::to_owned)) {
                out.names.insert(writer, name);
            }
        }
    }
    Some(out)
}

impl Pasts {
    /// Models for a view: those of a closed one, or new ones.
    fn core(&mut self, e: &mut Engine) -> Core {
        if let Some(core) = self.spare.pop() {
            return core;
        }
        let slab = *self.slab.get_or_insert_with(|| {
            e.slab(tafl::InstanceKey {
                doc: "history".into(),
                path: Arc::from(&[][..]),
            })
        });
        let rows = e.list::<HistoryRow>();
        Core {
            page: e.write(tafl::Origin::Model, |w| w.insert(page::blank_page())),
            rows,
            words: e.state(slab, String::new()),
            text: Rc::new(Cell::new(None)),
            ask_at: e.state(slab, (0, 0)),
        }
    }

    pub(crate) fn has(&self, tab: u64) -> bool {
        self.open.contains_key(&tab)
    }

    /// The view in tab TAB, whose picture is in the place of the text of the file.
    pub(crate) fn shows_in(&self, tab: u64) -> bool {
        self.open.get(&tab).is_some_and(|v| v.covers)
    }

    /// The hub is there again, or not any more: each view asks it.
    pub(crate) fn hub_changed(&mut self) {
        for v in self.open.values_mut() {
            (v.hub_for, v.names_asked) = (None, false);
        }
    }
}

impl App {
    /// The text of tab TAB of window OS has a History view over it, which starts as START says.
    pub(super) fn show_past(&mut self, os: u64, tab: TabId, file: PathBuf, mut start: Start) {
        let words = std::mem::take(&mut start.words);
        if !self.past.open.contains_key(&tab.0) {
            let core = self.past.core(&mut self.engine);
            page::install(self.docs.documents(), &page::name_of(tab.0), tab.0, &core);
            self.past
                .open
                .insert(tab.0, View::new(os, core, Some(file)));
        }
        if let Some(v) = self.past.open.get_mut(&tab.0) {
            v.start(start);
            let field = v.core.words;
            self.engine
                .write(tafl::Origin::Model, |w| field.set(w, words));
        }
        self.keys_to_past(os, tab.0);
    }

    /// Tab TAB of window OS has the page of the project, in the document NAME.
    pub(crate) fn bind_past(&mut self, tab: u64, os: u64, name: &str) {
        if let Some(v) = self.past.open.get_mut(&tab) {
            v.os = os;
            return;
        }
        let core = self.past.core(&mut self.engine);
        page::install(self.docs.documents(), name, tab, &core);
        let mut v = View::new(os, core, None);
        if let Some(Kept::History(kept)) = self.page_comes(tab) {
            v.come_back(&kept, self.root_at(os));
        }
        self.past.open.insert(tab, v);
    }

    /// The text of the file FILE in tab TAB of window OS is there, and the History view KEPT was over it when it was left.
    /// KEYS: the window works in that tab.
    pub(crate) fn past_comes(
        &mut self,
        os: u64,
        tab: TabId,
        file: PathBuf,
        kept: &places::History,
        keys: bool,
    ) {
        let core = self.past.core(&mut self.engine);
        page::install(self.docs.documents(), &page::name_of(tab.0), tab.0, &core);
        let mut v = View::new(os, core, Some(file));
        v.come_back(kept, self.root_at(os));
        v.front = keys;
        self.past.open.insert(tab.0, v);
        if keys {
            self.keys_to_past(os, tab.0);
        }
    }

    /// What the History view of tab TAB keeps for a window with the project ROOT. UNDER is the place in the text of its file.
    pub(crate) fn past_kept(
        &self,
        tab: u64,
        root: Option<&Path>,
        under: Option<places::Place>,
    ) -> Option<Kept> {
        self.past.open.get(&tab).map(|v| v.kept(root, under))
    }

    /// The History view of tab TAB goes, and a file has its text back.
    pub(crate) fn end_past(&mut self, tab: u64) {
        let Some(mut v) = self.past.open.remove(&tab) else {
            return;
        };
        self.close_picture(&mut v);
        let (core, own) = (v.core.clone(), std::mem::take(&mut v.own));
        self.engine.write(tafl::Origin::Model, |w| {
            crate::models::order(w, core.rows, &own, &[]);
            for (_, o) in &own {
                o.update(w, |m| *m = page::blank_row());
            }
            core.page.update(w, |m| *m = page::blank_page());
            core.words.set(w, String::new());
            core.ask_at.set(w, (0, 0));
        });
        self.past.spare_rows.extend(own.into_iter().map(|o| o.1));
        self.past.spare.push(core);
        if v.file.is_some() {
            self.show_tab(tab);
            self.docs.documents().unregister(&page::name_of(tab));
        }
    }

    /// The tabs that have the page of a project.
    pub(crate) fn past_pages(&self) -> Vec<u64> {
        let pages = self.past.open.iter().filter(|(_, v)| v.file.is_none());
        pages.map(|(tab, _)| *tab).collect()
    }

    /// Window OS closes: its History views go.
    pub(crate) fn close_pasts(&mut self, os: u64) {
        let open = self.past.open.iter().filter(|(_, v)| v.os == os);
        for tab in open.map(|(tab, _)| *tab).collect::<Vec<_>>() {
            self.end_past(tab);
        }
    }

    /// The documents were made again: each view is installed in the new ones, and its picture is made again.
    pub(crate) fn pasts_again(&mut self, name: impl Fn(u64) -> String) {
        for (tab, v) in &mut self.past.open {
            v.core.text.set(None);
            (v.shown, v.asked, v.done, v.select) = (None, None, None, true);
            v.covers = false;
            if let Some(doc) = v.doc.take() {
                drop(self.docs.documents().close_text(doc));
            }
            let name = match v.file {
                Some(_) => page::name_of(*tab),
                None => name(*tab),
            };
            page::install(self.docs.documents(), &name, *tab, &v.core);
        }
    }

    /// The tab whose History view shows its picture in view VIEW.
    pub(crate) fn tab_of_past(&self, view: Obj<ViewModel>) -> Option<TabId> {
        let mut open = self.past.open.iter();
        open.find(|(_, v)| v.core.text.get() == Some(view))
            .map(|(tab, _)| TabId(*tab))
    }

    /// The view of the picture in tab TAB.
    pub(crate) fn past_text(&self, tab: TabId) -> Option<Obj<ViewModel>> {
        self.past.open.get(&tab.0)?.core.text.get()
    }

    /// The file that the picture in view VIEW is of.
    pub(crate) fn file_of_past(&self, view: Obj<ViewModel>) -> Option<PathBuf> {
        let v = self.past.open.get(&self.tab_of_past(view)?.0)?;
        let row = v.shown.as_ref().and_then(|s| s.0.as_ref());
        row.map(|k| k.path.clone()).or_else(|| v.file.clone())
    }

    /// The tab of the History view of window OS that takes the keys: the one that has the focus, or the one that the
    /// window works in while the focus is nowhere.
    pub(crate) fn past_at(&self, os: u64) -> Option<u64> {
        let mut open = self.past.open.iter().filter(|(_, v)| v.os == os);
        let docs = self.docs.docs();
        let nowhere = docs.focused(os).is_none() && docs.wanted_view(os).is_none();
        let tab = if nowhere {
            open.find(|(_, v)| v.front)
        } else {
            open.find(|(tab, v)| self.has_past_keys(**tab, v))
        };
        tab.map(|(tab, _)| *tab)
    }

    fn has_past_keys(&self, tab: u64, v: &View) -> bool {
        let docs = self.docs.docs();
        let view = docs.keys_view(v.os);
        if view.is_some() && view == v.core.text.get() {
            return true;
        }
        let tag = docs.focused(v.os).and_then(|b| docs.tag(b));
        let mine = [page::group, page::list, page::button];
        tag.is_some_and(|t| mine.iter().any(|f| f(tab) == t))
    }

    /// The keys of window OS go to the History view of tab TAB: to its list, or to the search of a project.
    pub(crate) fn keys_to_past(&mut self, os: u64, tab: u64) {
        let page = self.past.open.get(&tab).is_some_and(|v| v.file.is_none());
        let docs = self.docs.documents();
        if page {
            docs.focus_field(os, &page::group(tab));
        } else {
            docs.want_list(os, &page::group(tab));
        }
    }

    /// The rows of the History view that window OS works in, a `>` before the selected one, and whether they are the answer
    /// to what was asked last (a test reads them).
    pub fn past_rows(&self, os: u64) -> Option<(bool, Vec<String>)> {
        let mut open = self.past.open.values();
        let v = open.find(|v| v.os == os && v.front)?;
        let (rows, at) = v.rows();
        let row = |(i, r): (usize, &Item)| {
            let sign = if at == Some(i) { ">" } else { " " };
            let more = if r.more.is_empty() { "" } else { " \u{b7} " };
            format!("{sign} {}{more}{}", r.words, r.more)
        };
        Some((v.settled, rows.iter().enumerate().map(row).collect()))
    }

    /// Each History view shows what is so now; whether one of them changed.
    pub(crate) fn sync_pasts(&mut self, b: &saman::Blocking) -> bool {
        let mut changed = self.show_pending(b);
        if self.past.open.is_empty() {
            return changed;
        }
        let snap = self.workbench.snapshot(&mut self.engine);
        let groups = snap.parts().groups.values();
        let seen: BTreeSet<u64> = groups.filter_map(|g| Some(g.active?.0)).collect();
        let tabs: Vec<u64> = self.past.open.keys().copied().collect();
        for tab in tabs {
            let Some(mut v) = self.past.open.remove(&tab) else {
                continue;
            };
            if let Some((os, _)) = self.file_of_tab(TabId(tab)) {
                // the tab can go to another window
                v.os = os;
            }
            let os = v.os;
            changed |= self.sync_past(tab, &mut v, seen.contains(&tab));
            v.front = self.current_tab(os) == Some(TabId(tab));
            // the tab with the keys is the one that its window works in
            let keys = self.has_past_keys(tab, &v);
            let moves = keys && !v.front && self.docs.docs().wanted_view(os).is_none();
            v.front |= moves;
            let shows = v.file.is_some() && v.is_ready() && !v.covers;
            v.covers |= shows;
            let enter = v.settled && std::mem::take(&mut v.enter) && !v.look_again;
            v.enter &= !v.settled;
            self.past.open.insert(tab, v);
            if shows {
                self.show_tab(tab);
                changed = true;
            }
            if moves {
                self.work_in_tab(os, TabId(tab));
                changed = true;
            }
            if enter {
                if let Err(e) = self.do_past(b, os, tab, None) {
                    self.command_failed_in(os, "history.act", &e);
                }
                changed = true;
            }
        }
        changed
    }

    /// The view of tab TAB is as the user left it with the last key; whether its answer is the one to that.
    pub(super) fn settle_past(&mut self, tab: u64) -> bool {
        let Some(mut v) = self.past.open.remove(&tab) else {
            return false;
        };
        self.sync_past(tab, &mut v, true);
        let settled = v.settled;
        self.past.open.insert(tab, v);
        settled
    }

    fn sync_past(&mut self, tab: u64, v: &mut View, seen: bool) -> bool {
        let group = page::group(tab);
        if !v.select {
            let docs = self.docs.docs();
            let on = docs.selected_item(&mut self.engine, v.os, &group);
            if on.is_some() && on != v.listed {
                v.listed = on;
                if let Some(key) = on.and_then(|o| v.key_of(o))
                    && v.picked.as_ref() != Some(&key)
                {
                    v.pick(Some(key));
                    v.select = false;
                }
            }
        }
        self.go_to_time(v);
        self.ask_past_hub(tab, v);
        let want = self.want_of(tab, v);
        if let Some((want, rope)) = want.filter(|(want, _)| v.asked.as_ref() != Some(want)) {
            v.settled = false;
            if seen && v.running.is_none() {
                self.start_past(tab, v, want, rope);
            }
        } else {
            v.settled = v.running.is_none() && v.is_ready();
        }
        let mut changed = self.write_past_rows(v);
        if v.select && !v.own.is_empty() {
            v.select = false;
            let at = v.rows().1;
            if let Some((_, o)) = at.and_then(|i| v.own.get(i)) {
                let o = *o;
                let docs = self.docs.documents();
                docs.select_in_group(v.os, &group, o.key());
                docs.reveal_selection(&mut self.engine, v.os, &group);
                v.listed = Some(o.erase());
                changed = true;
            }
        }
        changed |= self.show_picture_of(tab, v);
        changed |= self.place_question(v);
        let page = self.past_page(v);
        if page != v.drawn {
            v.drawn = page.clone();
            let obj = v.core.page;
            self.engine
                .write(tafl::Origin::Model, |w| obj.update(w, |m| *m = page));
            changed = true;
        }
        changed
    }

    /// A time in the search field selects the newest row that is not after it, one time.
    fn go_to_time(&self, v: &mut View) {
        let words = self.engine.peek(v.core.words);
        if !words::is_time(&words) {
            v.at_time = None;
            return;
        }
        // the rows of a search from before go first
        let all = v.done.as_ref().is_some_and(|d| d.want.words.is_empty());
        if !all || v.at_time.as_ref() == Some(&words) {
            return;
        }
        let now = now_ms();
        if let Some(time) = words::time_of(&words, now, stund::local(now / 1000).minute) {
            let row = v.items.iter().find(|i| i.time_ms <= time);
            let key = row.or(v.items.last()).map(|i| i.key.clone());
            if v.picked != key {
                let enter = v.enter;
                v.pick(key);
                v.enter = enter;
            }
        }
        v.at_time = Some(words);
    }

    /// What the view V of tab TAB asks now, with the text of its file; none while the file is not read.
    fn want_of(&self, tab: u64, v: &View) -> Option<(Want, Option<Rope>)> {
        let words = self.engine.peek(v.core.words);
        let words = if words::is_time(&words) {
            String::new()
        } else {
            words.trim().to_owned()
        };
        let mut want = Want {
            text: Text::Project {
                root: PathBuf::new(),
                open: BTreeMap::new(),
            },
            again: self.past.again,
            part: None,
            open: v.parts.clone(),
            words,
            hub: v.hub_no,
            picked: v.picked.clone(),
            mode: v.mode,
            choices: v.choices.clone(),
            found: self.fixed.history_found,
        };
        let docs = self.docs.docs();
        if let Some(path) = v.file.as_ref().filter(|_| v.span != Span::Project) {
            let doc = self.doc_of_tab(TabId(tab))?;
            let part = v.part.as_ref().filter(|_| v.span == Span::Selection);
            let read = docs.text_doc(doc, |d| {
                let b = d.buffer();
                let part = part.and_then(|(from, to)| {
                    let (from, to) = (b.resolve(from).ok()?, b.resolve(to).ok()?);
                    Some(from..to.max(from))
                });
                (b.local_version(), d.disk(), b.rope().clone(), part)
            });
            let (version, disk, rope, part) = read.ok()?;
            want.part = part;
            want.text = Text::File {
                path: path.clone(),
                doc,
                version,
                disk,
            };
            return Some((want, Some(rope)));
        }
        // a page's tab has no pane of a file: the view knows its window
        let project = self.project_at(v.os);
        let project = project.map(|p| p.root().to_path_buf());
        let root = match (&v.file, project) {
            (_, Some(root)) if v.file.as_ref().is_none_or(|p| p.starts_with(&root)) => root,
            (Some(path), _) => self.project_of(path),
            (None, _) => return None,
        };
        let mut open = BTreeMap::new();
        for (path, doc) in self.open_texts() {
            if path.starts_with(&root)
                && let Ok(version) = docs.text_doc(doc, |d| d.buffer().local_version())
            {
                open.insert(path, (doc, version));
            }
        }
        (want.text, want.mode) = (Text::Project { root, open }, Mode::GoBack);
        want.choices.clear();
        Some((want, None))
    }

    /// A job looks for WANT, on a thread of its own.
    fn start_past(&mut self, tab: u64, v: &mut View, want: Want, rope: Option<Rope>) {
        v.asked = Some(want.clone());
        let Some(source) = self.past_source() else {
            v.error = Some("This editor keeps no history.".to_owned());
            return;
        };
        self.past.last += 1;
        let number = self.past.last;
        let taken = v.file.as_ref().and_then(|p| self.past.taken.get(p));
        let job = Job {
            want,
            private: BTreeSet::new(),
            rope,
            source,
            taken: taken.cloned().unwrap_or_default(),
            hub: Arc::clone(&v.hub),
            before: v.done.clone(),
            now_ms: now_ms(),
        };
        let before = v.done.clone();
        let back = self.back_here();
        let languages = self.languages().clone();
        let work = move |b: &saman::Blocking, job: Job| {
            job.run(b).map(|done| {
                // with no row it is the text of the file that was asked
                let path_of = |d: &Done| match (&d.look.key, &d.want.text) {
                    (Some(k), _) => Some(k.path.clone()),
                    (None, Text::File { path, .. }) => Some(path.clone()),
                    (None, Text::Project { .. }) => None,
                };
                let same = |old: &Done| {
                    path_of(old) == path_of(&done)
                        && old.look.picture == done.look.picture
                        && old.look.before == done.look.before
                };
                // a large text is read into its document here
                let doc = (!before.as_deref().is_some_and(same)).then(|| {
                    let path = path_of(&done);
                    let text = &done.look.picture.text;
                    Box::new(made(&languages, number, path.as_deref(), text))
                });
                (done, doc)
            })
        };
        let link = self.link.clone().filter(|l| l.connection().is_some());
        let started = match link.filter(|_| matches!(job.want.text, Text::Project { .. })) {
            // the list of a project leaves out what is private now, which only the hub knows
            Some(link) => {
                let pool = link.pool().clone();
                pool.spawn("app:history-private", async move {
                    let got = async {
                        let job = judged(&link, job).await?;
                        saman::blocking::FS
                            .run("app:history", move |b| work(b, job))
                            .await?
                    };
                    let got = got.await;
                    back.run(move |app| app.looked_back(tab, number, got));
                })
                .detach("a list of a project ends with its job");
                Ok(())
            }
            None => saman::spawn_thread("app:history", move |b| {
                let got = work(b, job);
                back.run(move |app| app.looked_back(tab, number, got));
            })
            .map(drop),
        };
        match started {
            Ok(()) => v.running = Some(number),
            Err(e) => {
                tracing::error!("a history has no thread: {e}");
                v.error = Some(e.to_string());
            }
        }
    }

    fn looked_back(
        &mut self,
        tab: u64,
        number: u64,
        got: villa::Result<(Done, Option<Box<Document>>)>,
    ) {
        let v = self.past.open.get_mut(&tab);
        let Some(v) = v.filter(|v| v.running == Some(number)) else {
            return;
        };
        v.running = None;
        match got {
            Ok((done, doc)) => {
                let mut nameless = match v.span {
                    Span::Project => done.nameless(),
                    _ => Vec::new(),
                };
                nameless.truncate(NAMELESS);
                if v.nameless != nameless {
                    (v.nameless, v.names_asked) = (nameless, false);
                }
                // the row that is there for the asked one, unless the user went on
                if let Some(asked) = &mut v.asked
                    && (&v.picked, &v.choices) == (&asked.picked, &asked.choices)
                {
                    v.select |= v.picked != done.want.picked;
                    v.picked.clone_from(&done.want.picked);
                    v.choices.clone_from(&done.want.choices);
                    asked.picked.clone_from(&done.want.picked);
                    asked.choices.clone_from(&done.want.choices);
                }
                v.look_again |= done.look.changed;
                v.fresh = doc.or(v.fresh.take());
                (v.error, v.done) = (None, Some(Arc::new(done)));
            }
            Err(e) => {
                tracing::warn!("the history of a file was not read: {e}");
                v.error = Some(e.to_string());
            }
        }
        self.all_dirty();
    }

    /// The hub is asked what it knows of the file of V: at the start, after each save, and when it is there again. For the
    /// rows of a project it is asked for the names of the agents that nobody named yet.
    fn ask_past_hub(&mut self, tab: u64, v: &mut View) {
        if let Some(held) = &self.past.held {
            if v.hub_no == 0 {
                (v.hub, v.hub_no) = (Arc::new(held.marks.clone()), 1);
            }
            return;
        }
        self.ask_names(v);
        let Some(path) = v.file.clone() else {
            return;
        };
        let doc = self.doc_of_tab(TabId(tab));
        let disk = doc.and_then(|doc| self.docs.docs().text_doc(doc, |d| d.disk()).ok());
        let Some(disk) = disk.filter(|disk| v.hub_for.as_ref() != Some(disk)) else {
            return;
        };
        let Some(link) = self.link.clone().filter(|l| l.connection().is_some()) else {
            return;
        };
        v.hub_for = Some(disk);
        let root = self.project_of(&path);
        let back = self.back_here();
        let pool = link.pool().clone();
        pool.spawn("app:history-marks", async move {
            let (marks, word) = ask_hub(&link, &root, &path).await;
            back.run(move |app| {
                app.past.last += 1;
                let number = app.past.last;
                if let Some(marks) = &marks {
                    app.past.names.extend(marks.names.clone());
                }
                let Some(v) = app.past.open.get_mut(&tab) else {
                    return;
                };
                v.private = word;
                let names = &app.past.names;
                let marks = marks.map(|m| HubMarks {
                    names: names.clone(),
                    ..m
                });
                if let Some(marks) = marks.filter(|m| *m != *v.hub) {
                    (v.hub, v.hub_no) = (Arc::new(marks), number);
                }
                app.all_dirty();
            });
        })
        .detach("a question ends with the hub's answer");
    }

    /// The hub is asked who the agents of V are that have no name yet, one time for each list of them.
    fn ask_names(&mut self, v: &mut View) {
        let Some((_, path)) = v.nameless.first().filter(|_| !v.names_asked) else {
            return;
        };
        let Some(link) = self.link.clone().filter(|l| l.connection().is_some()) else {
            return;
        };
        let root = self.project_of(path);
        v.names_asked = true;
        let nameless = v.nameless.clone();
        let back = self.back_here();
        let pool = link.pool().clone();
        pool.spawn("app:history-names", async move {
            let mut names = BTreeMap::new();
            for (writer, path) in nameless {
                // the answer for one file has all of its agents
                if !names.contains_key(&writer)
                    && let Some(marks) = marks_of(&link, &root, &path).await
                {
                    names.extend(marks.names);
                }
            }
            back.run(move |app| app.names_told(names));
        })
        .detach("a question ends with the hub's answer");
    }

    /// The hub said the NAMES of agents: each view of a project has them.
    fn names_told(&mut self, names: BTreeMap<WriterId, String>) {
        let past = &mut self.past;
        past.names.extend(names);
        for v in past.open.values_mut() {
            if v.span == Span::Project && v.hub.names != past.names {
                past.last += 1;
                let marks = HubMarks {
                    names: past.names.clone(),
                    marks: v.hub.marks.clone(),
                };
                (v.hub, v.hub_no) = (Arc::new(marks), past.last);
            }
        }
        self.all_dirty();
    }

    /// What the user has to know of the list: of the selected change, and why the list ends.
    fn past_notes(&self, v: &View) -> String {
        let Some(done) = &v.done else {
            return String::new();
        };
        let mut out = done.look.info.clone();
        if !done.end.is_empty() {
            out.push(done.end.clone());
        }
        if done.cut {
            out.push(format!(
                "Only the newest {} changes are here.",
                self.fixed.history_found
            ));
        }
        let away = self.link.as_ref().is_none_or(|l| l.connection().is_none());
        let away = away && self.past.held.is_none();
        if away && v.span != Span::Project {
            out.push("Agents, commits and tests are not shown: the hub does not run.".to_owned());
        }
        out.join(" ")
    }

    /// The list draws the rows of the last answer.
    fn write_past_rows(&mut self, v: &mut View) -> bool {
        let Some(done) = v.done.clone() else {
            return false;
        };
        let now = now_ms();
        let note = if done.items.len() > SHORT {
            String::new()
        } else {
            self.past_notes(v)
        };
        let drawn_for = (note, words::clock(now).0);
        if Arc::ptr_eq(&v.items, &done.items) && v.drawn_for == drawn_for {
            return false;
        }
        let all = done.items.len();
        let mut over = String::new();
        let mut drawn = Vec::with_capacity(all);
        for (i, (item, n)) in done.items.iter().zip(numbers(&done.items)).enumerate() {
            let heading = words::heading(item.time_ms, now);
            let first = heading != over;
            if first {
                over.clone_from(&heading);
            }
            let (icon, agent, colour) = match &item.sign {
                Sign::Nothing => ("", String::new(), 0),
                Sign::Icon(icon) => (*icon, String::new(), 0),
                Sign::Agent(name, place) => ("", name.clone(), *place as u64),
            };
            // the line of an undone change and of another program's is told to a screen reader only
            let program = item.is_change() && matches!(item.sign, Sign::Icon(_));
            let plain = (item.undone || program) && !item.nested && item.more.starts_with("line ");
            let model = HistoryRow {
                heading: if first { heading } else { String::new() },
                time: words::clock(item.time_ms).1,
                icon,
                agent,
                colour,
                words: item.words.clone(),
                more: if plain {
                    String::new()
                } else {
                    item.more.clone()
                },
                inner: item.undone || item.nested,
                quiet: item.undone || item.quiet,
                note: if i + 1 == all {
                    drawn_for.0.clone()
                } else {
                    String::new()
                },
                says: says(item, i + 1, all),
            };
            drawn.push((n, model));
        }
        let held: HashMap<u64, Obj<HistoryRow>> = v.own.iter().copied().collect();
        let (spare, list) = (&mut self.past.spare_rows, v.core.rows);
        v.own = self.engine.write(tafl::Origin::Model, |w| {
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
                o.update(w, |m| *m = page::blank_row());
                spare.push(*o);
            }
            own
        });
        (v.items, v.drawn_for) = (Arc::clone(&done.items), drawn_for);
        // the selected row is the one of the same change, wherever it is now
        v.select = true;
        true
    }

    /// The text of a new picture is in the view, at its first place, or for the same row where the old one was.
    fn show_picture_of(&mut self, tab: u64, v: &mut View) -> bool {
        let (Some(doc), Some(done)) = (v.fresh.take(), v.done.clone()) else {
            return false;
        };
        let look = &done.look;
        let now = (look.key.clone(), look.mode);
        let docs = self.docs.docs();
        let old = v.core.text.get().and_then(|view| docs.view_cursor(view));
        let old = old.filter(|_| v.shown.as_ref() == Some(&now));
        let own = self.view_of_tab(TabId(tab));
        let own = own.filter(|_| v.file.is_some() && v.span != Span::Project);
        let own = own.and_then(|view| docs.view_cursor(view)).map(|c| c.0);
        let keys = v.core.text.get().is_some() && docs.keys_view(v.os) == v.core.text.get();
        let mine = v.front
            && !docs.text_focused(v.os)
            && (docs.focused(v.os).is_none() || self.has_past_keys(tab, v));
        self.close_picture(v);
        let docs = self.docs.documents();
        let id = docs.open_text(*doc);
        let view = match docs.open_view(&mut self.engine, id) {
            Ok(view) => view,
            Err(e) => {
                tracing::error!("an older text has no view: {e}");
                drop(docs.close_text(id));
                return true;
            }
        };
        let (me, start) = (docs.user_writer(), skjal::Sel { anchor: 0, head: 0 });
        if let Err(e) = docs.set_cursors(&mut self.engine, view, me, &[start]) {
            tracing::warn!("the cursor of an older text was not set: {e}");
        }
        docs.show_picture(&mut self.engine, view, &look.picture, &look.before);
        let spots = &look.picture.spots;
        let waits = look.asks.first().map(|q| q.spot);
        v.spot = waits.unwrap_or(0);
        let line = match (waits, old) {
            (None, Some((line, _))) => Some(line),
            // the text of now: the user stays where the cursor is in it
            _ if spots.is_empty() => own,
            _ => spots.get(v.spot).map(|s| s.lines.start),
        };
        if let Some(line) = line {
            docs.goto_line(&mut self.engine, view, line, 0);
        }
        v.core.text.set(Some(view));
        if keys {
            docs.focus_view(v.os, v.core.text.clone());
        } else if mine && waits.is_some() {
            // the answer that changes nothing takes the keys
            docs.clear_focus(v.os);
        }
        self.past.last += 1;
        (v.doc, v.text_no, v.shown) = (Some(id), self.past.last, Some(now));
        true
    }

    /// The view V shows no text.
    fn close_picture(&mut self, v: &mut View) {
        (v.shown, v.text_no) = (None, 0);
        let docs = self.docs.documents();
        if let Some(view) = v.core.text.take() {
            docs.close_view(view);
        }
        let doc = v.doc.take().and_then(|doc| docs.close_text(doc));
        if let Some(doc) = doc {
            self.drop_later(Box::new(doc));
        }
    }

    /// The question of the place that waits stands under it, as the text is scrolled now; whether it moved.
    fn place_question(&mut self, v: &View) -> bool {
        let ask = v.look().and_then(|l| l.asks.first());
        let view = v.core.text.get();
        let docs = self.docs.documents();
        let rect = ask
            .zip(view)
            .and_then(|(ask, view)| docs.lines_place(view, &ask.room));
        let tenths = |x: f32| (x.max(0.0) * 10.0).round() as u64;
        let at = rect.map_or((0, 0), |r| (tenths(r.y.0 + 2.0), tenths(r.x.0 + r.w.0)));
        let place = v.core.ask_at;
        if self.engine.peek(place) == at {
            return false;
        }
        self.engine.write(tafl::Origin::Model, |w| place.set(w, at));
        true
    }

    /// Window OS showed a frame: the questions of its History views follow their places. Whether one moved.
    pub(crate) fn follow_questions(&mut self, os: u64) -> bool {
        let mut moved = false;
        let waits = |v: &View| v.os == os && v.look().is_some_and(|l| !l.asks.is_empty());
        let open = self.past.open.iter().filter(|(_, v)| waits(v));
        for tab in open.map(|(tab, _)| *tab).collect::<Vec<_>>() {
            if let Some(v) = self.past.open.remove(&tab) {
                moved |= self.place_question(&v);
                self.past.open.insert(tab, v);
            }
        }
        moved
    }

    /// Why the list of V has no row: a sentence, and one below it.
    fn past_none(&self, v: &View) -> (String, String) {
        if let Some(why) = &v.error {
            return ("The history cannot be shown.".to_owned(), why.clone());
        }
        let Some(done) = v.done.as_ref().filter(|d| d.items.is_empty()) else {
            return Default::default();
        };
        if !done.want.words.is_empty() {
            return ("No change has this text.".to_owned(), String::new());
        }
        let none = match v.span {
            Span::Selection => "No change is kept for these lines.",
            Span::File => "No change is kept for this file yet.",
            Span::Project => "No change is kept for this project yet.",
        };
        let history = self.history.as_ref();
        let more = if history.is_some_and(|h| !h.kept()) {
            history
                .and_then(|h| h.trouble())
                .unwrap_or_else(|| "History is not kept here: another drgnx has it.".to_owned())
        } else if let Some(path) = v.file.as_ref().filter(|_| v.span == Span::File) {
            let ignored = v.private == Some(Privacy::Ignored);
            if self.is_private(path) && !ignored {
                "It is a secret file.".to_owned()
            } else if ignored {
                "git ignores this file.".to_owned()
            } else if super::is_off(self.settings(), path) {
                "You switched it off.".to_owned()
            } else if self.pieces.paused() {
                "Nothing new is kept now.".to_owned()
            } else {
                String::new()
            }
        } else {
            String::new()
        };
        (none.to_owned(), more)
    }

    /// What the view V shows beside its rows.
    fn past_page(&self, v: &View) -> Page {
        let mut page = page::blank_page();
        let look = v.look();
        let row = v.rows().1.map(|at| &v.items[at]);
        let path = match (v.span, look.and_then(|l| l.key.as_ref())) {
            (Span::Project, Some(key)) => Some(key.path.clone()),
            (Span::Project, None) => None,
            _ => v.file.clone(),
        };
        if let Some(path) = path {
            (page.path, page.name) = self.crumbs_of(&path);
        }
        (page.none, page.none_more) = self.past_none(v);
        page.text_no = v.text_no;
        page.span = match v.span {
            Span::Selection => 0,
            Span::File => 1,
            Span::Project => 2,
        };
        page.spans = v.file.is_some();
        page.modes = v.span != Span::Project;
        page.mode = Mode::ALL.iter().position(|m| *m == v.mode).unwrap_or(0) as u64;
        page.info = self.past_notes(v);
        page.info_here = v.items.len() > SHORT;
        page.back_key = words::shown_key(&self.chord_of("history.back"));
        page.more_open = v.more;
        page.question = v.asks.as_ref().map_or_else(Says::default, |(path, whole)| {
            // the changes were counted for what the view shows
            let same = *whole == (v.span == Span::Project);
            let all = v.done.as_ref().filter(|_| same).and_then(|d| d.all);
            words::forget(&name_of(path), *whole, all)
        });
        if let Some(row) = row {
            (page.time, page.words) = (words::clock(row.time_ms).1, row.words.clone());
        }
        let Some(look) = look else {
            return page;
        };
        page.was.clone_from(&look.title);
        if look.off.is_none() {
            (page.count, page.count_rest) = look.count.clone();
        }
        if look.picture.spots.len() > 1 {
            page.next_key = words::shown_key(&self.chord_of("history.next-place"));
        }
        page.why = match &look.off {
            _ if v.look_again => AGAIN.to_owned(),
            Some(why) => why.clone(),
            None => String::new(),
        };
        page.act.clone_from(&look.act);
        page.act_off = !look.can();
        page.act_short = match v.mode {
            _ if look.act.is_empty() => String::new(),
            _ if v.span == Span::Project => {
                let verb = look.act.split(' ').next().unwrap_or_default();
                verb.to_owned()
            }
            mode => mode.word().to_owned(),
        };
        let ask = look.asks.first();
        page.ask = ask.map_or_else(String::new, |q| q.words.clone());
        page.said = if !page.why.is_empty() {
            page.why.clone()
        } else if let Some(q) = ask {
            let (n, all) = (q.spot + 1, look.picture.spots.len());
            format!(
                "Place {n} of {all}. {} Now: {} Before: {} Enter leaves it.",
                q.words, q.now, q.before
            )
        } else {
            let count = format!("{}{}.", page.count, page.count_rest);
            let enter = if page.act.is_empty() {
                String::new()
            } else {
                format!(" Enter {}.", does(&page.act))
            };
            let mode = if v.span == Span::Project {
                look.title.as_str()
            } else {
                v.mode.word()
            };
            format!("{mode}.{enter} {count}")
        };
        page
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (D).

    use super::*;

    // Proves: a screen reader says what Enter does in a sentence.
    #[test]
    fn the_words_of_a_button_are_a_sentence() {
        assert_eq!(does("Go back to this save"), "goes back to this save");
        assert_eq!(does("Take out this change"), "takes out this change");
        assert_eq!(does("Open History of a.rs"), "opens History of a.rs");
        assert_eq!(sentence("you typed 3 lines"), "You typed 3 lines");
        assert_eq!(sentence(""), "");
    }
}

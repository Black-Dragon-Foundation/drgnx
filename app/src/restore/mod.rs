//! The editor opens as it was left (docs/develop/restore.md): the windows, the tabs, the user's place in each view, and
//! the project of each window.
//!
//! Each thing has its own owner: the workbench has the layout, a view has its scroll and its cursors. [`Restore`] keeps no
//! copy of them. What it owns is what has no other owner:
//! - the places as they are remembered ([`writer::Writer`]), and the marks that say that an owner changed;
//! - how far the start is ([`state::Start`]), and the tokens that prove it good;
//! - what waits: a place for a view that is not there yet, a tab that is held, a project whose folder is looked for.
//!
//! At the end of a turn [`App::keep_places`] compares the owners with what is remembered, and gives the writer the
//! difference. With no mark it does nothing, so an idle editor writes nothing.

pub(crate) mod acts;
pub(crate) mod layout;
pub(crate) mod page;
pub(crate) mod state;
pub(crate) mod writer;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use runstav::path_text;
use skel::api::{NHSHELL_WIN_FULLSCREEN, NHSHELL_WIN_MAXIMIZED};
use skel::event::{
    NHSHELL_STATE_ACTIVATED, NHSHELL_STATE_FULLSCREEN, NHSHELL_STATE_MAXIMIZED,
    NHSHELL_STATE_RESIZING, NHSHELL_STATE_SUSPENDED,
};
use skra::places::{
    Agents, Basis, Change, Ended, Explorer, Found, Frame, History, Inside, Kept, Place, PlacesLog,
    Shape, Side, Size, Whole, Window, WindowNo, WorkView,
};
use skra::{DocId, Trouble};
use smidja::{Origin, Region, SideFold, TabId, Vis, WorkbenchRead as _};
use tidindi::{Action, DedupTag, Level, Notice};

use crate::edit::now_ms;
use crate::frame::{App, Changed, Flight, UNTITLED, Win};
use crate::inbox::Post;
use crate::link::Msg;
use crate::project::{Project, Wanted};
use crate::workbench::LEFT_WIDTH;
use state::{Fresh, Heard, How, Start};
use writer::Writer;

/// The setting of what a start shows.
const SHOW: &str = "start.show";
const START_PAGE: &str = "start-page";

/// The kinds of places that the views of the editor keep ([`smidja::Keeps`]).
pub(crate) mod kept {
    use smidja::KeptKind;

    pub(crate) const EXPLORER: KeptKind = KeptKind("explorer");
    pub(crate) const AGENTS: KeptKind = KeptKind("agents");
    pub(crate) const CLIPBOARD: KeptKind = KeptKind("clipboard");
    pub(crate) const HISTORY: KeptKind = KeptKind("history");
    pub(crate) const REVIEW: KeptKind = KeptKind("review");
    pub(crate) const WORK: KeptKind = KeptKind("work");
}

/// What a [`Token`] proves when its last copy is dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Of {
    /// The files that the start read.
    Start,
    /// The file of this tab, which the user opened though it was held.
    Tab(u64),
}

/// Each work that can end the process holds one while it runs: the read of a file, its first parse, its first picture, and
/// the load of the grammars. An end of the process drops none.
#[derive(Clone)]
pub(crate) struct Token {
    _last: Arc<Last>,
}

struct Last {
    post: Post<Msg>,
    of: Of,
}

impl Token {
    fn new(post: &Post<Msg>, of: Of) -> Token {
        let post = post.clone();
        Token {
            _last: Arc::new(Last { post, of }),
        }
    }
}

impl Drop for Last {
    fn drop(&mut self) {
        self.post.send(Msg::Proved(self.of));
    }
}

/// Opens when the try of a start is on the disk.
type Gate = Arc<OnceLock<()>>;

/// A tab whose file is read under a token.
struct Reading {
    token: Token,
    /// The window that has its text, and the frame before the one that shows it.
    after: Option<(u64, u64)>,
}

/// The place for a view that is not there yet.
struct Waits {
    /// The file that it is a place in.
    path: Option<PathBuf>,
    kept: Kept,
}

/// The project of a window, while its folder is not known to be there.
struct Away {
    root: PathBuf,
    /// Why the folder does not open; none: it is looked at.
    why: Option<Gone>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Gone {
    NotThere,
    /// Another reason, in words.
    Refused(String),
}

/// How a project comes to be the open one.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Comes {
    /// The user opens it: each window changes to what it had for it.
    Asked,
    /// It is the one that was there, at a new place: the windows keep their tabs.
    Moved,
    /// Its folder is not there: the windows show what they had.
    Gone,
}

/// The window that the start makes.
pub struct StartWindow {
    /// Logical pixels.
    pub size: (i32, i32),
    /// `NHSHELL_WIN_*`.
    pub flags: u32,
    pub title: String,
}

#[derive(Default)]
pub(crate) struct Restore {
    writer: Writer,
    start: Start,
    /// An owner changed since the last look; SYNC: the change must outlive a loss of power.
    marked: bool,
    sync: bool,
    /// The editor ends: what closes now was not closed by the user.
    over: bool,
    /// The window that the start makes, until it is there.
    next: Option<Window>,
    /// The windows that the start makes after it, in their order.
    more: std::collections::VecDeque<Window>,
    /// What the editor was started with.
    named: Option<Project>,
    /// By the window.
    projects: BTreeMap<u64, Away>,
    /// By the tab.
    waits: BTreeMap<u64, Waits>,
    /// By the tab: the History view that was over a text which is there now.
    pasts: BTreeMap<u64, History>,
    /// By the window: what its Explorer and its Agents panel had, until they are there. None: the Explorer had nothing.
    explorers: BTreeMap<u64, Option<Explorer>>,
    agents: BTreeMap<u64, Agents>,
    /// By the window: what the Work view of its left panel had, and the project, until the project is read.
    works: BTreeMap<u64, (Option<PathBuf>, WorkView)>,
    /// The tabs whose file is not read before the user opens it; true: the user did.
    held: BTreeMap<u64, bool>,
    reading: BTreeMap<u64, Reading>,
    /// The start's own token, until its files are asked for.
    own: Option<Token>,
    /// The files of the start are read after this is set: the try is on the disk then.
    gate: Option<Gate>,
    /// No grammar is loaded before the user opens a text.
    no_grammars: bool,
    /// A project was opened in this run.
    opened: bool,
    /// What says that a folder that was gone is there again.
    watches: BTreeMap<u64, eitri::watch::Watch>,
}

impl Restore {
    /// Tab TAB waits for the user after two bad starts: for a picture.
    pub(crate) fn hold_made_tab(&mut self, tab: u64) {
        self.held.insert(tab, false);
    }

    /// The user was at LINE of the file PATH in tab TAB: for a picture.
    pub(crate) fn hold_made_place(&mut self, tab: u64, path: PathBuf, line: u32) {
        let spot = skra::places::Spot {
            line,
            ..Default::default()
        };
        let kept = Kept::Text(Place {
            basis: Basis::File {
                size: 0,
                mtime_ns: 0,
            },
            top: spot,
            left: 0,
            selections: vec![(spot, spot)],
            folds: Vec::new(),
            wrap: None,
            zoom: None,
        });
        let path = Some(path);
        self.waits.insert(tab, Waits { path, kept });
    }

    /// An owner of a place changed. SYNC: the change must outlive a loss of power.
    pub(crate) fn mark(&mut self, sync: bool) {
        self.marked = true;
        self.sync |= sync;
    }

    /// The start says what HEARD makes of it. A start that is good is on the disk.
    fn heard(&mut self, heard: Heard) {
        let was = self.start;
        self.start = was.next(heard);
        if self.start != was {
            tracing::debug!("the start: {was:?}, then {:?}", self.start);
            if self.start == Start::Good && was != Start::Making {
                self.writer.give(vec![Change::Good], true);
            }
        }
    }

    /// What waits for the tabs and the panels of INSIDE, which window OS shows. While the start fills a window, the files
    /// that show are read under its token.
    fn expect(&mut self, os: u64, inside: &Inside) {
        let root = inside.root.as_deref();
        let explorer = match &inside.explorer {
            Kept::Explorer(kept) => Some(kept.clone()),
            _ => None,
        };
        self.explorers.insert(os, explorer);
        self.agents.remove(&os);
        if let Kept::Agents(kept) = &inside.agents {
            self.agents.insert(os, kept.clone());
        }
        self.works.remove(&os);
        if let Kept::Work(kept) = &inside.work {
            self.works.insert(os, (inside.root.clone(), kept.clone()));
        }
        for t in inside.tabs() {
            if t.view != Kept::Nothing || t.held {
                let (path, kept) = (layout::path_in(t, root), t.view.clone());
                self.waits.insert(t.no.0, Waits { path, kept });
            }
            if t.held {
                self.held.insert(t.no.0, false);
            }
        }
        let Some(token) = &self.own else {
            return;
        };
        for t in layout::shown_tabs(inside) {
            if !t.held && layout::path_in(t, root).is_some() {
                let token = token.clone();
                self.reading.insert(t.no.0, Reading { token, after: None });
            }
        }
    }

    /// What the Work view of the left panel of window OS had in the project ROOT; it waits no more.
    pub(crate) fn work_of(&mut self, os: u64, root: &Path) -> Option<WorkView> {
        let mine = self
            .works
            .get(&os)
            .is_some_and(|w| w.0.as_deref() == Some(root));
        mine.then(|| self.works.remove(&os)).flatten().map(|w| w.1)
    }

    /// The place that waits for tab TAB, which shows PATH.
    pub(crate) fn place_for(&self, tab: u64, path: &Path) -> Option<&Place> {
        match self.waits.get(&tab) {
            Some(Waits {
                path: Some(of),
                kept:
                    Kept::Text(place)
                    | Kept::History(History {
                        under: Some(place), ..
                    }),
            }) if of == path => Some(place),
            _ => None,
        }
    }

    /// Tab TAB is held, and the user did not open it yet.
    pub(crate) fn is_held(&self, tab: u64) -> bool {
        self.held.get(&tab) == Some(&false)
    }

    /// What a read for tab TAB waits for.
    pub(crate) fn gate_of(&self, tab: Option<u64>) -> Option<Gate> {
        let of_start = tab.is_some_and(|t| self.reading.contains_key(&t));
        self.gate.clone().filter(|_| of_start)
    }

    /// What the load of the grammars holds and waits for; none: they are not loaded yet.
    pub(crate) fn grammars(&self) -> Option<(Option<Token>, Option<Gate>)> {
        (!self.no_grammars).then(|| (self.own.clone(), self.gate.clone()))
    }

    /// Tab TAB lets its file go, or shows why there is none: nothing is proved about it, and nothing is read for it.
    pub(crate) fn no_read(&mut self, tab: u64) {
        if let Some(held) = self.held.get_mut(&tab) {
            *held = false;
        }
        self.reading.remove(&tab);
    }

    /// Tab TAB shows the file PATH now, which is another one: nothing of the one before waits. What waits for PATH stays:
    /// the folder of the project moved, and its tabs came along.
    pub(crate) fn other_file(&mut self, tab: u64, path: Option<&Path>) {
        let of = self.waits.get(&tab).and_then(|w| w.path.as_deref());
        if of.is_some() && of == path {
            return;
        }
        self.waits.remove(&tab);
        self.pasts.remove(&tab);
        self.held.remove(&tab);
        self.reading.remove(&tab);
    }

    /// Window OS showed its frame SHOWN: the texts that it has were drawn.
    pub(crate) fn shown(&mut self, os: u64, shown: u64) {
        self.reading
            .retain(|_, r| !r.after.is_some_and(|(w, c)| w == os && c < shown));
    }
}

/// The shape that the desktop's word STATES says.
fn shape_of(states: u32) -> Shape {
    if states & NHSHELL_STATE_FULLSCREEN != 0 {
        Shape::FullScreen
    } else if states & NHSHELL_STATE_MAXIMIZED != 0 {
        Shape::Maximised
    } else {
        Shape::Plain
    }
}

/// The name of the project ROOT.
pub(crate) fn root_name(root: &Path) -> String {
    Project::unread(root.to_path_buf()).name()
}

/// Whether a configure that makes the states of a window WAS into NOW is an event that its places are written for: the shape
/// is another one, the keyboard left, the window is hidden, or it has another size and nobody resizes it now.
pub(crate) fn configure_marks(was: u32, now: u32, resized: bool) -> bool {
    let lost = was & !now;
    let resizes = now & NHSHELL_STATE_RESIZING != 0;
    shape_of(was) != shape_of(now)
        || lost & (NHSHELL_STATE_ACTIVATED | NHSHELL_STATE_RESIZING) != 0
        || now & !was & NHSHELL_STATE_SUSPENDED != 0
        || (resized && !resizes)
}

impl App {
    /// An owner of a place changed. SYNC: the change must outlive a loss of power.
    pub(crate) fn mark_places(&mut self, sync: bool) {
        self.restore.mark(sync);
    }

    /// The project ROOT is forgotten: what waits for it, and the closed tabs of the windows that show it.
    pub(crate) fn forget_places_of(&mut self, root: &Path) {
        let changes = self.restore.writer.read(|w| state::forget_root(w, root));
        let windows: Vec<u64> = self.wins.keys().copied().collect();
        for os in windows {
            if self.root_at(os) == Some(root) {
                self.forget_closed(os);
            }
        }
        self.restore.writer.forget(changes);
    }

    /// Window OS has no closed tabs any more.
    fn forget_closed(&mut self, os: u64) {
        let done = self.intent(os, |d, w| d.forget_closed(w).map(drop));
        if let Err(r) = done {
            tracing::warn!("window {os} keeps its closed tabs: {r}");
        }
    }

    /// The open project of window OS; none: the window shows the start page, or looks for its folder. New code reads the
    /// project of a window with this call.
    pub fn project_at(&self, os: u64) -> Option<&Project> {
        let waits = self.restore.projects.contains_key(&os);
        self.open_projects.at(os).filter(|_| !waits)
    }

    /// The project of window OS: the open one, or the one whose folder is looked for.
    pub(crate) fn root_at(&self, os: u64) -> Option<&Path> {
        let looked = self.restore.projects.get(&os).map(|p| p.root.as_path());
        looked.or_else(|| self.open_projects.at(os).map(Project::root))
    }

    /// The project that some window shows.
    pub(crate) fn root_here(&self) -> Option<&Path> {
        let open = self.open_projects.shown().map(Project::root);
        open.or_else(|| {
            self.restore
                .projects
                .values()
                .next()
                .map(|p| p.root.as_path())
        })
    }

    /// Whether window OS looked for its project's folder and did not get it.
    pub(crate) fn has_no_folder(&self, os: u64) -> bool {
        let looked = self.restore.projects.get(&os);
        looked.is_some_and(|p| p.why.is_some())
    }

    /// The name of the project of window OS; empty with none.
    pub(crate) fn root_name(&self, os: u64) -> String {
        self.root_at(os).map_or_else(String::new, root_name)
    }

    /// The folder ROOT of window OS is not there: for a picture.
    pub(crate) fn hold_made_gone(&mut self, os: u64, root: PathBuf) {
        let why = Some(Gone::NotThere);
        self.restore.projects.insert(os, Away { root, why });
    }

    /// What the Explorer says of a folder that does not open: a title, and what comes then. None: it is there.
    pub(crate) fn folder_gone(&self) -> Option<(String, String)> {
        let (root, why) = self.root_gone()?;
        let path = self.welcome.path_of(root);
        let back = "The project comes back with the folder.";
        Some(match why {
            Gone::NotThere => (
                "Folder not found".to_owned(),
                format!("{path} is not there. {back}"),
            ),
            Gone::Refused(why) => {
                let why = why.trim_end_matches('.');
                ("Folder does not open".to_owned(), format!("{why}. {back}"))
            }
        })
    }

    /// Whether PATH is in the folder of the project, which is not there.
    pub(crate) fn went_with_folder(&self, path: &Path) -> bool {
        let gone = self.root_gone();
        gone.is_some_and(|(root, why)| *why == Gone::NotThere && path.starts_with(root))
    }

    /// Why the folder of the open project is not there.
    pub(crate) fn root_gone(&self) -> Option<(&Path, &Gone)> {
        let mut all = self.restore.projects.values();
        all.find_map(|p| Some((p.root.as_path(), p.why.as_ref()?)))
    }

    /// What the text of the file PATH is now, for a place in it.
    fn basis_of(&self, path: &Path) -> Basis {
        let event = self.text_at(path).and_then(|doc| {
            let last = |d: &skjal::Document| {
                let unsaved = crate::unsaved::is_unsaved(d.state());
                unsaved.then(|| d.last_event()).flatten()
            };
            self.docs.docs().text_doc(doc, last).ok().flatten()
        });
        match event {
            Some(event) => Basis::Journal { event },
            None => {
                let (size, mtime_ns) = self.stat_of(path).unwrap_or_default();
                Basis::File { size, mtime_ns }
            }
        }
    }

    /// The user's place in tab TAB, which shows the file PATH or a page, in a window with the project ROOT.
    fn kept_of(&self, tab: u64, path: Option<&Path>, root: Option<&Path>) -> Kept {
        let place = path.and_then(|path| {
            let view = self.view_of_tab(TabId(tab))?;
            self.docs.docs().place_of(view, self.basis_of(path))
        });
        let page = self.past_kept(tab, root, place.clone());
        let page = page.or_else(|| self.clipboard_kept(tab));
        let page = page.or_else(|| self.review_kept(tab));
        let page = page.or_else(|| self.work_kept(tab));
        if let Some(page) = page.or_else(|| self.talk_kept(tab)) {
            return page;
        }
        match (place, self.restore.waits.get(&tab)) {
            (Some(place), _) => Kept::Text(place),
            (None, Some(w)) if w.path.as_deref() == path => w.kept.clone(),
            (None, _) => Kept::Nothing,
        }
    }

    /// The view of tab TAB, of the file PATH, closes: its place waits for the next one.
    pub(crate) fn view_goes(&mut self, tab: u64, path: Option<&Path>) {
        self.look_at_review(tab);
        let os = self.wins.keys().next().copied();
        let os = self.file_of_tab(TabId(tab)).map(|f| f.0).or(os);
        let root = os.and_then(|os| self.root_at(os));
        let kept = self.kept_of(tab, path, root);
        if kept != Kept::Nothing {
            let path = path.map(Path::to_path_buf);
            self.restore.waits.insert(tab, Waits { path, kept });
        }
    }

    /// The view V of tab TAB is there, over the text of the file PATH: it goes where the user was. False: no place waits.
    pub(crate) fn view_comes(
        &mut self,
        tab: u64,
        path: &Path,
        v: tafl::Obj<mynd::view::ViewModel>,
    ) -> bool {
        let place = self.restore.place_for(tab, path).cloned();
        let waits = self.restore.waits.remove(&tab);
        if let Some(Waits {
            path: Some(of),
            kept: Kept::History(past),
        }) = waits
            && of == path
        {
            self.restore.pasts.insert(tab, past);
        }
        let Some(mut place) = place else {
            return false;
        };
        // the lines of a fold are those of the text that it was made in
        if place.basis != self.basis_of(path) {
            place.folds.clear();
        }
        self.docs.documents().start_at(&mut self.engine, v, &place);
        true
    }

    /// The page of tab TAB is made: what it had when it was left.
    pub(crate) fn page_comes(&mut self, tab: u64) -> Option<Kept> {
        let page = self.restore.waits.get(&tab)?.path.is_none();
        page.then(|| self.restore.waits.remove(&tab).map(|w| w.kept))
            .flatten()
    }

    /// Whether what the Explorer of window OS had when it was left still waits for its view.
    pub(crate) fn explorer_waits(&self, os: u64) -> bool {
        self.restore.explorers.contains_key(&os)
    }

    /// What waits for the Explorer of window OS, one time.
    pub(crate) fn take_explorer(&mut self, os: u64) -> Option<skra::places::Explorer> {
        self.restore.explorers.remove(&os).flatten()
    }

    /// The Agents panel of window OS is as it was left.
    fn agents_come(&mut self, os: u64) {
        let root = self.root_at(os).map(Path::to_path_buf);
        let (Some(root), Some(kept)) = (root, self.restore.agents.remove(&os)) else {
            return;
        };
        self.agents_back(os, &root, &kept);
        if !kept.drawer {
            return;
        }
        // a window that has room for the panel now has no drawer
        let opens = self.intent(os, |d, w| {
            let folded = d.fold(w).is_some_and(|f| f.right == SideFold::Folded);
            if folded {
                d.side(w, Region::Right, Vis::Show, Origin::User)?;
            }
            Ok(folded)
        });
        if opens.unwrap_or(false) {
            self.keys_to_agents(os);
        }
    }

    /// The list of the Agents panel of window OS gets the keys.
    pub(crate) fn keys_to_agents(&mut self, os: u64) {
        let list = crate::agents::list::panel(os);
        self.docs.documents().want_list(os, &list);
    }

    /// Tab TAB of window OS shows the text DOC now: a read under a token ends with the frame that shows it and with its
    /// first parse.
    pub(crate) fn text_comes(&mut self, tab: u64, os: u64, doc: DocId) {
        if let Some(past) = self.restore.pasts.remove(&tab)
            && let Some((_, file)) = self.file_of_tab(TabId(tab))
        {
            let file = file.to_path_buf();
            let keys = self.current_tab(os) == Some(TabId(tab))
                && self.focus_of(os) == Some(Region::Center);
            self.past_comes(os, TabId(tab), file, &past, keys);
        }
        // another tab opened the file: this one has nothing to wait for
        if self.restore.is_held(tab) {
            self.restore.held.remove(&tab);
            self.mark_places(true);
        }
        let Some(w) = self.windows.get(&os) else {
            return;
        };
        // the frame that is painted now does not have the text
        let commits = w.commits + u64::from(w.flight == Flight::Composing);
        let colours = self.colours_come();
        let Some(r) = self.restore.reading.get_mut(&tab) else {
            return;
        };
        if r.after.is_none() {
            r.after = Some((os, commits));
            if colours {
                let token = Box::new(r.token.clone());
                self.docs.documents().guard_parse(doc, token);
            }
        }
    }

    /// The size and the shape of window OS, as a later run makes it. While the desktop resizes it, and before the desktop
    /// said its size, it is what is remembered.
    fn frame_now(&self, os: u64, no: WindowNo, win: &Win) -> Frame {
        if !win.configured || win.states & NHSHELL_STATE_RESIZING != 0 {
            let known = |w: &Whole| w.window(no).map(|w| w.frame.clone());
            if let Some(frame) = self.restore.writer.read(known) {
                return frame;
            }
        }
        let of = |n: i32| u32::try_from(n).unwrap_or(0);
        Frame {
            size: Size {
                w: of(win.plain.0),
                h: of(win.plain.1),
            },
            shape: shape_of(win.states),
            display: None,
            // only a zoom that is not the normal one is kept
            zoom: (self.displays.scale(os).map(|s| s.window))
                .filter(|z| (z - 1.0).abs() > f32::EPSILON),
        }
    }

    /// Window OS as its owners have it now.
    fn window_now(&mut self, os: u64) -> Option<Window> {
        let w = *self.wins.get(&os)?;
        let (kept, drawer) = {
            let snap = self.workbench.snapshot(&mut self.engine);
            let draft = snap.read();
            let over = draft.side_overlay(w);
            (draft.keep_layout(w)?, over == Some(Region::Right))
        };
        let root = self.root_at(os).map(Path::to_path_buf);
        let mut inside = layout::inside_of(&kept, root.clone());
        layout::each_tab(&mut inside, |t| {
            let path = layout::path_in(t, root.as_deref());
            t.held = self.restore.held.contains_key(&t.no.0);
            self.look_at_review(t.no.0);
            t.view = self.kept_of(t.no.0, path.as_deref(), root.as_deref());
        });
        let mine = self.explorers.get(&os).map(|x| x.root()) == root.as_deref();
        inside.explorer = match self.restore.explorers.get(&os) {
            Some(Some(waits)) => Kept::Explorer(waits.clone()),
            _ if mine => self.explorer_kept(os),
            _ => Kept::Nothing,
        };
        inside.agents = match (self.restore.agents.get(&os), &root) {
            (Some(waits), _) => Kept::Agents(waits.clone()),
            (None, Some(root)) => self.agents_kept(os, root, drawer),
            (None, None) => Kept::Nothing,
        };
        inside.work = match self.restore.works.get(&os) {
            Some((_, waits)) => Kept::Work(waits.clone()),
            None => self.work_panel_kept(os, root.as_deref()),
        };
        let no = WindowNo(w.0);
        let win = self.windows.get(&os)?;
        Some(Window {
            no,
            frame: self.frame_now(os, no, win),
            inside,
        })
    }

    /// What the owners changed since the last look, as the changes of what is remembered; and whether more than a place
    /// changed.
    fn places_changed(&mut self) -> (Vec<Change>, bool) {
        let (mut out, mut more) = (Vec::new(), false);
        let mut tabs = BTreeSet::new();
        for os in self.wins.keys().copied().collect::<Vec<_>>() {
            let Some(now) = self.window_now(os) else {
                continue;
            };
            tabs.extend(now.inside.tabs().map(|t| t.no.0));
            let no = now.no;
            let was = self.restore.writer.read(|w| w.window(no).cloned());
            let known = was.is_some();
            let was = was.unwrap_or_else(|| Window {
                no,
                frame: Frame::default(),
                inside: Inside::default(),
            });
            if !known || was.frame != now.frame {
                out.push(Change::Frame {
                    window: no,
                    frame: now.frame,
                });
                more = true;
            }
            let (changes, other) = layout::changes_of(no, &was.inside, now.inside);
            out.extend(changes);
            more |= other;
        }
        // what waits for a tab that is gone for good
        self.restore.waits.retain(|t, _| tabs.contains(t));
        self.restore.held.retain(|t, _| tabs.contains(t));
        let front = self.front().and_then(|os| self.wins.get(&os));
        let front = front.map(|w| WindowNo(w.0));
        let next = {
            let snap = self.workbench.snapshot(&mut self.engine);
            snap.read().last_id() + 1
        };
        let ran = self.palette.last_ran(self.fixed.recent_commands);
        if self.restore.writer.read(|w| w.ran != ran) {
            out.push(Change::Ran(ran));
        }
        let (was_front, was_next) = self.restore.writer.read(|w| (w.front, w.next));
        if was_front != front {
            out.push(Change::Front(front));
        }
        if was_next < next {
            out.push(Change::Next(next));
        }
        (out, more)
    }

    /// The end of a turn: what the owners changed is given to the writer. While the pointer drags something, its end does.
    pub(crate) fn keep_places(&mut self) {
        let restore = &self.restore;
        if !restore.marked || restore.over || self.active_drag.is_some() {
            return;
        }
        let (changes, more) = self.places_changed();
        self.restore.marked = false;
        let sync = std::mem::take(&mut self.restore.sync) | more;
        if sync || !changes.is_empty() {
            self.restore.writer.give(changes, sync);
        }
    }

    /// The editor ends in the normal way HOW: its windows stay in the places as they are now.
    pub(crate) fn places_end(&mut self, how: Ended) {
        if self.restore.over {
            return;
        }
        let (mut changes, _) = self.places_changed();
        changes.push(Change::Ended(how));
        self.restore.writer.give(changes, true);
        self.restore.over = true;
    }

    /// Window OS closes. The last one ends the editor; another one waits with its project.
    pub(crate) fn place_closes(&mut self, os: u64) {
        if self.windows.len() == 1 && self.windows.contains_key(&os) {
            return self.places_end(Ended::Quit);
        }
        let Some(window) = self.window_now(os).filter(|_| !self.restore.over) else {
            return;
        };
        let gone = Change::Gone(window.no);
        let away = |w: &Whole| state::closed_alone(w, window, now_ms());
        let mut changes: Vec<Change> = self.restore.writer.read(away).into_iter().collect();
        changes.push(gone);
        self.restore.writer.give(changes, true);
        self.restore.projects.remove(&os);
        self.restore.watches.remove(&os);
    }

    /// What is remembered is on the disk, or the disk does not answer. The run loop calls it before the editor ends.
    #[doc(hidden)]
    pub fn end_places(&mut self, b: &saman::Blocking) {
        self.restore.writer.end(b);
    }

    /// The places keep as many projects and windows as the settings say.
    pub(crate) fn keep_bounds(&mut self) {
        let f = &self.fixed;
        self.restore
            .writer
            .keep(f.places_projects, f.places_windows);
    }

    /// What is remembered now, for a test.
    #[doc(hidden)]
    pub fn places_now(&self) -> Whole {
        self.restore.writer.read(Whole::clone)
    }

    /// Wait until what was given so far is written, or refused: for a test. False: the writer ended before.
    #[doc(hidden)]
    pub fn flush_places(&self, b: &saman::Blocking) -> bool {
        let (tx, rx) = std::sync::mpsc::channel();
        self.restore.writer.give_then(Vec::new(), move || {
            saman::delivered(tx.send(()), "the test");
        });
        saman::recv(b, &rx).is_ok()
    }

    /// Read what the folder DIR remembers, and say which window the start makes: the editor was started with PATH. The
    /// caller has the lock of DIR. It comes before the window, so the first picture has the window's size and its tabs. A
    /// PATH that cannot be opened ends the start.
    pub fn start_places(
        &mut self,
        b: &saman::Blocking,
        dir: &Path,
        path: Option<&Path>,
    ) -> villa::Result<StartWindow> {
        let named = path.map(|p| Project::open(b, p)).transpose()?;
        let (whole, why) = match PlacesLog::open(b, dir) {
            Ok(read) => {
                if read.cut > 0 {
                    tracing::warn!("{} bytes at the end of the places were cut", read.cut);
                }
                let (whole, why) = match read.found {
                    Found::Never => (Whole::default(), Some(Fresh::Never)),
                    Found::Damaged => (Whole::default(), Some(Fresh::Damaged)),
                    Found::Places(whole) => (*whole, None),
                };
                self.restore.writer = Writer::start(read.log, whole.clone(), self.notices.clone())?;
                self.keep_places();
                (whole, why)
            }
            Err(e) => {
                tracing::warn!("the places cannot be used: {e}");
                self.notices.post(writer::refused(Some(&Trouble::of(&e))));
                (Whole::default(), Some(Fresh::NoFolder))
            }
        };
        self.restore.heard(Heard::Read(why));
        if why == Some(Fresh::Damaged) {
            self.welcome.say_damaged(&mut self.engine);
        }
        self.palette.set_ran(whole.ran.clone());
        let show: String = self.settings().get(SHOW)?;
        let how = match &named {
            Some(p) if p.file().is_some() => How::File(p.root().to_path_buf()),
            Some(p) => How::Folder(p.root().to_path_buf()),
            None if show == START_PAGE => How::StartPage,
            None => How::AsLeft,
        };
        let state::Begin {
            window,
            more,
            mut changes,
            held,
        } = state::begin(&whole, &how, now_ms(), self.fixed.closed_tabs);
        self.restore.more = more.into();
        let root = window.inside.root.as_deref();
        let reads = layout::shown_tabs(&window.inside)
            .iter()
            .any(|t| !t.held && layout::path_in(t, root).is_some());
        self.restore.no_grammars = held;
        if reads {
            // no file is read before the disk has it that this start tries
            changes.push(Change::Trying(whole.tries + 1));
            let gate = Arc::new(OnceLock::new());
            self.restore.gate = Some(gate.clone());
            self.restore.own = Some(Token::new(&self.post, Of::Start));
            self.restore.writer.give_then(changes, move || {
                gate.get_or_init(|| ());
            });
        } else if !changes.is_empty() {
            self.restore.writer.give(changes, true);
        }
        let size = window.frame.size;
        let of = |n: u32| i32::try_from(n).unwrap_or(0);
        let start = StartWindow {
            size: match (of(size.w), of(size.h)) {
                (w, h) if w > 0 && h > 0 => (w, h),
                _ => crate::run::DEFAULT_SIZE,
            },
            flags: match window.frame.shape {
                Shape::Plain => 0,
                Shape::Maximised => NHSHELL_WIN_MAXIMIZED,
                Shape::FullScreen => NHSHELL_WIN_FULLSCREEN,
            },
            title: root.map_or_else(|| UNTITLED.to_owned(), root_name),
        };
        self.restore.named = named;
        self.restore.next = Some(window);
        Ok(start)
    }

    /// The last id that a window or a tab of an earlier run had: a new one gets a later one, so that what is remembered for an
    /// id is of one thing.
    pub(crate) fn last_id_kept(&self) -> u64 {
        self.restore.writer.read(|w| w.next).saturating_sub(1)
    }

    /// The window that the start makes, for the OS window OS: what waits for it is known before its tabs come.
    pub(crate) fn take_next_window(&mut self, os: u64) -> Option<Window> {
        let window = self
            .restore
            .next
            .take()
            .or_else(|| self.restore.more.pop_front())?;
        self.restore.expect(os, &window.inside);
        let open = self.open_projects.shown().map(Project::root);
        if let Some(root) = window
            .inside
            .root
            .clone()
            .filter(|r| open != Some(r.as_path()))
        {
            self.restore.projects.insert(os, Away { root, why: None });
        }
        Some(window)
    }

    /// The size that the next window of the start had; none: no window of the start waits.
    pub(crate) fn next_window_size(&self) -> Option<(i32, i32)> {
        let size = &self.restore.more.front()?.frame.size;
        match (i32::try_from(size.w), i32::try_from(size.h)) {
            (Ok(w), Ok(h)) if w > 0 && h > 0 => Some((w, h)),
            _ => None,
        }
    }

    /// Window OS, which the start made, is there: its project is looked for, and what the editor was started with opens.
    pub fn begin_places(&mut self, os: u64) -> villa::Result<Changed> {
        let named = self.restore.named.take();
        let root = self.root_at(os).map(Path::to_path_buf);
        let file = named
            .as_ref()
            .and_then(Project::file)
            .map(Path::to_path_buf);
        match (named, root) {
            (Some(p), Some(root)) if p.root() != root => self.look_for_root(os, root),
            (Some(p), _) => {
                self.opened_as(Some(os), p, Comes::Asked);
            }
            (None, Some(root)) => self.look_for_root(os, root),
            (None, None) => {}
        }
        if let Some(file) = file {
            self.open_tab(os, &file, smidja::How::Pin)?;
        }
        self.keys_home(os);
        self.agents_come(os);
        // the other windows of the last time are made by the turn
        for _ in 0..self.restore.more.len() {
            self.shell_acts
                .push((os, crate::frame::WindowAct::NewWindow));
        }
        let held = self.restore.no_grammars;
        let own = self.restore.own.take();
        let reads = own.is_some();
        self.restore.heard(Heard::Made { reads, held });
        drop(own);
        Ok(self.all_dirty())
    }

    /// The keys of window OS go to the part that it was worked in.
    fn keys_home(&mut self, os: u64) {
        match self.focus_of(os) {
            Some(Region::Left) => self.docs.documents().want_list(os, "explorer"),
            Some(Region::Right) => self.keys_to_agents(os),
            _ => {
                let tab = self.current_tab(os);
                self.keys_to(os, tab);
            }
        }
    }

    /// The part of window OS that has the focus.
    fn focus_of(&mut self, os: u64) -> Option<Region> {
        let w = *self.wins.get(&os)?;
        let snap = self.workbench.snapshot(&mut self.engine);
        snap.read().keep_layout(w).map(|k| k.focus)
    }

    /// The folder ROOT of window OS is looked at off this thread.
    fn look_for_root(&mut self, os: u64, root: PathBuf) {
        self.restore.projects.insert(
            os,
            Away {
                root: root.clone(),
                why: None,
            },
        );
        self.ask_open(os, "project.open", Wanted::Path(root));
    }

    /// Window OS asked for another path, which is not its project now: the look for its own project goes on.
    pub(crate) fn look_on(&mut self, os: u64) {
        let looked = self.restore.projects.get(&os);
        if let Some(root) = looked.filter(|p| p.why.is_none()).map(|p| p.root.clone()) {
            self.look_for_root(os, root);
        }
    }

    /// Whether window OS waits for the folder of its own project, and asked for WANTED.
    pub(crate) fn looks_for(&self, os: u64, wanted: &Wanted) -> bool {
        let looked = self.restore.projects.get(&os);
        looked.is_some_and(|p| *wanted == Wanted::Path(p.root.clone()))
    }

    /// How the project ROOT, which window OS asked for with COMMAND and WANTED, comes to be the open one.
    pub(crate) fn comes_as(&self, os: u64, command: &str, wanted: &Wanted, root: &Path) -> Comes {
        let gone = self
            .restore
            .projects
            .get(&os)
            .is_some_and(|p| p.why.is_some());
        let new = self.restore.writer.read(|w| w.away_of(root).is_none());
        let found = gone && command == "file.open-folder" && new;
        if self.looks_for(os, wanted) || found {
            Comes::Moved
        } else {
            Comes::Asked
        }
    }

    /// The open that window OS asked for failed for the reason E; WANTED was asked. Whether the window says it itself: its
    /// own project has no folder.
    pub(crate) fn root_not_opened(&mut self, os: u64, wanted: &Wanted, e: &villa::Error) -> bool {
        let Some(p) = self.restore.projects.get(&os) else {
            return false;
        };
        let (root, looks) = (p.root.clone(), p.why.is_none());
        if !self.looks_for(os, wanted) {
            self.look_on(os);
            return false;
        }
        let why = match e.kind() {
            villa::Kind::NotFound => Gone::NotThere,
            _ => Gone::Refused(e.message().to_owned()),
        };
        // every window of that project says it
        let windows = self.wins.keys().copied();
        let mine: Vec<u64> = windows
            .filter(|os| self.root_at(*os) == Some(root.as_path()))
            .collect();
        if looks {
            self.opened_as(Some(os), Project::unread(root.clone()), Comes::Gone);
        }
        for os in mine {
            let (root, why) = (root.clone(), Some(why.clone()));
            self.restore.projects.insert(os, Away { root, why });
        }
        self.watch_root(os, root);
        self.sync_chrome();
        true
    }

    /// The folder ROOT of window OS is not there: the window hears when it comes back ([`Msg::Folder`]).
    fn watch_root(&mut self, os: u64, root: PathBuf) {
        let (post, back) = (self.post.clone(), self.back_here());
        let watched = saman::spawn_thread("app:watch-root", move |b| {
            let of = root.clone();
            let changed = move || post.send(Msg::Folder(os, of.clone()));
            let watch = crate::pane::watch_one(b, &root, &changed);
            // it can have come between the look and the watch
            if eitri::fs::is_dir(b, &root) {
                changed();
            }
            back.run(move |app| {
                if let Some(watch) = watch.filter(|_| app.wins.contains_key(&os)) {
                    app.restore.watches.insert(os, watch);
                }
            });
        });
        match watched {
            Ok(thread) => drop(thread),
            Err(e) => tracing::warn!("a folder that is gone is not watched: {e}"),
        }
    }

    /// Something changed where the folder ROOT of window OS was: it is looked at again.
    pub(crate) fn root_moved(&mut self, os: u64, root: &Path) {
        let gone = self.restore.projects.get(&os);
        let gone = gone.is_some_and(|p| p.root == root && p.why.is_some());
        if gone && !self.opens.has(os) {
            self.ask_open(os, "project.open", Wanted::Path(root.to_path_buf()));
        }
    }

    /// Window OS waits no more for the folder of its project: it shows the start page, and its tabs wait with the project.
    pub(crate) fn leave_project(&mut self, os: u64) {
        let looked = self.restore.projects.get(&os);
        if looked.is_none_or(|p| p.why.is_some()) {
            return;
        }
        let Some(window) = self.window_now(os) else {
            return;
        };
        let keep = self.fixed.closed_tabs;
        let read = |w: &Whole| state::leave(w, &window, now_ms(), keep);
        let (changes, inside) = self.restore.writer.read(read);
        self.restore.writer.give(changes, true);
        self.restore.projects.remove(&os);
        self.fill_window(os, &inside);
    }

    /// Window ASKING (none: every window) opens the project ROOT, which COMES so. The first answer is what each window
    /// that changes shows then; the second is the windows that show ROOT from now on. Only the asking window changes,
    /// with those that waited for the same folder. The project before, and what those windows had, is remembered in the
    /// same group.
    pub(crate) fn change_places(
        &mut self,
        asking: Option<u64>,
        root: &Path,
        comes: Comes,
    ) -> (Vec<(u64, Inside)>, Vec<u64>) {
        let mut out = Vec::new();
        let mut shows = Vec::new();
        // a folder that was looked for, found elsewhere or not at all: every window that looked for it goes along
        let from = asking.and_then(|os| self.root_at(os).map(Path::to_path_buf));
        let ms = now_ms();
        let mut changes = Vec::new();
        let mut now = self.restore.writer.read(Whole::clone);
        self.keep_waiting();
        for os in self.wins.keys().copied().collect::<Vec<_>>() {
            let asks = match (asking, comes) {
                (None, _) => true,
                (Some(a), Comes::Asked) => a == os,
                (Some(a), Comes::Moved | Comes::Gone) => {
                    a == os || (from.is_some() && self.root_at(os) == from.as_deref())
                }
            };
            if self.root_at(os) == Some(root) {
                // one that waited for this folder has its project now
                if asks || self.restore.projects.contains_key(&os) {
                    self.restore.projects.remove(&os);
                    self.restore.watches.remove(&os);
                    shows.push(os);
                }
                continue;
            }
            if !asks {
                continue;
            }
            let Some(window) = self.window_now(os) else {
                continue;
            };
            let (more, inside) = match comes {
                Comes::Moved => {
                    let inside = Inside {
                        root: Some(root.to_path_buf()),
                        ..window.inside.clone()
                    };
                    let change = Change::Inside {
                        window: window.no,
                        inside: Box::new(inside.clone()),
                    };
                    (vec![change], inside)
                }
                Comes::Asked | Comes::Gone => {
                    self.say_left(os);
                    state::change_root(&now, &window, root, ms, self.fixed.closed_tabs)
                }
            };
            more.iter().for_each(|c| now.apply(c));
            changes.extend(more);
            self.restore.projects.remove(&os);
            self.restore.watches.remove(&os);
            out.push((os, inside));
            shows.push(os);
        }
        if !changes.is_empty() {
            self.restore.writer.give(changes, true);
        }
        (out, shows)
    }

    /// Window OS shows INSIDE in place of all that it has.
    pub(crate) fn fill_window(&mut self, os: u64, inside: &Inside) {
        self.restore.expect(os, inside);
        let kept = layout::layout_of(inside);
        let done = self.intent(os, |d, w| {
            d.put_layout(w, kept.as_ref())?;
            if kept.is_none() {
                d.resize(w, Region::Left, LEFT_WIDTH, Origin::User)?;
            }
            Ok(())
        });
        if let Err(r) = done {
            tracing::warn!("window {os} does not show what it had: {r}");
        }
        if matches!(inside.layout.focus, Side::Left | Side::Right) {
            self.keys_home(os);
        }
        self.agents_come(os);
    }

    /// Window OS leaves its project: one notice says which text of it is not saved, and that it is kept.
    fn say_left(&mut self, os: u64) {
        let Some(root) = self.root_at(os).map(Path::to_path_buf) else {
            return;
        };
        let files = self.unsaved_paths();
        let n = files.iter().filter(|p| p.starts_with(&root)).count();
        if n == 0 {
            return;
        }
        let name = root_name(&root);
        let of = if n == 1 {
            format!("1 file of {name} is not saved.")
        } else {
            format!("{n} files of {name} are not saved.")
        };
        let root = path_text::encode(&root);
        self.notices.post(Notice {
            source: "editor".into(),
            level: Level::Info,
            title: of,
            text: "Your text is kept.".to_owned(),
            actions: vec![Action {
                id: format!("{}{root}", crate::models::notices::OPEN_PROJECT),
                label: format!("Open {name}"),
            }],
            key: Some(DedupTag(format!("unsaved:project:{root}"))),
            ..Notice::default()
        });
    }

    /// Whether this is the first project of this run: only a start has text of the last time.
    pub(crate) fn first_project(&mut self) -> bool {
        !std::mem::replace(&mut self.restore.opened, true)
    }

    /// The last work that held a token for OF ended.
    pub(crate) fn proved(&mut self, of: Of) {
        match of {
            Of::Start => self.restore.heard(Heard::Proved),
            Of::Tab(tab) => {
                if self.restore.held.get(&tab) != Some(&true) {
                    return;
                }
                self.restore.held.remove(&tab);
                self.mark_places(true);
                if self.restore.start == Start::Held && self.restore.held.is_empty() {
                    self.restore.heard(Heard::Proved);
                }
            }
        }
    }

    /// The grammars can be loaded now: the user opens a text.
    pub(crate) fn want_grammars(&mut self) {
        if std::mem::take(&mut self.restore.no_grammars)
            && let Err(e) = self.read_grammars()
        {
            tracing::warn!("the grammars were not read: {e}");
        }
    }

    /// The user opens the file of tab TAB, which was held.
    pub(crate) fn open_held(&mut self, tab: TabId) {
        if !self.restore.is_held(tab.0) {
            return;
        }
        self.restore.held.insert(tab.0, true);
        let token = Token::new(&self.post, Of::Tab(tab.0));
        self.restore
            .reading
            .insert(tab.0, Reading { token, after: None });
        self.want_grammars();
        self.read_held(tab.0);
        self.all_dirty();
    }

    /// The user opens all files as they were: no tab is held any more. The files that show are one more try.
    pub(crate) fn open_all_held(&mut self) {
        let held: Vec<u64> = std::mem::take(&mut self.restore.held).into_keys().collect();
        self.mark_places(true);
        self.restore.heard(Heard::Released);
        let own = Token::new(&self.post, Of::Start);
        let shown: Vec<u64> = held
            .into_iter()
            .filter(|t| self.path_of_tab(TabId(*t)).is_some())
            .collect();
        for tab in &shown {
            let token = own.clone();
            let read = Reading { token, after: None };
            self.restore.reading.insert(*tab, read);
        }
        self.restore.own = Some(own);
        self.want_grammars();
        for tab in shown {
            self.read_held(tab);
        }
        self.restore.own = None;
        self.all_dirty();
    }
}

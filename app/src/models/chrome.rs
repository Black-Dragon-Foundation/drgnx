//! What the chrome's parts read: the title row, the status bar, the breadcrumb, the strip over a text and the docks'
//! headers. Each is one model object that is a view of data kept elsewhere (the project, the hub link's cell, the index's
//! cell, the notices, the tabs, the documents): nothing edits it, and [`Chrome`] is its one writer ([`Chrome::sync`], and
//! [`Chrome::sync_groups`] for the groups' breadcrumbs and strips). It runs in the same transition that changes the store
//! a field comes from (a write-through copy, [[fresh-over-cached]]): `App::opened` for the project, `App::poll_hub` for
//! the hub link and the index, the intents for the tabs. A part never reads the store twice.

use std::collections::BTreeMap;
use std::sync::Arc;

use tafl::{Engine, Formula, InstanceKey, Obj, Origin, Stage};

tafl::model! {
    /// What the title row shows.
    #[derive(Default, Debug)]
    pub struct TitleRow {
        /// The open project's name (empty: none is open).
        pub project: String,
        /// The number of the window, when there is more than one (else empty).
        pub window: String,
        /// The list of projects is open under the name.
        pub listing: bool,
        pub needs_you: u64,
        /// A debugged program is stopped: the chip that says so.
        pub paused: bool,
        pub agents: u64,
        pub maximised: bool,
        /// The palette is open: the search icon shows that its card is there.
        pub searching: bool,
    }
}

tafl::model! {
    /// What the status bar shows. A segment with no text is not shown.
    #[derive(Default, Debug)]
    pub struct StatusBar {
        /// The branch that the project is on (empty: none is known), and how many commits it is ahead of and behind the
        /// one it follows.
        pub branch: String,
        /// The start of the commit that is checked out with no branch (else empty).
        pub commit: String,
        pub ahead: u64,
        pub behind: u64,
        /// How many files of the repository have a change (Source Control's count).
        pub changes: u64,
        pub errors: u64,
        pub warnings: u64,
        pub tests: String,
        pub jobs: u64,
        /// The debug session's name and state; empty: none runs.
        pub debug: String,
        /// The cards that wait for the user's answer.
        pub cards: u64,
        /// `Languages 4 of 9` while they are installed, `7 languages wait` after a failure; empty: none goes on.
        pub languages: String,
        /// The word of the AI text: on, off and why, or how far the download is; empty: there is none.
        pub ai: String,
        pub hub: String,
        /// `ok`, `warn`, `error` or `muted`: the hub segment's tone.
        pub hub_tone: String,
        pub index: String,
        pub needs_you: u64,
        /// `2 cursors`, when there are two or more; and `, 1 outside the view`, when some are.
        pub cursors: String,
        pub outside: String,
        pub cursor: String,
        pub indent: String,
        pub encoding: String,
        pub eol: String,
        pub language: String,
        /// The file's words keep their room and are not shown: the file is still read.
        pub hold: bool,
        /// The window has no project: only the hub is shown.
        pub empty: bool,
        /// The left panel shows: the words of its button.
        pub panel: bool,
        /// The agents panel shows, also as a drawer.
        pub right_panel: bool,
        /// The name of the folder or file the window opens now (empty: it waits for nothing).
        pub opening: String,
        /// `Changed on disk`, `Branch changed` or `4 lines changed on disk`, of the file that shows or of others.
        pub changed: String,
        /// The words of `changed` are of files that do not show: a click opens them.
        pub changed_opens: bool,
        /// `Not saved`, when the file that shows is not.
        pub unsaved: String,
        /// Text that is not saved is only in memory: a crash would lose it (empty: it is kept).
        pub not_kept: String,
        /// `Waiting for the clipboard`, while a paste in the file that shows has no text yet.
        pub pasting: String,
        /// `Nothing is kept`, while the user paused the Clipboard and the history.
        pub paused: String,
        /// What the last key or command could not do (`Nothing to undo`), until the next one.
        pub said: String,
    }
}

tafl::model! {
    /// The breadcrumb of a group's active tab: its path and the symbol the caret is in.
    #[derive(Default, Debug)]
    pub struct Crumbs {
        pub path: String,
        pub name: String,
        pub symbol: String,
        /// The text of the file takes no edit.
        pub fixed: bool,
    }
}

tafl::model! {
    /// The strip over the text of a group's active tab: what happened to its file. Its buttons are the part's
    /// (`app/chrome/strip.luau`), by what is asked.
    #[derive(Default, Debug)]
    pub struct Strip {
        /// What the user can choose (`crate::strip::Ask`); empty: there is no strip.
        pub ask: String,
        /// The file's name.
        pub name: String,
        /// What is said of the file, after its name.
        pub says: String,
        /// The branch that the words end with; empty when they name none.
        pub branch: String,
        /// The second sentence.
        pub rest: String,
        /// The warning before a choice that takes the whole file; it is never cut.
        pub warns: String,
    }
}

tafl::model! {
    /// The header of a dock's card: its title and its side (`left` or `right`).
    #[derive(Default, Debug)]
    pub struct DockHeader {
        pub title: String,
        pub side: String,
    }
}

/// One view object and the formula that reads it, so a write compares with what is there.
pub struct Cell<T: tafl::Model + Clone + PartialEq + 'static> {
    obj: Obj<T>,
    read: Formula<T>,
}

impl<T: tafl::Model + Clone + PartialEq + 'static> Clone for Cell<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: tafl::Model + Clone + PartialEq + 'static> Copy for Cell<T> {}

impl<T: tafl::Model + Clone + PartialEq + 'static> Cell<T> {
    fn new(e: &mut Engine, name: &str, init: T) -> Cell<T> {
        let slab = e.slab(InstanceKey {
            doc: format!("chrome-{name}").into(),
            path: Arc::from(&[][..]),
        });
        let obj = e.write(Origin::Model, |w| w.insert(init));
        let read = e.formula(slab, Stage::Formula, move |r| obj.get(r));
        Cell { obj, read }
    }

    /// The object, for a document's argument.
    pub fn obj(&self) -> Obj<T> {
        self.obj
    }

    /// What the cell holds now.
    pub fn get(&self, e: &mut Engine) -> T {
        e.pull(self.read)
    }

    /// The one writer: the cell holds V. True when that changed it.
    fn set(&self, e: &mut Engine, v: T) -> bool {
        if e.pull(self.read) == v {
            return false;
        }
        e.write(Origin::Model, |w| self.obj.update(w, |m| *m = v));
        true
    }
}

/// A view object for each centre group, by the group's id, which no two windows share.
struct ByGroup<T: tafl::Model + Clone + PartialEq + Default + 'static> {
    name: &'static str,
    held: BTreeMap<u64, Cell<T>>,
    /// The objects of groups that are gone, for new ones.
    spare: Vec<Cell<T>>,
    /// How many objects were made: each has a slab of its own.
    made: u64,
}

impl<T: tafl::Model + Clone + PartialEq + Default + 'static> ByGroup<T> {
    fn new(name: &'static str) -> ByGroup<T> {
        ByGroup {
            name,
            held: BTreeMap::new(),
            spare: Vec::new(),
            made: 0,
        }
    }

    /// Each group of ALL has an object that holds what ALL says of it, and a group that is not in ALL has none. The
    /// objects, by group.
    fn sync(&mut self, e: &mut Engine, all: BTreeMap<u64, T>) -> BTreeMap<u64, Obj<T>> {
        let gone = |g: &u64| !all.contains_key(g);
        let gone: Vec<u64> = self.held.keys().copied().filter(gone).collect();
        for g in gone {
            self.spare.extend(self.held.remove(&g));
        }
        for (g, what) in all {
            let cell = *self.held.entry(g).or_insert_with(|| {
                self.spare.pop().unwrap_or_else(|| {
                    self.made += 1;
                    Cell::new(e, &format!("{}-{}", self.name, self.made), T::default())
                })
            });
            cell.set(e, what);
        }
        self.held.iter().map(|(g, c)| (*g, c.obj())).collect()
    }
}

/// What stands around the text of a centre group.
#[derive(Clone, Copy, PartialEq)]
pub struct GroupObjs {
    pub strip: Obj<Strip>,
    pub crumbs: Obj<Crumbs>,
}

/// The view objects of one window's own words.
#[derive(Clone, Copy)]
pub struct Own {
    pub title: Cell<TitleRow>,
    pub status: Cell<StatusBar>,
}

/// The chrome's view objects: each window has its own title row and status bar (they say what that window shows), each
/// centre group its own breadcrumb and strip; the docks' headers are the same words in every window. A handle is not
/// state: it names the objects.
pub struct Chrome {
    windows: BTreeMap<u64, Own>,
    /// The objects of closed windows, for the next ones.
    spare: Vec<Own>,
    crumbs: ByGroup<Crumbs>,
    strips: ByGroup<Strip>,
    /// How many windows' objects were made: each has a slab of its own.
    made: u64,
    left: Cell<DockHeader>,
    right: Cell<DockHeader>,
}

impl Chrome {
    pub fn new(e: &mut Engine) -> Chrome {
        let header = |side: &str| DockHeader {
            title: String::new(),
            side: side.to_owned(),
        };
        Chrome {
            windows: BTreeMap::new(),
            spare: Vec::new(),
            crumbs: ByGroup::new("crumbs"),
            strips: ByGroup::new("strip"),
            made: 0,
            left: Cell::new(e, "left", header("left")),
            right: Cell::new(e, "right", header("right")),
        }
    }

    /// Window OS's own objects, made when it has none.
    pub fn window(&mut self, e: &mut Engine, os: u64) -> Own {
        if let Some(own) = self.windows.get(&os) {
            return *own;
        }
        let own = self.spare.pop().unwrap_or_else(|| {
            self.made += 1;
            let n = self.made;
            Own {
                title: Cell::new(e, &format!("title-{n}"), TitleRow::default()),
                status: Cell::new(e, &format!("status-{n}"), StatusBar::default()),
            }
        });
        self.windows.insert(os, own);
        own
    }

    /// Window OS is gone.
    pub fn close(&mut self, os: u64) {
        if let Some(own) = self.windows.remove(&os) {
            self.spare.push(own);
        }
    }

    pub fn left(&self) -> Cell<DockHeader> {
        self.left
    }
    pub fn right(&self) -> Cell<DockHeader> {
        self.right
    }

    /// The one writer of the breadcrumbs and the strips: each group of ALL (by its id) has objects that hold what ALL says
    /// of it. The objects, by group.
    pub fn sync_groups(
        &mut self,
        e: &mut Engine,
        all: BTreeMap<u64, (Crumbs, Strip)>,
    ) -> BTreeMap<u64, GroupObjs> {
        let (mut crumbs, mut strips) = (BTreeMap::new(), BTreeMap::new());
        for (g, (c, s)) in all {
            crumbs.insert(g, c);
            strips.insert(g, s);
        }
        let strips = self.strips.sync(e, strips);
        let crumbs = self.crumbs.sync(e, crumbs);
        let both = strips.into_iter().zip(crumbs.into_values());
        both.map(|((g, strip), crumbs)| (g, GroupObjs { strip, crumbs }))
            .collect()
    }

    /// The strip of group GROUP.
    pub fn strip(&self, group: u64) -> Option<Obj<Strip>> {
        self.strips.held.get(&group).map(Cell::obj)
    }

    /// The group that the strip STRIP stands in.
    pub fn group_of(&self, strip: Obj<Strip>) -> Option<u64> {
        let mut all = self.strips.held.iter();
        all.find(|(_, c)| c.obj() == strip).map(|(g, _)| *g)
    }

    /// The group that the breadcrumb CRUMBS stands in.
    pub fn group_of_crumbs(&self, crumbs: Obj<Crumbs>) -> Option<u64> {
        let mut all = self.crumbs.held.iter();
        all.find(|(_, c)| c.obj() == crumbs).map(|(g, _)| *g)
    }

    /// The one writer: window OS's parts hold WHAT. True when any of them changed.
    pub fn sync(&mut self, e: &mut Engine, os: u64, what: Parts) -> bool {
        let own = self.window(e, os);
        let mut changed = own.title.set(e, what.title);
        changed |= own.status.set(e, what.status);
        changed |= self.left.set(e, what.left);
        changed |= self.right.set(e, what.right);
        changed
    }
}

/// What every part holds, as the writer's inputs make it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Parts {
    pub title: TitleRow,
    pub status: StatusBar,
    pub left: DockHeader,
    pub right: DockHeader,
}

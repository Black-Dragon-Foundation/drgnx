//! What the chrome's parts read: the title row, the status bar, the breadcrumb and the docks' headers. Each is one model
//! object that is a view of data kept elsewhere (the project, the hub link's cell, the index's cell, the notices, the
//! tabs): nothing edits it, and [`Chrome`] is its one writer ([`Chrome::sync`], and [`Chrome::sync_crumbs`] for the
//! groups' breadcrumbs). It runs in the same transition that changes the store a field comes from (a write-through copy,
//! [[fresh-over-cached]]): `App::opened` for the project, `App::poll_hub` for the hub link and the index, the intents
//! for the tabs. A part never reads the store twice.

use std::collections::BTreeMap;
use std::sync::Arc;

use tafl::{Engine, Formula, InstanceKey, Obj, Origin, Stage};

tafl::model! {
    /// What the title row shows.
    #[derive(Default, Debug)]
    pub struct TitleRow {
        pub project: String,
        /// The number of the window, when there is more than one (else empty).
        pub window: String,
        pub branch: String,
        pub ahead: u64,
        pub needs_you: u64,
        pub agents: u64,
        pub maximised: bool,
        /// The key that opens quick open, as the search box shows it (empty: it has none).
        pub quick_open_key: String,
    }
}

tafl::model! {
    /// What the status bar shows. A segment with no text is not shown.
    #[derive(Default, Debug)]
    pub struct StatusBar {
        pub branch: String,
        pub errors: u64,
        pub warnings: u64,
        pub tests: String,
        pub jobs: u64,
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
        /// The name of the folder or file the window opens now (empty: it waits for nothing).
        pub opening: String,
        /// `Not saved`, when the file that shows is not.
        pub unsaved: String,
        /// Text that is not saved is only in memory: a crash would lose it (empty: it is kept).
        pub not_kept: String,
        /// `Waiting for the clipboard`, while a paste in the file that shows has no text yet.
        pub pasting: String,
        /// `Nothing is kept`, while the user paused the Clipboard and the history.
        pub paused: String,
    }
}

tafl::model! {
    /// The breadcrumb of a group's active tab: its path and the symbol the caret is in.
    #[derive(Default, Debug)]
    pub struct Crumbs {
        pub path: String,
        pub name: String,
        pub symbol: String,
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

/// The view objects of one window's own words.
#[derive(Clone, Copy)]
pub struct Own {
    pub title: Cell<TitleRow>,
    pub status: Cell<StatusBar>,
}

/// The chrome's view objects: each window has its own title row and status bar (they say what that window shows), each
/// centre group its own breadcrumb (by the group's id, which no two windows share); the docks' headers are the same words
/// in every window. A handle is not state: it names the objects.
pub struct Chrome {
    windows: BTreeMap<u64, Own>,
    /// The objects of closed windows, for the next ones.
    spare: Vec<Own>,
    crumbs: BTreeMap<u64, Cell<Crumbs>>,
    /// The breadcrumbs of groups that are gone, for new ones.
    spare_crumbs: Vec<Cell<Crumbs>>,
    /// How many objects were made: each has a slab of its own.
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
            crumbs: BTreeMap::new(),
            spare_crumbs: Vec::new(),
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

    /// The one writer of the breadcrumbs: each group of ALL (by its id) has an object that holds what ALL says of it, and
    /// a group that is not in ALL has none. The objects, by group.
    pub fn sync_crumbs(
        &mut self,
        e: &mut Engine,
        all: BTreeMap<u64, Crumbs>,
    ) -> BTreeMap<u64, Obj<Crumbs>> {
        let gone: Vec<u64> = self
            .crumbs
            .keys()
            .copied()
            .filter(|g| !all.contains_key(g))
            .collect();
        for g in gone {
            self.spare_crumbs.extend(self.crumbs.remove(&g));
        }
        for (g, what) in all {
            let cell = *self.crumbs.entry(g).or_insert_with(|| {
                self.spare_crumbs.pop().unwrap_or_else(|| {
                    self.made += 1;
                    Cell::new(e, &format!("crumbs-{}", self.made), Crumbs::default())
                })
            });
            cell.set(e, what);
        }
        self.crumbs.iter().map(|(g, c)| (*g, c.obj())).collect()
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

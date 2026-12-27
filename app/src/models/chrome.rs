//! What the chrome's parts read: the title row, the status bar, the breadcrumb and the docks' headers. Each is one model
//! object that is a view of data kept elsewhere (the project, the hub link's cell, the index's cell, the notices, the
//! focused tab): nothing edits it, and [`Chrome::sync`] is its one writer. That writer runs in the same transition that
//! changes the store a field comes from (a write-through copy, [[fresh-over-cached]]): `App::opened` for the project,
//! `App::poll_hub` for the hub link and the index, the intents for the tabs. A part never reads the store twice.

use std::collections::BTreeMap;
use std::sync::Arc;

use tafl::{Engine, Formula, InstanceKey, Obj, Origin, Stage};

tafl::model! {
    /// What the title row shows.
    #[derive(Default, Debug)]
    pub struct TitleRow {
        pub project: String,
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
        pub cursor: String,
        pub indent: String,
        pub encoding: String,
        pub eol: String,
        pub language: String,
    }
}

tafl::model! {
    /// The breadcrumb of the active tab: its path and the symbol the caret is in.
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
    pub crumbs: Cell<Crumbs>,
}

/// The chrome's view objects: each window has its own title row, status bar and breadcrumb (they say what that window
/// shows); the docks' headers are the same words in every window. A handle is not state: it names the objects.
pub struct Chrome {
    windows: BTreeMap<u64, Own>,
    /// The objects of closed windows, for the next ones.
    spare: Vec<Own>,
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
                crumbs: Cell::new(e, &format!("crumbs-{n}"), Crumbs::default()),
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

    /// The one writer: window OS's parts hold WHAT. True when any of them changed.
    pub fn sync(&mut self, e: &mut Engine, os: u64, what: Parts) -> bool {
        let own = self.window(e, os);
        let mut changed = own.title.set(e, what.title);
        changed |= own.status.set(e, what.status);
        changed |= own.crumbs.set(e, what.crumbs);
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
    pub crumbs: Crumbs,
    pub left: DockHeader,
    pub right: DockHeader,
}

//! The workbench as functions over data: `smidja` keeps no state. The caller's one store (the app's `tafl` models) gives
//! a [`WorkbenchRead`]; an intent is a [`transact`] over a [`Draft`] (one call's working copy of that data), and what
//! it returns is the list of [`Change`]s the store must write, in one transaction.
//!
//! `smidja` takes no store dependency: the caller reads the data in and writes the changes out.

use std::collections::{BTreeMap, BTreeSet};

use crate::decl::{Defaults, KindTable};
use crate::model::{
    Attention, Draft, Group, GroupId, OsWindow, Refusal, SavedLayout, Tab, TabId, Version, WinId,
};
use crate::persist::Restore;

/// What the one store gives `smidja` to read: the whole data, as plain values.
pub trait WorkbenchRead {
    /// The data now.
    fn read(&self) -> Draft;
}

impl WorkbenchRead for Draft {
    fn read(&self) -> Draft {
        self.clone()
    }
}

/// The data that is not one window, one tab or one group: the order of the windows and the shared parts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rest {
    pub window_order: Vec<WinId>,
    pub attention: Attention,
    pub kinds: KindTable,
    pub defaults: Defaults,
    pub layouts: Vec<SavedLayout>,
    pub version: Version,
    pub gone_buffers: BTreeSet<String>,
    pub monitors: Vec<String>,
    pub restore: Restore,
    pub notices: Vec<String>,
    pub next_id: u64,
}

/// One change of the data an intent made: what the store writes.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// A window is new or changed.
    Window(Box<OsWindow>),
    WindowGone(WinId),
    Tab(Box<Tab>),
    TabGone(TabId),
    Group(Box<Group>),
    GroupGone(GroupId),
    /// The shared parts changed.
    Rest(Box<Rest>),
}

/// The data in its parts: what a store keeps per window, tab and group, and the rest.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Parts {
    pub rest: Rest,
    pub windows: Vec<OsWindow>,
    pub tabs: BTreeMap<TabId, Tab>,
    pub groups: BTreeMap<GroupId, Group>,
}

impl Draft {
    /// The data in its parts.
    pub fn into_parts(self) -> Parts {
        Parts {
            rest: Rest {
                window_order: self.windows.iter().map(|w| w.id).collect(),
                attention: self.attention,
                kinds: self.kinds,
                defaults: self.defaults,
                layouts: self.layouts,
                version: self.version,
                gone_buffers: self.gone_buffers,
                monitors: self.monitors,
                restore: self.restore,
                notices: self.notices,
                next_id: self.next_id,
            },
            windows: self.windows,
            tabs: self.tabs,
            groups: self.groups,
        }
    }

    /// The data from its parts (the windows in the rest's order).
    pub fn from_parts(p: Parts) -> Draft {
        let mut windows = p.windows;
        windows.sort_by_key(|w| {
            p.rest
                .window_order
                .iter()
                .position(|id| *id == w.id)
                .unwrap_or(usize::MAX)
        });
        Draft {
            windows,
            attention: p.rest.attention,
            kinds: p.rest.kinds,
            defaults: p.rest.defaults,
            layouts: p.rest.layouts,
            version: p.rest.version,
            tabs: p.tabs,
            groups: p.groups,
            gone_buffers: p.rest.gone_buffers,
            monitors: p.rest.monitors,
            restore: p.rest.restore,
            notices: p.rest.notices,
            next_id: p.rest.next_id,
        }
    }
}

/// The changes that take BEFORE to AFTER: an entity that differs, came or went, and the rest when it differs.
pub fn changes(before: &Parts, after: &Parts) -> Vec<Change> {
    let mut out = Vec::new();
    for w in &after.windows {
        if before.windows.iter().find(|b| b.id == w.id) != Some(w) {
            out.push(Change::Window(Box::new(w.clone())));
        }
    }
    for w in &before.windows {
        if !after.windows.iter().any(|a| a.id == w.id) {
            out.push(Change::WindowGone(w.id));
        }
    }
    for (id, t) in &after.tabs {
        if before.tabs.get(id) != Some(t) {
            out.push(Change::Tab(Box::new(t.clone())));
        }
    }
    for id in before.tabs.keys() {
        if !after.tabs.contains_key(id) {
            out.push(Change::TabGone(*id));
        }
    }
    for (id, g) in &after.groups {
        if before.groups.get(id) != Some(g) {
            out.push(Change::Group(Box::new(g.clone())));
        }
    }
    for id in before.groups.keys() {
        if !after.groups.contains_key(id) {
            out.push(Change::GroupGone(*id));
        }
    }
    if before.rest != after.rest {
        out.push(Change::Rest(Box::new(after.rest.clone())));
    }
    out
}

/// One intent: F runs on a working copy of what READ gives, and the changes it made come back with its answer. A
/// refusal changes nothing: the copy is dropped. One call is one transaction for the caller's store.
pub fn transact<R>(
    read: &impl WorkbenchRead,
    f: impl FnOnce(&mut Draft) -> Result<R, Refusal>,
) -> Result<(R, Vec<Change>), Refusal> {
    let before = read.read();
    let mut work = before.clone();
    let answer = f(&mut work)?;
    Ok((answer, changes(&before.into_parts(), &work.into_parts())))
}

/// The data after CHANGES (what a store that applies them holds): the inverse of [`changes`].
pub fn apply(mut data: Parts, changes: &[Change]) -> Parts {
    for c in changes {
        match c {
            Change::Window(w) => match data.windows.iter_mut().find(|x| x.id == w.id) {
                Some(x) => *x = (**w).clone(),
                None => data.windows.push((**w).clone()),
            },
            Change::WindowGone(id) => data.windows.retain(|w| w.id != *id),
            Change::Tab(t) => {
                data.tabs.insert(t.id, (**t).clone());
            }
            Change::TabGone(id) => {
                data.tabs.remove(id);
            }
            Change::Group(g) => {
                data.groups.insert(g.id, (**g).clone());
            }
            Change::GroupGone(id) => {
                data.groups.remove(id);
            }
            Change::Rest(r) => data.rest = (**r).clone(),
        }
    }
    data
}

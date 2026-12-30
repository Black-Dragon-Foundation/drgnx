//! A window's arrangement for a later run, and for the project that the window shows again.
//!
//! [`Draft::keep_layout`] gives it and [`Draft::put_layout`] makes a window so. A tab has its id in it, and has it again
//! when it comes back, so what the caller keeps for an id stays right.

use std::collections::BTreeMap;

use crate::layout::{LayoutSnapshot, SnapNode, SnapTab};
use crate::model::{Draft, Focus, Refusal, Region, TabId, Version, WinId, refuse};

/// What of a window comes back. Overlays, the selection, marks and layout undo are of one run.
#[derive(Clone, Debug, PartialEq)]
pub struct KeptLayout {
    pub arrangement: LayoutSnapshot,
    pub bottom_tabs: Vec<SnapTab>,
    pub bottom_active: Option<usize>,
    /// The closed tabs, oldest first.
    pub closed: Vec<SnapTab>,
    /// What each panel of the right shows, by the panel's name.
    pub right_keys: BTreeMap<String, String>,
    /// The part that has the focus: `Left`, `Center`, `Right` or `Bottom`.
    pub focus: Region,
    /// The preset or saved layout that was applied last.
    pub name: Option<String>,
}

impl KeptLayout {
    /// Its open tabs: those of the groups in reading order, then those of the bottom panel.
    pub fn tabs(&self) -> Vec<&SnapTab> {
        fn walk<'a>(n: &'a SnapNode, out: &mut Vec<&'a SnapTab>) {
            match n {
                SnapNode::Split { children, .. } => children.iter().for_each(|c| walk(c, out)),
                SnapNode::Leaf(g) => out.extend(&g.tabs),
            }
        }
        let mut out = Vec::new();
        walk(&self.arrangement.tree, &mut out);
        out.extend(&self.bottom_tabs);
        out
    }
}

/// Whether a tree can be made: each split has two parts or more, and a weight for each.
fn sound(n: &SnapNode) -> bool {
    match n {
        SnapNode::Leaf(_) => true,
        SnapNode::Split {
            children, weights, ..
        } => {
            children.len() > 1
                && children.len() == weights.len()
                && weights.iter().all(|w| w.is_finite() && *w > 0.0)
                && children.iter().all(sound)
        }
    }
}

impl Draft {
    /// The arrangement of window W; none: no such window.
    pub fn keep_layout(&self, w: WinId) -> Option<KeptLayout> {
        let wi = self.wi(w).ok()?;
        let win = &self.windows[wi];
        let bottom = &win.bottom;
        Some(KeptLayout {
            arrangement: self.take_layout(wi),
            bottom_tabs: bottom.tabs.iter().map(|t| self.snap_tab(*t)).collect(),
            bottom_active: bottom
                .active
                .and_then(|a| bottom.tabs.iter().position(|t| *t == a)),
            closed: win.closed_tabs.clone(),
            right_keys: win.right.keys.clone(),
            focus: match win.focus.base() {
                Focus::Left => Region::Left,
                Focus::Right => Region::Right,
                Focus::Bottom => Region::Bottom,
                Focus::Center(_) | Focus::Overlay(..) => Region::Center,
            },
            name: win.layout_name.clone(),
        })
    }

    /// Window W shows KEPT in place of all that it has: its tabs go, and nothing is closed for Reopen Closed Tab. With no
    /// KEPT it is as a new window. Panels and places that are not declared any more become the first ones.
    pub fn put_layout(&mut self, w: WinId, kept: Option<&KeptLayout>) -> Result<Version, Refusal> {
        let wi = self.wi(w)?;
        if kept.is_some_and(|k| !sound(&k.arrangement.tree)) {
            return refuse("the layout has a split that cannot be made");
        }
        self.empty_window(wi);
        let Some(kept) = kept else {
            return Ok(self.bump());
        };
        // before the tabs: one that comes back takes its id out of here
        self.windows[wi].closed_tabs = kept.closed.clone();
        self.apply_layout(wi, &kept.arrangement);
        for (i, t) in kept.bottom_tabs.iter().enumerate() {
            let id = self.tab_again(t);
            let bottom = &mut self.windows[wi].bottom;
            bottom.tabs.push(id);
            if kept.bottom_active == Some(i) {
                bottom.active = Some(id);
            }
        }
        let last = kept.closed.iter().map(|t| t.id.0).max();
        self.ids_after(last.unwrap_or(0));
        let (panel, place) = (self.kinds.first_panel(), self.kinds.default_place());
        let known_panel = self.kinds.panel(&kept.arrangement.right_tab).is_some();
        let left = kept.arrangement.left_place.as_deref();
        let known_place = left.is_some_and(|p| self.kinds.place(p).is_some());
        let win = &mut self.windows[wi];
        if !known_panel {
            win.right.tab = panel;
        }
        if !known_place {
            win.left.place = place;
        }
        win.right.keys = kept.right_keys.clone();
        win.layout_name = kept.name.clone();
        let active = win.center.active_group;
        self.set_base_focus(
            wi,
            match kept.focus {
                Region::Left => Focus::Left,
                Region::Right => Focus::Right,
                Region::Bottom => Focus::Bottom,
                Region::Center | Region::Rail => Focus::Center(active),
            },
        );
        self.refold(wi);
        self.fix_focus(wi);
        Ok(self.bump())
    }

    /// Window W has no tab for Reopen Closed Tab any more.
    pub fn forget_closed(&mut self, w: WinId) -> Result<Version, Refusal> {
        let wi = self.wi(w)?;
        self.windows[wi].closed_tabs.clear();
        Ok(self.bump())
    }

    /// Take the tabs and all that is of them out of window WI: it is as a new one, of the same size.
    fn empty_window(&mut self, wi: usize) {
        let mut tabs: Vec<TabId> = self.center_tabs(wi);
        tabs.extend(&self.windows[wi].bottom.tabs);
        for t in tabs {
            self.tabs.remove(&t);
        }
        for g in self.windows[wi].center.tree.leaves() {
            self.groups.remove(&g);
        }
        let old = self.windows.remove(wi);
        let (id, project, generation) = (old.id, old.project, old.selection_gen);
        self.window_again(id, &old.monitor, old.size, old.scale, old.tty);
        if let Some(mut new) = self.windows.pop() {
            new.edges = old.edges;
            new.project = project;
            new.selection_gen = generation;
            new.toasts = old.toasts;
            self.windows.insert(wi, new);
        }
    }
}

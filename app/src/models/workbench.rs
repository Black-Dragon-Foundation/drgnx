//! The workbench as `tafl` models: the one store of its windows, groups and tabs (docs/develop/workbench.md).
//!
//! `smidja` holds no state: it works on a [`smidja::Draft`], one call's working copy. [`Models::snapshot`] reads the
//! models into a [`Snap`] (a formula, so a read of an unchanged store is a cache hit by the engine's own versions),
//! [`App`](crate::frame::App) runs an intent on it with [`smidja::transact`], and [`Models::write`] writes the changes
//! the intent made back in one write transaction. That is the one writer; nothing else changes these models.
//!
//! A model holds each datum once: a field a document reads is a plain field (`Tab.title`, `Window.left_visible`), and
//! the rest of the data is kept whole in a [`Keep`] field. The tab strip's membership is the group's `tabs` list.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use smidja::model::{Bottom, Center, Left, Parked, Right, SavedLayout};
use smidja::{
    Attention, Change, Draft, Focus, Fold, GroupId, LayoutSnapshot, Node, OsWindow, Overlay, Parts,
    PlaceState, Ref, Rest, Selection, SnapTab, TabId, TempLayout, WinId, WinSize, WindowEdge,
    WorkbenchRead,
};
use tafl::{Engine, Formula, InstanceKey, List, Obj, Origin, Rd, Stage};

use super::{Keep, order};

tafl::model! {
    /// One tab, as a tab strip reads it.
    pub struct Tab {
        pub id: u64,
        pub kind: String,
        pub r: Keep<Ref>,
        pub preview: bool,
        pub title: String,
        pub icon: String,
        pub marks: Keep<Vec<String>>,
        /// The tab's file was deleted while it showed (read from `marks`, for the tab strip).
        pub gone: bool,
        pub dirty: bool,
        pub changed: bool,
        pub placeholder: bool,
        pub unavailable: bool,
    }
}

tafl::model! {
    /// A center group: its tabs in order (the strip's tabs), its active and preview tab.
    pub struct Group {
        pub id: u64,
        pub tabs: List<Tab>,
        pub active: Option<u64>,
        pub preview: Option<u64>,
        pub mru: Keep<Vec<TabId>>,
        pub temp: Keep<Option<TempLayout>>,
        /// The group its window was worked in last, when the window has two groups or more ([`Models::write`] derives it
        /// from the window's `active_group`): its current tab has a line.
        pub marked: bool,
    }
}

tafl::model! {
    /// One OS window: its regions, its tree of groups, its focus, selection and overlays.
    pub struct Window {
        pub id: u64,
        pub monitor: String,
        pub size: Keep<WinSize>,
        pub scale: f32,
        pub tty: bool,
        pub edges: Keep<Vec<(WindowEdge, smidja::Rect)>>,
        pub chrome_hidden: bool,
        pub left_place: Option<String>,
        pub left_visible: bool,
        pub left_width: u32,
        pub tree: Keep<Node>,
        pub active_group: u64,
        pub full_size: Option<u64>,
        pub right_tab: String,
        pub right_visible: bool,
        pub right_width: u32,
        pub pin: Keep<Option<Selection>>,
        pub right_keys: Keep<BTreeMap<String, String>>,
        pub right_changed: Keep<Vec<String>>,
        pub bottom_tabs: Keep<Vec<TabId>>,
        pub bottom_active: Option<u64>,
        pub bottom_visible: bool,
        pub bottom_height: u32,
        pub fold: Keep<Fold>,
        pub selection: Keep<Option<Selection>>,
        pub selection_gen: u64,
        pub focus: Keep<Focus>,
        pub focus_visible: bool,
        pub overlays: Keep<Vec<Overlay>>,
        pub toasts: Keep<Vec<Overlay>>,
        pub layout_undo: Keep<Vec<LayoutSnapshot>>,
        pub closed_tabs: Keep<Vec<SnapTab>>,
        pub place_state: Keep<BTreeMap<String, PlaceState>>,
        pub program_marks: Keep<Vec<Ref>>,
        pub output_counts: Keep<BTreeMap<String, u64>>,
        pub project: Option<String>,
        pub layout_name: Option<String>,
        pub parked: Keep<Option<Parked>>,
    }
}

tafl::model! {
    /// The workbench: its windows, groups and tabs, and what is shared by them.
    pub struct Workbench {
        pub windows: List<Window>,
        pub groups: List<Group>,
        pub tabs: List<Tab>,
        pub attention_count: u64,
        pub attention_by_kind: Keep<Vec<(String, u64)>>,
        pub kinds: Keep<smidja::KindTable>,
        pub defaults: Keep<smidja::Defaults>,
        pub layouts: Keep<Vec<SavedLayout>>,
        pub version: u64,
        pub gone_buffers: Keep<std::collections::BTreeSet<String>>,
        pub monitors: Keep<Vec<String>>,
        pub restore: Keep<smidja::persist::Restore>,
        pub notices: Keep<Vec<String>>,
        pub next_id: u64,
    }
}

fn tab_model(t: &smidja::Tab) -> Tab {
    Tab {
        id: t.id.0,
        kind: t.kind.clone(),
        r: Keep(t.r.clone()),
        preview: t.preview,
        title: t.title.clone(),
        icon: t.icon.clone(),
        marks: Keep(t.marks.clone()),
        gone: t.marks.iter().any(|m| m == crate::pane::GONE),
        dirty: t.dirty,
        changed: t.changed,
        placeholder: t.placeholder,
        unavailable: t.unavailable,
    }
}

fn tab_data(m: &Tab) -> smidja::Tab {
    smidja::Tab {
        id: TabId(m.id),
        kind: m.kind.clone(),
        r: m.r.0.clone(),
        preview: m.preview,
        title: m.title.clone(),
        icon: m.icon.clone(),
        marks: m.marks.0.clone(),
        dirty: m.dirty,
        changed: m.changed,
        placeholder: m.placeholder,
        unavailable: m.unavailable,
    }
}

/// The groups of WINDOWS that carry the sign of the group worked in last: each window's `active_group`, when the
/// window has two groups or more.
fn marked_groups<'a>(windows: impl Iterator<Item = &'a OsWindow>) -> BTreeSet<u64> {
    windows
        .filter(|w| w.center.tree.leaves().len() > 1)
        .map(|w| w.center.active_group.0)
        .collect()
}

/// A group's scalars as the model has them (its `tabs` list is the caller's).
fn group_model(g: &smidja::Group, tabs: List<Tab>, marked: bool) -> Group {
    Group {
        marked,
        id: g.id.0,
        tabs,
        active: g.active.map(|t| t.0),
        preview: g.preview.map(|t| t.0),
        mru: Keep(g.mru.clone()),
        temp: Keep(g.temp.clone()),
    }
}

fn window_model(w: &OsWindow) -> Window {
    Window {
        id: w.id.0,
        monitor: w.monitor.clone(),
        size: Keep(w.size),
        scale: w.scale,
        tty: w.tty,
        edges: Keep(w.edges.clone()),
        chrome_hidden: w.chrome_hidden,
        left_place: w.left.place.clone(),
        left_visible: w.left.visible,
        left_width: w.left.width,
        tree: Keep(w.center.tree.clone()),
        active_group: w.center.active_group.0,
        full_size: w.center.full_size.map(|g| g.0),
        right_tab: w.right.tab.clone(),
        right_visible: w.right.visible,
        right_width: w.right.width,
        pin: Keep(w.right.pin.clone()),
        right_keys: Keep(w.right.keys.clone()),
        right_changed: Keep(w.right.changed.clone()),
        bottom_tabs: Keep(w.bottom.tabs.clone()),
        bottom_active: w.bottom.active.map(|t| t.0),
        bottom_visible: w.bottom.visible,
        bottom_height: w.bottom.height,
        fold: Keep(w.fold),
        selection: Keep(w.selection.clone()),
        selection_gen: w.selection_gen,
        focus: Keep(w.focus.clone()),
        focus_visible: w.focus_visible,
        overlays: Keep(w.overlays.clone()),
        toasts: Keep(w.toasts.clone()),
        layout_undo: Keep(w.layout_undo.clone()),
        closed_tabs: Keep(w.closed_tabs.clone()),
        place_state: Keep(w.place_state.clone()),
        program_marks: Keep(w.program_marks.clone()),
        output_counts: Keep(w.output_counts.clone()),
        project: w.project.clone(),
        layout_name: w.layout_name.clone(),
        parked: Keep(w.parked.clone()),
    }
}

fn window_data(m: &Window) -> OsWindow {
    OsWindow {
        id: WinId(m.id),
        monitor: m.monitor.clone(),
        size: m.size.0,
        scale: m.scale,
        tty: m.tty,
        edges: m.edges.0.clone(),
        chrome_hidden: m.chrome_hidden,
        left: Left {
            place: m.left_place.clone(),
            visible: m.left_visible,
            width: m.left_width,
        },
        center: Center {
            tree: m.tree.0.clone(),
            active_group: GroupId(m.active_group),
            full_size: m.full_size.map(GroupId),
        },
        right: Right {
            tab: m.right_tab.clone(),
            visible: m.right_visible,
            width: m.right_width,
            pin: m.pin.0.clone(),
            keys: m.right_keys.0.clone(),
            changed: m.right_changed.0.clone(),
        },
        bottom: Bottom {
            tabs: m.bottom_tabs.0.clone(),
            active: m.bottom_active.map(TabId),
            visible: m.bottom_visible,
            height: m.bottom_height,
        },
        fold: m.fold.0,
        selection: m.selection.0.clone(),
        selection_gen: m.selection_gen,
        focus: m.focus.0.clone(),
        focus_visible: m.focus_visible,
        overlays: m.overlays.0.clone(),
        toasts: m.toasts.0.clone(),
        layout_undo: m.layout_undo.0.clone(),
        closed_tabs: m.closed_tabs.0.clone(),
        place_state: m.place_state.0.clone(),
        program_marks: m.program_marks.0.clone(),
        output_counts: m.output_counts.0.clone(),
        project: m.project.clone(),
        layout_name: m.layout_name.clone(),
        parked: m.parked.0.clone(),
    }
}

/// The root's scalars from REST (the lists are the caller's).
fn patch_root(m: &mut Workbench, r: &Rest) {
    m.attention_count = r.attention.count;
    m.attention_by_kind = Keep(r.attention.by_kind.clone());
    m.kinds = Keep(r.kinds.clone());
    m.defaults = Keep(r.defaults.clone());
    m.layouts = Keep(r.layouts.clone());
    m.version = r.version.0;
    m.gone_buffers = Keep(r.gone_buffers.clone());
    m.monitors = Keep(r.monitors.clone());
    m.restore = Keep(r.restore.clone());
    m.notices = Keep(r.notices.clone());
    m.next_id = r.next_id;
}

/// One group as a read of the models has it: its object, its tab list and the tabs in it, in order.
#[derive(Clone, PartialEq)]
struct GroupRef {
    id: u64,
    obj: Obj<Group>,
    list: List<Tab>,
    members: Vec<(u64, Obj<Tab>)>,
}

/// What a read of the models gives: the data, and each entity's object (for the writer).
#[derive(Clone, PartialEq)]
pub struct Snap {
    parts: Parts,
    windows: Vec<(u64, Obj<Window>)>,
    tabs: Vec<(u64, Obj<Tab>)>,
    groups: Vec<GroupRef>,
}

impl Snap {
    /// The id of the tab that object O is (none: no such tab in the models).
    pub fn tab_id(&self, o: Obj<Tab>) -> Option<u64> {
        self.tabs.iter().find(|(_, x)| *x == o).map(|(id, _)| *id)
    }

    /// The id of the group that object O is (none: no such group in the models).
    pub fn group_id(&self, o: Obj<Group>) -> Option<u64> {
        self.groups.iter().find(|g| g.obj == o).map(|g| g.id)
    }

    /// The data, by its parts.
    pub fn parts(&self) -> &Parts {
        &self.parts
    }
}

impl WorkbenchRead for Snap {
    fn read(&self) -> Draft {
        Draft::from_parts(self.parts.clone())
    }
}

/// The items of L with their objects, read in a formula.
fn items<T: tafl::Model>(r: &Rd, l: List<T>) -> Vec<(Obj<T>, T)> {
    let n = l.len(r);
    l.window(r, 0..n)
        .iter()
        .map(|o| (o, o.get(r)))
        .collect::<Vec<_>>()
}

fn snapshot(r: &Rd, root: Obj<Workbench>) -> Snap {
    let wb = root.get(r);
    let mut parts = Parts::default();
    let mut windows = Vec::new();
    for (o, m) in items(r, wb.windows) {
        parts.rest.window_order.push(WinId(m.id));
        parts.windows.push(window_data(&m));
        windows.push((m.id, o));
    }
    let mut tabs = Vec::new();
    for (o, m) in items(r, wb.tabs) {
        parts.tabs.insert(TabId(m.id), tab_data(&m));
        tabs.push((m.id, o));
    }
    let mut groups = Vec::new();
    for (o, m) in items(r, wb.groups) {
        let members: Vec<(u64, Obj<Tab>)> = items(r, m.tabs)
            .into_iter()
            .map(|(t, tm)| (tm.id, t))
            .collect();
        parts.groups.insert(
            GroupId(m.id),
            smidja::Group {
                id: GroupId(m.id),
                tabs: members.iter().map(|(id, _)| TabId(*id)).collect(),
                active: m.active.map(TabId),
                preview: m.preview.map(TabId),
                mru: m.mru.0.clone(),
                temp: m.temp.0.clone(),
            },
        );
        groups.push(GroupRef {
            id: m.id,
            obj: o,
            list: m.tabs,
            members,
        });
    }
    let window_order = std::mem::take(&mut parts.rest.window_order);
    parts.rest = Rest {
        window_order,
        attention: Attention {
            count: wb.attention_count,
            by_kind: wb.attention_by_kind.0.clone(),
        },
        kinds: wb.kinds.0.clone(),
        defaults: wb.defaults.0.clone(),
        layouts: wb.layouts.0.clone(),
        version: smidja::Version(wb.version),
        gone_buffers: wb.gone_buffers.0.clone(),
        monitors: wb.monitors.0.clone(),
        restore: wb.restore.0.clone(),
        notices: wb.notices.0.clone(),
        next_id: wb.next_id,
    };
    Snap {
        parts,
        windows,
        tabs,
        groups,
    }
}

/// The handles of the workbench's models. A handle is not state: it names the root object, its lists and the read
/// formula.
#[derive(Clone, Copy)]
pub struct Models {
    root: Obj<Workbench>,
    windows: List<Window>,
    groups: List<Group>,
    tabs: List<Tab>,
    read: Formula<Snap>,
}

impl Models {
    /// The models of an empty workbench.
    pub fn new(e: &mut Engine) -> Models {
        let slab = e.slab(InstanceKey {
            doc: "workbench".into(),
            path: Arc::from(&[][..]),
        });
        let (windows, groups, tabs) = (e.list(), e.list(), e.list());
        let root = e.write(Origin::Model, |w| {
            let mut m = Workbench {
                windows,
                groups,
                tabs,
                attention_count: 0,
                attention_by_kind: Keep(Vec::new()),
                kinds: Keep(Default::default()),
                defaults: Keep(Default::default()),
                layouts: Keep(Vec::new()),
                version: 0,
                gone_buffers: Keep(Default::default()),
                monitors: Keep(Vec::new()),
                restore: Keep(Default::default()),
                notices: Keep(Vec::new()),
                next_id: 0,
            };
            patch_root(&mut m, &Rest::default());
            w.insert(m)
        });
        let read = e.formula(slab, Stage::Formula, move |r| snapshot(r, root));
        Models {
            root,
            windows,
            groups,
            tabs,
            read,
        }
    }

    /// The root object, for a document's argument.
    pub fn root(&self) -> Obj<Workbench> {
        self.root
    }

    /// The models now, as one read.
    pub fn snapshot(&self, e: &mut Engine) -> Snap {
        e.pull(self.read)
    }

    /// The group GROUP's object, when it is in the models.
    pub fn group(&self, e: &mut Engine, group: GroupId) -> Option<Obj<Group>> {
        self.snapshot(e)
            .groups
            .iter()
            .find(|g| g.id == group.0)
            .map(|g| g.obj)
    }

    /// The window WINDOW's object, when it is in the models.
    pub fn window(&self, e: &mut Engine, window: WinId) -> Option<Obj<Window>> {
        self.snapshot(e)
            .windows
            .iter()
            .find(|(id, _)| *id == window.0)
            .map(|(_, o)| *o)
    }

    /// The one writer: CHANGES (what an intent made over SNAP) in one write transaction.
    pub fn write(&self, e: &mut Engine, snap: &Snap, changes: &[Change]) {
        // a new group's tab list is made before the transaction: the engine makes a list, a write does not
        let mut lists: BTreeMap<u64, List<Tab>> = BTreeMap::new();
        for c in changes {
            if let Change::Group(g) = c
                && !snap.groups.iter().any(|x| x.id == g.id.0)
            {
                lists.insert(g.id.0, e.list::<Tab>());
            }
        }
        let before = marked_groups(snap.parts.windows.iter());
        let mut windows: BTreeMap<u64, &OsWindow> =
            snap.parts.windows.iter().map(|w| (w.id.0, w)).collect();
        for c in changes {
            if let Change::Window(win) = c {
                windows.insert(win.id.0, win);
            }
        }
        let marked = marked_groups(windows.into_values());
        let this = *self;
        e.write(Origin::Model, |w| {
            // tabs: their fields, then the root's list
            let mut tabs = snap.tabs.clone();
            for c in changes {
                if let Change::Tab(t) = c {
                    let m = tab_model(t);
                    match tabs.iter().find(|(id, _)| *id == t.id.0) {
                        Some((_, o)) => o.update(w, |x| *x = m),
                        None => tabs.push((t.id.0, w.insert(m))),
                    }
                }
            }
            // groups: their fields and their tab lists (the strip's tabs, in order)
            let mut groups: Vec<(u64, Obj<Group>)> =
                snap.groups.iter().map(|g| (g.id, g.obj)).collect();
            for c in changes {
                if let Change::Group(g) = c {
                    let want: Vec<(u64, Obj<Tab>)> = g
                        .tabs
                        .iter()
                        .filter_map(|t| tabs.iter().find(|(id, _)| *id == t.0).copied())
                        .collect();
                    match snap.groups.iter().find(|x| x.id == g.id.0) {
                        Some(have) => {
                            order(w, have.list, &have.members, &want);
                            let m = group_model(g, have.list, marked.contains(&g.id.0));
                            have.obj.update(w, |x| *x = m);
                        }
                        None => {
                            let list = lists[&g.id.0];
                            order(w, list, &[], &want);
                            let m = group_model(g, list, marked.contains(&g.id.0));
                            groups.push((g.id.0, w.insert(m)));
                        }
                    }
                }
            }
            // the sign of the group worked in last: of a group whose window changed it, and of no other
            for (id, o) in &groups {
                let written = changes
                    .iter()
                    .any(|c| matches!(c, Change::Group(g) if g.id.0 == *id));
                let now = marked.contains(id);
                if !written && now != before.contains(id) {
                    o.update(w, |x| x.marked = now);
                }
            }
            // windows: their fields; a new one is an object not yet in the list
            let mut windows = snap.windows.clone();
            for c in changes {
                if let Change::Window(win) = c {
                    let m = window_model(win);
                    match windows.iter().find(|(id, _)| *id == win.id.0) {
                        Some((_, o)) => o.update(w, |x| *x = m),
                        None => windows.push((win.id.0, w.insert(m))),
                    }
                }
            }
            // what is gone leaves the lists; the windows keep the order the intent made
            let is_gone = |id: u64, pick: fn(&Change) -> Option<u64>| {
                changes.iter().any(|c| pick(c) == Some(id))
            };
            tabs.retain(|(id, _)| {
                !is_gone(*id, |c| match c {
                    Change::TabGone(t) => Some(t.0),
                    _ => None,
                })
            });
            groups.retain(|(id, _)| {
                !is_gone(*id, |c| match c {
                    Change::GroupGone(g) => Some(g.0),
                    _ => None,
                })
            });
            windows.retain(|(id, _)| {
                !is_gone(*id, |c| match c {
                    Change::WindowGone(x) => Some(x.0),
                    _ => None,
                })
            });
            let order_of: Vec<u64> = changes
                .iter()
                .find_map(|c| match c {
                    Change::Rest(r) => Some(r.window_order.iter().map(|x| x.0).collect()),
                    _ => None,
                })
                .unwrap_or_else(|| windows.iter().map(|(id, _)| *id).collect());
            let want_windows: Vec<(u64, Obj<Window>)> = order_of
                .iter()
                .filter_map(|id| windows.iter().find(|(x, _)| x == id).copied())
                .collect();
            order(w, this.tabs, &snap.tabs, &tabs);
            let have_groups: Vec<(u64, Obj<Group>)> =
                snap.groups.iter().map(|g| (g.id, g.obj)).collect();
            order(w, this.groups, &have_groups, &groups);
            order(w, this.windows, &snap.windows, &want_windows);
            for c in changes {
                if let Change::Rest(rest) = c {
                    this.root.update(w, |m| patch_root(m, rest));
                }
            }
        });
    }
}

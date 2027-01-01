//! What a window document reads of its window: which regions show, how wide they are, and the centre's tree of groups.
//! It is a view of the workbench models ([`super::workbench`], the one store), never a source: [`Views::sync`] is its one
//! writer, and `App` calls it in the same step that changes the workbench (a write-through copy, [[fresh-over-cached]]).
//! A document that needs a collection reads it with `ui.field` at build time, so a change of the tree is a new tree of
//! [`Slot`] objects (the document builds again), and a change of a width is a new `ui.switch` key.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use smidja::{Draft, Focus, GroupId, Node, SideFold, WinId};
use tafl::{Engine, Formula, InstanceKey, List, Obj, Origin, SlabId, Stage};

use super::chrome::{Crumbs, DockHeader, GroupObjs, StatusBar, Strip, TitleRow};
use super::workbench::{Group, Models};
use crate::start::Start;

tafl::model! {
    /// One part of the centre: a group (its `group` is set) or a split of `kids` along `axis` (`row` or `column`).
    /// `weight` is the part's share of its split (the tree's weight, times 1000).
    pub struct Slot {
        /// What the focused tile says of a mode: resize, or full size ([`crate::tiles`]); empty: nothing.
        pub mark: String,
        /// The part of the tile that a held tab would take: `into`, `left`, `right`, `up`, `down`; empty: none.
        pub drop: String,
        /// The group worked in last, of two or more: an empty tile says so with the line that a tab has.
        pub active: bool,
        pub axis: String,
        pub weight: u64,
        pub focused: bool,
        pub group: Option<Obj<Group>>,
        /// The group's own strip and breadcrumb ([`super::chrome::Chrome::sync_groups`] writes them); none for a split.
        pub strip: Option<Obj<Strip>>,
        pub crumbs: Option<Obj<Crumbs>>,
        pub kids: List<Slot>,
    }
}

tafl::model! {
    /// What the `window` document reads for one OS window.
    pub struct WindowView {
        pub title: Obj<TitleRow>,
        pub status: Obj<StatusBar>,
        /// The start page's model, for the `welcome` document the centre shows while the window has no project.
        pub start: Obj<Start>,
        pub left_header: Obj<DockHeader>,
        pub right_header: Obj<DockHeader>,
        /// The window has no project: its centre is the start page, not the groups.
        pub welcome: bool,
        /// No project is open, with or without a tab: the docks of a project have no card.
        pub bare: bool,
        /// The start page's recent row whose project the window opens now (its place from 1; 0: none).
        pub opening_row: u64,
        /// What the window opens now that is no recent row, for the start page's "Open folder…" (empty: nothing).
        pub opening: String,
        /// The recent row whose wait ended with the page still there (its place from 1; 0: none): the row that takes its
        /// place takes the focus back.
        pub back_row: u64,
        /// The same for "Open folder…".
        pub back_folder: bool,
        pub left: bool,
        pub left_width: u64,
        pub left_focus: bool,
        /// The document the left dock shows: the view of the active left place (its declared `view`), or empty for none.
        pub left_view: String,
        /// Counts the times the left view's objects were made again: the dock builds its view again when it moves.
        pub left_gen: u64,
        pub right: bool,
        /// The right region is folded to a strip.
        pub right_folded: bool,
        pub right_width: u64,
        pub right_focus: bool,
        /// The document the right dock shows, or empty for none: the folded dock has one of its own.
        pub right_view: String,
        pub bottom: bool,
        pub bottom_height: u64,
        pub center: Obj<Slot>,
        /// Counts the trees written: the document builds the centre again when it moves.
        pub tree_gen: u64,
    }
}

/// The centre's tree as the document needs it.
#[derive(Clone, Debug, PartialEq)]
pub enum SlotSpec {
    Group {
        id: u64,
        focused: bool,
        /// What the tile says of a mode ([`SlotSpec::mark_focused`]).
        mark: String,
        drop: &'static str,
        active: bool,
    },
    Split {
        axis: &'static str,
        kids: Vec<(u64, SlotSpec)>,
    },
}

/// The window's regions and centre, as a plain value (what [`Views::sync`] writes).
#[derive(Clone, Debug, PartialEq)]
pub struct ViewSpec {
    pub left: bool,
    pub left_width: u64,
    pub left_focus: bool,
    pub left_view: String,
    /// [`Views::left_gen`] (set by the caller of [`Views::sync`]; the draft does not hold it).
    pub left_gen: u64,
    /// The window has no project (set by the caller of [`Views::sync`]; the draft does not hold it).
    pub welcome: bool,
    /// No project is open (set by the caller of [`Views::sync`]; the draft does not hold it).
    pub bare: bool,
    /// The folder of the recent row that the window opens now (none: none, or what is no row), and the start page's
    /// recent folders in their order: the places in [`WindowView`] come from these (set by the caller of
    /// [`Views::sync`]).
    pub opening_root: Option<PathBuf>,
    pub recent: Vec<PathBuf>,
    /// [`WindowView::opening`] (set by the caller of [`Views::sync`]).
    pub opening: String,
    pub right: bool,
    pub right_folded: bool,
    pub right_width: u64,
    pub right_focus: bool,
    /// [`WindowView::right_view`] (set by the caller of [`Views::sync`]).
    pub right_view: String,
    /// The folded right side lies open over the centre.
    pub right_over: bool,
    /// The left panel lies over the centre (a narrow window).
    pub left_over: bool,
    pub bottom: bool,
    pub bottom_height: u64,
    pub tree: SlotSpec,
}

fn spec_node(n: &Node, focus: &Focus) -> SlotSpec {
    match n {
        Node::Leaf(g) => SlotSpec::Group {
            id: g.0,
            focused: *focus.base() == Focus::Center(*g),
            mark: String::new(),
            drop: "",
            active: false,
        },
        Node::Split {
            axis,
            children,
            weights,
        } => SlotSpec::Split {
            axis: match axis {
                smidja::Axis::Row => "row",
                smidja::Axis::Column => "column",
            },
            kids: children
                .iter()
                .zip(weights)
                .map(|(c, w)| ((*w * 1000.0).round().max(1.0) as u64, spec_node(c, focus)))
                .collect(),
        },
    }
}

impl SlotSpec {
    /// A held tab would take the PART of the group with id GROUP, which says MARK there.
    pub(crate) fn mark_group(&mut self, group: u64, mark: &str, part: &'static str) {
        match self {
            SlotSpec::Group {
                id, mark: to, drop, ..
            } if *id == group => {
                mark.clone_into(to);
                *drop = part;
            }
            SlotSpec::Group { .. } => {}
            SlotSpec::Split { kids, .. } => {
                kids.iter_mut()
                    .for_each(|(_, k)| k.mark_group(group, mark, part));
            }
        }
    }

    /// The group with id GROUP is the one worked in last.
    pub(crate) fn mark_active(&mut self, group: u64) {
        match self {
            SlotSpec::Group { id, active, .. } => *active = *id == group,
            SlotSpec::Split { kids, .. } => {
                kids.iter_mut().for_each(|(_, k)| k.mark_active(group));
            }
        }
    }

    /// The focused group says MARK. A window at full size has one group, which is the focused one for this.
    pub(crate) fn mark_focused(&mut self, mark: &str, only: bool) {
        match self {
            SlotSpec::Group {
                focused, mark: to, ..
            } if *focused || only => mark.clone_into(to),
            SlotSpec::Group { .. } => {}
            SlotSpec::Split { kids, .. } => {
                kids.iter_mut()
                    .for_each(|(_, k)| k.mark_focused(mark, only));
            }
        }
    }
}

/// The view of window W in DRAFT (none: no such window).
pub fn spec_of(draft: &Draft, w: WinId) -> Option<ViewSpec> {
    let win = draft.window(w)?;
    let focus = win.focus.base().clone();
    let tree = match win.center.full_size {
        Some(g) => SlotSpec::Group {
            id: g.0,
            focused: focus == Focus::Center(g),
            mark: String::new(),
            drop: "",
            active: false,
        },
        None => spec_node(&win.center.tree, &focus),
    };
    Some(ViewSpec {
        left: win.left.visible && win.fold.left == SideFold::Open,
        left_width: u64::from(win.left.width),
        left_focus: win.focus_visible && focus == Focus::Left,
        // the active left place's view; a window with no place chosen shows the first declared place's
        left_view: {
            let kinds = draft.kinds();
            win.left
                .place
                .as_deref()
                .and_then(|p| kinds.place(p))
                .or_else(|| kinds.places.first())
                .and_then(|p| p.view.as_deref())
                .map(|v| crate::side::named(v, w))
                .unwrap_or_default()
        },
        left_gen: 0,
        welcome: false,
        bare: false,
        opening_root: None,
        recent: Vec::new(),
        opening: String::new(),
        right: win.right.visible,
        right_folded: win.fold.right == SideFold::Folded,
        right_width: u64::from(win.right.width),
        right_focus: win.focus_visible && focus == Focus::Right,
        right_view: String::new(),
        right_over: win.fold.overlay == Some(smidja::Region::Right),
        left_over: win.fold.overlay == Some(smidja::Region::Left),
        bottom: win.bottom.visible,
        bottom_height: u64::from(win.bottom.height),
        tree,
    })
}

/// The chrome's own objects a window view points at (the [`super::chrome::Chrome`]'s).
#[derive(Clone, Copy)]
pub struct ChromeObjs {
    pub title: Obj<TitleRow>,
    pub status: Obj<StatusBar>,
    pub start: Obj<Start>,
    pub left: Obj<DockHeader>,
    pub right: Obj<DockHeader>,
}

/// One window's view object and what it was last written from.
/// The place of ROOT in the recent folders RECENT, from 1; 0 when it is none of them.
fn place(recent: &[PathBuf], root: Option<&Path>) -> u64 {
    root.and_then(|root| recent.iter().position(|r| r == root))
        .map_or(0, |i| i as u64 + 1)
}

struct View {
    obj: Obj<WindowView>,
    read: Formula<WindowView>,
    spec: ViewSpec,
    /// The folder of the recent row whose wait ended with the start page still there: its row takes the keys back.
    back: Option<PathBuf>,
    /// The slab that holds the centre's [`Slot`] objects: a new tree is a new slab, and the old one is dropped with its
    /// objects (so a replaced tree leaves nothing behind).
    tree_slab: SlabId,
}

/// The windows' views. The writer is [`Views::sync`].
#[derive(Default)]
pub struct Views {
    by_window: BTreeMap<u64, View>,
    /// How many times the view of the left dock was made again (a new Explorer is a new document body).
    left_gen: u64,
}

impl Views {
    /// The view of the left dock is made again at the next [`Views::sync`] (its document's objects are new).
    pub fn bump_left(&mut self) {
        self.left_gen += 1;
    }

    /// The count of [`Views::bump_left`]s, for the specs [`Views::sync`] is given.
    pub fn left_gen(&self) -> u64 {
        self.left_gen
    }

    /// The document that window W's left panel shows now (none: no panel).
    pub fn left_view(&self, w: u64) -> Option<String> {
        let spec = &self.by_window.get(&w)?.spec;
        ((spec.left || spec.left_over) && !spec.welcome).then(|| spec.left_view.clone())
    }

    /// The width (logical px) of what stands at the right of window W's editor: the right dock and its gap.
    pub fn right_of_editor(&self, w: u64) -> f32 {
        let Some(v) = self.by_window.get(&w) else {
            return 0.0;
        };
        let spec = &v.spec;
        if !spec.right || spec.welcome {
            return 0.0;
        }
        // the folded region is a strip of 44 px (`window.luau`)
        let width = if spec.right_folded {
            44
        } else {
            spec.right_width
        };
        width as f32 + 6.0
    }

    /// Whether window W shows its right dock, and not folded.
    pub fn right_open(&self, w: u64) -> bool {
        let spec = self.by_window.get(&w).map(|v| &v.spec);
        spec.is_some_and(|s| s.right && !s.right_folded && !s.welcome)
    }

    /// The view object of window W, for the `window` document's argument.
    pub fn obj(&self, w: u64) -> Option<Obj<WindowView>> {
        self.by_window.get(&w).map(|v| v.obj)
    }

    /// The group card objects the view of W holds, in order (the cards on the window).
    pub fn groups(&self, w: u64) -> Vec<u64> {
        fn walk(s: &SlotSpec, out: &mut Vec<u64>) {
            match s {
                SlotSpec::Group { id, .. } => out.push(*id),
                SlotSpec::Split { kids, .. } => kids.iter().for_each(|(_, k)| walk(k, out)),
            }
        }
        let mut out = Vec::new();
        if let Some(v) = self.by_window.get(&w) {
            walk(&v.spec.tree, &mut out);
        }
        out
    }

    /// Window W's view holds SPEC, with the chrome's own objects HEADERS. A window not seen before gets its objects.
    /// True when anything changed.
    pub fn sync(
        &mut self,
        e: &mut Engine,
        wb: &Models,
        w: u64,
        spec: ViewSpec,
        objs: ChromeObjs,
        around: &BTreeMap<u64, GroupObjs>,
    ) -> bool {
        if let Some(v) = self.by_window.get(&w)
            && v.spec == spec
        {
            return false;
        }
        let value = |center: Obj<Slot>, tree_gen: u64, back: (u64, bool)| WindowView {
            tree_gen,
            title: objs.title,
            status: objs.status,
            start: objs.start,
            welcome: spec.welcome,
            bare: spec.bare,
            opening_row: place(&spec.recent, spec.opening_root.as_deref()),
            opening: spec.opening.clone(),
            back_row: back.0,
            back_folder: back.1,
            left_header: objs.left,
            right_header: objs.right,

            left: spec.left,
            left_width: spec.left_width,
            left_focus: spec.left_focus,
            left_view: spec.left_view.clone(),
            left_gen: spec.left_gen,
            right: spec.right,
            right_folded: spec.right_folded,
            right_width: spec.right_width,
            right_focus: spec.right_focus,
            right_view: spec.right_view.clone(),
            bottom: spec.bottom,
            bottom_height: spec.bottom_height,
            center,
        };
        match self.by_window.get_mut(&w) {
            Some(v) => {
                // the tree is made again only when it differs; the other fields are patched in place
                let old = e.pull(v.read);
                let replaced = v.spec.tree != spec.tree;
                // the folder, not its place: the list changes while its row has the keys
                v.back = match (&spec.opening_root, &v.spec.opening_root) {
                    (None, None) => v.back.take(),
                    (None, ended) => ended.clone(),
                    (Some(_), _) => None,
                };
                let back_row = place(&spec.recent, v.back.as_deref());
                let back_folder =
                    spec.opening.is_empty() && (!old.opening.is_empty() || old.back_folder);
                let back = (back_row, back_folder);
                let new = if replaced {
                    let gen_ = old.tree_gen + 1;
                    let (center, slab) = write_tree(e, wb, w, gen_, &spec.tree, around);
                    let old_slab = std::mem::replace(&mut v.tree_slab, slab);
                    (value(center, gen_, back), Some(old_slab))
                } else {
                    (value(old.center, old.tree_gen, back), None)
                };
                e.write(Origin::Model, |wr| v.obj.update(wr, |m| *m = new.0));
                if let Some(old_slab) = new.1 {
                    e.drop_slab(old_slab);
                }
                v.spec = spec;
            }
            None => {
                let (center, tree_slab) = write_tree(e, wb, w, 0, &spec.tree, around);
                let slab = e.slab(InstanceKey {
                    doc: format!("window-view-{w}").into(),
                    path: Arc::from(&[][..]),
                });
                let obj = e.write(Origin::Model, |wr| wr.insert(value(center, 0, (0, false))));
                let read = e.formula(slab, Stage::Formula, move |r| obj.get(r));
                self.by_window.insert(
                    w,
                    View {
                        obj,
                        read,
                        spec,
                        back: None,
                        tree_slab,
                    },
                );
            }
        }
        true
    }

    /// Window W is gone: its view goes, with the objects of its tree.
    pub fn close(&mut self, e: &mut Engine, w: u64) {
        if let Some(v) = self.by_window.remove(&w) {
            e.drop_slab(v.tree_slab);
        }
    }
}

/// The objects of SPEC, written in one transaction into a slab of their own (generation GEN of window W's tree): a
/// split's `kids` list is made first (the engine makes a list, a write does not). The slab goes with the tree.
fn write_tree(
    e: &mut Engine,
    wb: &Models,
    w: u64,
    gen_: u64,
    spec: &SlotSpec,
    around: &BTreeMap<u64, GroupObjs>,
) -> (Obj<Slot>, SlabId) {
    fn lists(e: &mut Engine, slab: SlabId, s: &SlotSpec, out: &mut Vec<List<Slot>>) {
        match s {
            SlotSpec::Group { .. } => out.push(e.list_in::<Slot>(slab)),
            SlotSpec::Split { kids, .. } => {
                out.push(e.list_in::<Slot>(slab));
                for (_, k) in kids {
                    lists(e, slab, k, out);
                }
            }
        }
    }
    let slab = e.slab(InstanceKey {
        doc: format!("window-view-{w}-tree").into(),
        path: Arc::from(&[u32::try_from(gen_).unwrap_or(u32::MAX)][..]),
    });
    let mut made = Vec::new();
    lists(e, slab, spec, &mut made);
    let groups: BTreeMap<u64, Obj<Group>> = {
        let mut ids = Vec::new();
        collect(spec, &mut ids);
        ids.into_iter()
            .filter_map(|g| wb.group(e, GroupId(g)).map(|o| (g, o)))
            .collect()
    };
    let mut lists = made.into_iter();
    let center = e.write(Origin::Model, |w| {
        fn put(
            w: &mut tafl::Wr,
            slab: SlabId,
            s: &SlotSpec,
            weight: u64,
            lists: &mut std::vec::IntoIter<List<Slot>>,
            groups: &BTreeMap<u64, Obj<Group>>,
            around: &BTreeMap<u64, GroupObjs>,
        ) -> Obj<Slot> {
            let own = lists.next().expect("a list for every slot");
            match s {
                SlotSpec::Group {
                    id,
                    focused,
                    mark,
                    drop,
                    active,
                } => w.insert_in(
                    slab,
                    Slot {
                        mark: mark.clone(),
                        drop: (*drop).to_owned(),
                        active: *active,
                        axis: String::new(),
                        weight,
                        focused: *focused,
                        group: groups.get(id).copied(),
                        strip: around.get(id).map(|a| a.strip),
                        crumbs: around.get(id).map(|a| a.crumbs),
                        kids: own,
                    },
                ),
                SlotSpec::Split { axis, kids } => {
                    let objs: Vec<Obj<Slot>> = kids
                        .iter()
                        .map(|(wt, k)| put(w, slab, k, *wt, lists, groups, around))
                        .collect();
                    let mut prev = None;
                    for o in &objs {
                        own.splice(
                            w,
                            tafl::Splice::Insert {
                                after: prev,
                                items: vec![o.model_ref()],
                            },
                        );
                        prev = Some(o.key());
                    }
                    w.insert_in(
                        slab,
                        Slot {
                            mark: String::new(),
                            drop: String::new(),
                            active: false,
                            axis: (*axis).to_owned(),
                            weight,
                            focused: false,
                            group: None,
                            strip: None,
                            crumbs: None,
                            kids: own,
                        },
                    )
                }
            }
        }
        put(w, slab, spec, 1000, &mut lists, &groups, around)
    });
    (center, slab)
}

fn collect(s: &SlotSpec, out: &mut Vec<u64>) {
    match s {
        SlotSpec::Group { id, .. } => out.push(*id),
        SlotSpec::Split { kids, .. } => kids.iter().for_each(|(_, k)| collect(k, out)),
    }
}

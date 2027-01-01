//! A window as `smidja` has it, and as the store has it: the one place that turns the one into the other.
//!
//! A tab's path is full in the model and relative to the project in the store, so the tabs come along when the folder of the
//! project moves.

use std::path::{Path, PathBuf};

use runstav::path_text;
use skra::places::{
    BottomSide, Change, Inside, Kept, Layout, LeftSide, Node, Panel, Path as Place, RightSide,
    Shows, Side, Tab, TabNo, WindowNo,
};
use smidja::{Axis, KeptLayout, LayoutSnapshot, Ref, Region, SnapGroup, SnapNode, SnapTab, TabId};

/// The kind that a page of the guide has in the store.
const GUIDE: &str = "guide";

fn number(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// The full path of a tab's file; none for a tab of another kind.
pub(crate) fn file_of(r: &Ref) -> Option<PathBuf> {
    match r {
        Ref::File { path, .. } => Some(PathBuf::from(path_text::decode(path))),
        _ => None,
    }
}

/// The last part of PATH.
fn name_of(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// The tab T in a window of the project ROOT, with no place. None: it is of a kind that does not come back. The page that
/// deletes a text has the text that the user wants to be rid of; a buffer has a text that no journal has.
fn tab_of(t: &SnapTab, root: Option<&Path>) -> Option<Tab> {
    let mut title = Some(t.title.clone());
    let shows = match &t.r {
        Ref::File { .. } => {
            let path = file_of(&t.r)?;
            title = title.filter(|t| *t != name_of(&path));
            Shows::File(Place::of(&path, root))
        }
        Ref::Page { page_kind, .. } if page_kind == crate::forget::PAGE => return None,
        // its program is the hub's: it is offered again as one that kept running
        Ref::Page { page_kind, .. } if page_kind == crate::terminal::PAGE => return None,
        // the project of its list is that of the window when it opens
        Ref::Page { page_kind, .. } if page_kind == crate::rules::PAGE => return None,
        Ref::Page { page_kind, .. } if page_kind == crate::settings::view::PAGE => return None,
        Ref::Page { page_kind, .. } if page_kind == crate::cards::PAGE => return None,
        // its lines are of a session that ended with the editor that shows them
        Ref::Page { page_kind, .. } if page_kind == crate::debug::console::PAGE => return None,
        // what it showed is of the moment when it opened
        Ref::Page { page_kind, .. } if page_kind == crate::review::CARD => return None,
        Ref::Page { page_kind, key } => Shows::Page {
            kind: page_kind.clone(),
            key: key.clone(),
        },
        Ref::Session { id } => {
            // the hub has the title, which can hold words of the user
            title = None;
            Shows::Conversation(id.clone())
        }
        Ref::Output { channel } => Shows::Output {
            channel: channel.clone(),
        },
        Ref::Buffer { id, .. } => {
            crate::guide::page(id)?;
            title = None;
            Shows::Page {
                kind: GUIDE.to_owned(),
                key: Some(id.clone()),
            }
        }
    };
    Some(Tab {
        no: TabNo(t.id.0),
        kind: t.kind.clone(),
        shows,
        preview: t.preview,
        title,
        held: false,
        view: Kept::Nothing,
    })
}

/// What the tab T shows, in a window of the project ROOT. None: it cannot be shown.
fn ref_of(t: &Tab, root: Option<&Path>) -> Option<Ref> {
    Some(match &t.shows {
        Shows::File(path) => Ref::File {
            path: path_text::encode(path.full(root)),
            at: None,
        },
        Shows::Page { kind, key } if kind == GUIDE => crate::guide::page(key.as_deref()?)?.tab(),
        Shows::Page { kind, key } => Ref::Page {
            page_kind: kind.clone(),
            key: key.clone(),
        },
        Shows::Conversation(id) => Ref::Session { id: id.clone() },
        Shows::Output { channel } => Ref::Output {
            channel: channel.clone(),
        },
        Shows::Text(_) => return None,
    })
}

/// The file of tab T, in a window of the project ROOT.
pub(crate) fn path_in(t: &Tab, root: Option<&Path>) -> Option<PathBuf> {
    match &t.shows {
        Shows::File(path) => Some(path.full(root)),
        _ => None,
    }
}

fn snap_of(t: &Tab, root: Option<&Path>) -> Option<SnapTab> {
    let r = ref_of(t, root)?;
    let title = match (&t.title, &r) {
        (Some(title), _) => title.clone(),
        (None, Ref::File { .. }) => name_of(&path_in(t, root)?),
        // its agent's task or name comes when the agents are read, also while the tab is hidden
        (None, Ref::Session { .. }) => "Conversation".to_owned(),
        (None, Ref::Buffer { name, .. }) => name.clone(),
        (None, _) => t.kind.clone(),
    };
    Some(SnapTab {
        id: TabId(t.no.0),
        r,
        preview: t.preview,
        kind: t.kind.clone(),
        title,
    })
}

/// Those of TABS that F keeps, and where ACTIVE, a place in TABS, is among them.
fn only<A, B>(
    tabs: &[A],
    active: Option<usize>,
    f: impl Fn(&A) -> Option<B>,
) -> (Vec<B>, Option<usize>) {
    let mut out = Vec::with_capacity(tabs.len());
    let mut at = None;
    for (i, t) in tabs.iter().enumerate() {
        if let Some(t) = f(t) {
            if active == Some(i) {
                at = Some(out.len());
            }
            out.push(t);
        }
    }
    // the one that showed does not come back: its neighbour does
    let at = at.or_else(|| {
        active
            .filter(|_| !out.is_empty())
            .map(|a| a.min(out.len() - 1))
    });
    (out, at)
}

fn node_of(n: &SnapNode, root: Option<&Path>) -> Node {
    match n {
        SnapNode::Split {
            axis,
            children,
            weights,
        } => Node::Split {
            row: *axis == Axis::Row,
            parts: children.iter().map(|c| node_of(c, root)).collect(),
            weights: weights.clone(),
        },
        SnapNode::Leaf(g) => {
            let (tabs, active) = only(&g.tabs, g.active, |t| tab_of(t, root));
            Node::Tile {
                tabs,
                active: active.map(number),
            }
        }
    }
}

/// N with no tile that holds no tab, and no split of one part (none: no tile of N holds one). AT counts the tiles in
/// reading order; KEPT gets the count of each that stays.
fn without_empty(n: Node, at: &mut usize, kept: &mut Vec<usize>) -> Option<Node> {
    match n {
        Node::Tile { tabs, active } => {
            let here = *at;
            *at += 1;
            (!tabs.is_empty()).then(|| {
                kept.push(here);
                Node::Tile { tabs, active }
            })
        }
        Node::Split {
            row,
            parts,
            weights,
        } => {
            let (mut left, mut sizes, mut freed) = (Vec::new(), Vec::new(), 0.0);
            for (part, weight) in parts.into_iter().zip(weights) {
                match without_empty(part, at, kept) {
                    Some(part) => {
                        left.push(part);
                        sizes.push(weight + freed);
                        freed = 0.0;
                    }
                    None => freed += weight,
                }
            }
            if let Some(last) = sizes.last_mut() {
                *last += freed;
            }
            if left.len() > 1 {
                Some(Node::Split {
                    row,
                    parts: left,
                    weights: sizes,
                })
            } else {
                left.pop()
            }
        }
    }
}

fn snap_node(n: &Node, root: Option<&Path>) -> SnapNode {
    match n {
        Node::Split {
            row,
            parts,
            weights,
        } => SnapNode::Split {
            axis: if *row { Axis::Row } else { Axis::Column },
            children: parts.iter().map(|p| snap_node(p, root)).collect(),
            weights: weights.clone(),
        },
        Node::Tile { tabs, active } => {
            let (tabs, active) = only(tabs, active.map(|a| a as usize), |t| snap_of(t, root));
            SnapNode::Leaf(SnapGroup { tabs, active })
        }
    }
}

/// The window KEPT with the project ROOT, with no place in its tabs and no panel.
pub(crate) fn inside_of(kept: &KeptLayout, root: Option<PathBuf>) -> Inside {
    let of = root.as_deref();
    let a = &kept.arrangement;
    let (bottom, shows) = only(&kept.bottom_tabs, kept.bottom_active, |t| tab_of(t, of));
    // an empty tile is not kept over a restart: the places of the tiles that stay, in reading order
    let (mut at, mut kept_tiles) = (0, Vec::new());
    let tree =
        without_empty(node_of(&a.tree, of), &mut at, &mut kept_tiles).unwrap_or(Node::Tile {
            tabs: Vec::new(),
            active: None,
        });
    let place = |i: usize| kept_tiles.iter().position(|k| *k == i);
    Inside {
        layout: Layout {
            tree,
            active: number(place(a.active).unwrap_or(0)),
            full: a.full_size.and_then(place).map(number),
            focus: match kept.focus {
                Region::Left => Side::Left,
                Region::Center => Side::Centre,
                Region::Right => Side::Right,
                Region::Bottom => Side::Bottom,
            },
            left: LeftSide {
                place: a.left_place.clone(),
                shown: a.left_visible,
                width: a.left_width,
            },
            right: RightSide {
                panel: a.right_tab.clone(),
                shown: a.right_visible,
                width: a.right_width,
                keys: kept
                    .right_keys
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            },
            bottom: BottomSide {
                tabs: bottom,
                active: shows.map(number),
                shown: a.bottom_visible,
                height: a.bottom_height,
            },
            bars_hidden: a.chrome_hidden,
            name: kept.name.clone(),
        },
        closed: kept.closed.iter().filter_map(|t| tab_of(t, of)).collect(),
        root,
        explorer: Kept::Nothing,
        agents: Kept::Nothing,
        work: Kept::Nothing,
    }
}

/// The layout of INSIDE for `smidja`; none: a window that never had one, which is as a new window.
pub(crate) fn layout_of(inside: &Inside) -> Option<KeptLayout> {
    let l = &inside.layout;
    if *l == Layout::default() {
        return None;
    }
    let root = inside.root.as_deref();
    let active = l.bottom.active.map(|a| a as usize);
    let (bottom_tabs, bottom_active) = only(&l.bottom.tabs, active, |t| snap_of(t, root));
    Some(KeptLayout {
        arrangement: LayoutSnapshot {
            tree: snap_node(&l.tree, root),
            active: l.active as usize,
            full_size: l.full.map(|f| f as usize),
            left_place: l.left.place.clone(),
            left_visible: l.left.shown,
            left_width: l.left.width,
            right_tab: l.right.panel.clone(),
            right_visible: l.right.shown,
            right_width: l.right.width,
            bottom_visible: l.bottom.shown,
            bottom_height: l.bottom.height,
            chrome_hidden: l.bars_hidden,
        },
        bottom_tabs,
        bottom_active,
        closed: inside
            .closed
            .iter()
            .filter_map(|t| snap_of(t, root))
            .collect(),
        right_keys: l.right.keys.iter().cloned().collect(),
        focus: match l.focus {
            Side::Left => Region::Left,
            Side::Centre => Region::Center,
            Side::Right => Region::Right,
            Side::Bottom => Region::Bottom,
        },
        name: l.name.clone(),
    })
}

fn each_in<'a>(n: &'a mut Node, f: &mut dyn FnMut(&'a mut Tab)) {
    match n {
        Node::Split { parts, .. } => parts.iter_mut().for_each(|p| each_in(p, f)),
        Node::Tile { tabs, .. } => tabs.iter_mut().for_each(f),
    }
}

/// Give F each tab of INSIDE, the closed ones too.
pub(crate) fn each_tab<'a>(inside: &'a mut Inside, mut f: impl FnMut(&'a mut Tab)) {
    each_in(&mut inside.layout.tree, &mut f);
    inside.layout.bottom.tabs.iter_mut().for_each(&mut f);
    inside.closed.iter_mut().for_each(f);
}

/// The tabs that show in the tiles and in the bottom panel of INSIDE: first the one of the tile that is worked in.
pub(crate) fn shown_tabs(inside: &Inside) -> Vec<&Tab> {
    fn walk<'a>(n: &'a Node, out: &mut Vec<Option<&'a Tab>>) {
        match n {
            Node::Split { parts, .. } => parts.iter().for_each(|p| walk(p, out)),
            Node::Tile { tabs, active } => out.push(active.and_then(|a| tabs.get(a as usize))),
        }
    }
    let mut tiles = Vec::new();
    walk(&inside.layout.tree, &mut tiles);
    let first = (inside.layout.active as usize).min(tiles.len().saturating_sub(1));
    if !tiles.is_empty() {
        tiles[..=first].rotate_right(1);
    }
    let bottom = &inside.layout.bottom;
    let under = bottom.active.filter(|_| bottom.shown);
    tiles.push(under.and_then(|a| bottom.tabs.get(a as usize)));
    tiles.into_iter().flatten().collect()
}

/// INSIDE with no place and no panel: what only an act on the layout changes.
fn bare(inside: &Inside) -> Inside {
    let mut out = inside.clone();
    each_tab(&mut out, |t| t.view = Kept::Nothing);
    (out.explorer, out.agents, out.work) = (Kept::Nothing, Kept::Nothing, Kept::Nothing);
    out
}

/// The changes that make the inside WAS of the window NO to NOW, and whether the layout is another one.
pub(crate) fn changes_of(no: WindowNo, was: &Inside, now: Inside) -> (Vec<Change>, bool) {
    if *was == now {
        return (Vec::new(), false);
    }
    if bare(was) != bare(&now) {
        let inside = Box::new(now);
        return (vec![Change::Inside { window: no, inside }], true);
    }
    let views = was.tabs().zip(now.tabs());
    let mut out: Vec<Change> = views
        .filter(|(a, b)| a.view != b.view)
        .map(|(_, t)| Change::View {
            tab: t.no,
            view: t.view.clone(),
        })
        .collect();
    let panels = [
        (Panel::Explorer, &was.explorer, now.explorer.clone()),
        (Panel::Agents, &was.agents, now.agents.clone()),
        (Panel::Work, &was.work, now.work.clone()),
    ];
    for (panel, was, view) in panels {
        if *was != view {
            out.push(Change::Panel {
                window: no,
                panel,
                view,
            });
        }
    }
    (out, false)
}

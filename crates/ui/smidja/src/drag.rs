//! Drags (design §6.4; Task 22): a tab dragged to a drop zone, a divider dragged to resize, and the tab strips' scroll.
//! The glue runs them in its pointer path with no Lisp call; what a drag ends in is one command (`tab-move`,
//! `split-resize`, `region-resize`, the `move_tab`, `resize_split` and `resize` ops' arguments) that Lisp runs.
//!
//! `smidja` draws nothing and finds nothing under a pointer: the caller says what is there. [`Over`] is what the
//! window's documents found at the pointer (the group, the tab, the part of the window) and [`Cards`] is where the
//! cards are (device px from the OS window's top-left). A tab drag starts once the pointer moved [`crate::Defaults::drag_px`] logical
//! px from the press (less is a click).  Its zone is the group card under the pointer (the quarter at one of its four
//! edges: a new group on that side), the bottom panel's card, or, outside the window, a new OS window.  A divider is the gap
//! beside a side region's card or between two parts of a split; dragging it resizes live, at most one resize handed on
//! per frame ([`Drag::take_live`], which the caller calls once per frame).

use crate::layout::{MoveTarget, Side};
use crate::model::{Axis, Draft, GroupId, Node, Rect, Region, TabId, WinId};
use crate::val::Val;

/// Which card a rectangle is: a region's or a group's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardId {
    Region(Region),
    Group(GroupId),
}

/// One card's rectangle, device px.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Card {
    pub key: CardId,
    pub rect: Rect,
}

/// The cards of one OS window, in drawing order (the last one is the topmost), and the window's size.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cards {
    /// Device px per logical px.
    pub scale: f32,
    /// The OS window's size, device px.
    pub width: i32,
    pub height: i32,
    pub cards: Vec<Card>,
}

impl Cards {
    fn rect(&self, key: CardId) -> Option<Rect> {
        self.cards.iter().find(|c| c.key == key).map(|c| c.rect)
    }
}

/// The part of the window under the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zone {
    /// The gap between cards, or no card.
    Outside,
    /// A group card (its group is [`Over::group`]).
    Group,
    /// A region's card (the left, the bottom or the right one).
    Region(Region),
    /// A button or another control: no drag starts on it.
    Control,
}

/// What the window's documents found under the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Over {
    pub group: Option<GroupId>,
    /// The tab under the pointer (not its close button, which is a control).
    pub tab: Option<TabId>,
    pub zone: Zone,
}

/// LP logical pixels at the window's SCALE, through the one conversion (the scale-zoom standard).
fn px(lp: f32, scale: f32) -> i32 {
    kvardi::Lp(lp)
        .to_px(&kvardi::Scale {
            output: scale,
            ..kvardi::Scale::default()
        })
        .0
}

/// What a drag ends in: one command for Lisp.
#[derive(Clone, Debug, PartialEq)]
pub enum DropCommand {
    TabMove {
        tab: TabId,
        target: MoveTarget,
    },
    /// The split at `path` of the center's tree gets `weights`.
    SplitResize {
        path: Vec<usize>,
        weights: Vec<f32>,
    },
    /// A side region's size, logical px.
    RegionResize {
        region: Region,
        size: u32,
    },
}

impl DropCommand {
    /// The command's id and arguments for OS window W, as the click event carries them.
    pub fn command(&self, w: WinId) -> (&'static str, Vec<Val>) {
        let int = |v: u64| Val::Int(v as i64);
        let sym = |s: &str| Val::Sym(s.into());
        match self {
            DropCommand::TabMove { tab, target } => {
                let t = match target {
                    MoveTarget::Group(g) => Val::List(vec![sym("group"), int(g.0)]),
                    MoveTarget::NewGroup(g, side) => Val::List(vec![
                        sym("new-group"),
                        int(g.0),
                        sym(match side {
                            Side::Left => "left",
                            Side::Up => "up",
                            Side::Right => "right",
                            Side::Down => "down",
                        }),
                    ]),
                    MoveTarget::Bottom => Val::List(vec![sym("bottom")]),
                    MoveTarget::NewOsWindow => Val::List(vec![sym("new-os-window")]),
                };
                ("tab-move", vec![int(tab.0), t])
            }
            DropCommand::SplitResize { path, weights } => (
                "split-resize",
                vec![
                    int(w.0),
                    Val::List(path.iter().map(|i| int(*i as u64)).collect()),
                    Val::List(weights.iter().map(|v| Val::Float(f64::from(*v))).collect()),
                ],
            ),
            DropCommand::RegionResize { region, size } => (
                "region-resize",
                vec![
                    int(w.0),
                    sym(match region {
                        Region::Left => "left",
                        Region::Right => "right",
                        _ => "bottom",
                    }),
                    int(u64::from(*size)),
                ],
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum What {
    Tab(TabId),
    Region(Region),
    /// The divider after child `index` of the split at `path`, along `axis`.
    Split {
        path: Vec<usize>,
        index: usize,
        axis: Axis,
    },
}

/// A drag in progress.
#[derive(Clone, Debug, PartialEq)]
pub struct Drag {
    what: What,
    w: WinId,
    from: (i32, i32),
    at: (i32, i32),
    started: bool,
    /// The live resize not handed on yet.
    pending: Option<DropCommand>,
}

fn region_card(cards: &Cards, region: Region) -> Option<Rect> {
    cards.rect(CardId::Region(region))
}

/// The cards' union of the groups under N.
fn extent(cards: &Cards, n: &Node) -> Option<Rect> {
    match n {
        Node::Leaf(g) => cards.rect(CardId::Group(*g)),
        Node::Split { children, .. } => {
            children
                .iter()
                .filter_map(|c| extent(cards, c))
                .reduce(|a, b| {
                    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
                    Rect {
                        x,
                        y,
                        w: (a.x + a.w).max(b.x + b.w) - x,
                        h: (a.y + a.h).max(b.y + b.h) - y,
                    }
                })
        }
    }
}

/// Along AXIS: a rect's start and length.
fn span(r: Rect, axis: Axis) -> (i32, i32) {
    match axis {
        Axis::Row => (r.x, r.w),
        Axis::Column => (r.y, r.h),
    }
}

/// Every divider of the tree N: its split's path, the child before it, and the gap's rect.
type Divider = (Vec<usize>, usize, Axis, Rect);

fn dividers(cards: &Cards, n: &Node, path: &mut Vec<usize>, out: &mut Vec<Divider>) {
    let Node::Split { axis, children, .. } = n else {
        return;
    };
    let axis = *axis;
    let ext: Vec<Option<Rect>> = children.iter().map(|c| extent(cards, c)).collect();
    for i in 0..children.len().saturating_sub(1) {
        if let (Some(a), Some(b)) = (ext[i], ext[i + 1]) {
            let gap = match axis {
                Axis::Row => Rect {
                    x: a.x + a.w,
                    y: a.y.min(b.y),
                    w: b.x - (a.x + a.w),
                    h: a.h.max(b.h),
                },
                Axis::Column => Rect {
                    x: a.x.min(b.x),
                    y: a.y + a.h,
                    w: a.w.max(b.w),
                    h: b.y - (a.y + a.h),
                },
            };
            out.push((path.clone(), i, axis, gap));
        }
    }
    for (i, c) in children.iter().enumerate() {
        path.push(i);
        dividers(cards, c, path, out);
        path.pop();
    }
}

impl Drag {
    /// The tab being dragged, once the drag started (before that the press is a click's).
    pub fn tab(&self) -> Option<TabId> {
        match self.what {
            What::Tab(t) if self.started => Some(t),
            _ => None,
        }
    }

    /// A divider drag's axis (`Row`: the divider moves left and right).
    pub fn divider(&self) -> Option<Axis> {
        match &self.what {
            What::Region(Region::Bottom) => Some(Axis::Column),
            What::Region(_) => Some(Axis::Row),
            What::Split { axis, .. } => Some(*axis),
            What::Tab(_) => None,
        }
    }

    /// Whether the pointer moved far enough for a drag.
    pub fn started(&self) -> bool {
        self.started
    }

    /// The pointer moved to (X, Y); a divider's resize there waits for [`Drag::take_live`].
    pub fn motion(&mut self, wb: &Draft, cards: &Cards, x: i32, y: i32) {
        self.at = (x, y);
        let t = px(wb.defaults.drag_px as f32, cards.scale);
        if (x - self.from.0).abs() >= t || (y - self.from.1).abs() >= t {
            self.started = true;
        }
        if self.started && !matches!(self.what, What::Tab(_)) {
            self.pending = self.resize(wb, cards);
        }
    }

    /// The live resize to hand on now: the newest since the last call, at most one.
    pub fn take_live(&mut self) -> Option<DropCommand> {
        self.pending.take()
    }

    /// A tab drag's drop zone at the pointer (OVER is what is there) and the rect it lights (none outside the window).
    /// A zone is one whose drop [`Draft::may_move`] takes.
    pub fn zone(
        &self,
        wb: &Draft,
        cards: &Cards,
        over: &Over,
    ) -> Option<(MoveTarget, Option<Rect>)> {
        let What::Tab(t) = self.what else {
            return None;
        };
        if !self.started {
            return None;
        }
        let (x, y) = self.at;
        if x < 0 || y < 0 || x >= cards.width || y >= cards.height {
            return Some((MoveTarget::NewOsWindow, None));
        }
        match (over.zone, over.group) {
            (Zone::Region(Region::Bottom), _) => {
                wb.may_move(t, MoveTarget::Bottom).ok()?;
                let r = region_card(cards, Region::Bottom)?;
                Some((MoveTarget::Bottom, Some(r)))
            }
            (Zone::Group, Some(g)) => {
                let r = cards.rect(CardId::Group(g))?;
                let into = || {
                    wb.may_move(t, MoveTarget::Group(g)).ok()?;
                    Some((MoveTarget::Group(g), Some(r)))
                };
                // the strip of the tabs takes the tab into the tile: no edge is there
                let strip = match wb.groups.get(&g) {
                    Some(group) if !group.tabs.is_empty() => {
                        px(wb.defaults.tab_strip as f32, cards.scale)
                    }
                    _ => 0,
                };
                let (top, high) = (r.y + strip, r.h - strip);
                if y < top {
                    return into();
                }
                // the edge whose quarter the pointer is in; in a corner the nearer one, as a part of that quarter
                let edge = [
                    (Side::Right, r.x + r.w - x, r.w / 4),
                    (Side::Down, r.y + r.h - y, high / 4),
                    (Side::Left, x - r.x, r.w / 4),
                    (Side::Up, y - top, high / 4),
                ]
                .into_iter()
                .filter(|(_, from, quarter)| from <= quarter)
                .min_by_key(|(_, from, quarter)| {
                    i64::from(*from) * 1000 / i64::from((*quarter).max(1))
                });
                let Some((side, ..)) = edge else {
                    return into();
                };
                if wb.may_move(t, MoveTarget::NewGroup(g, side)).is_err() {
                    // on its own tile a refused edge gets no mark; on another the tab can still go into it
                    return if wb.group_of(t) == Some(g) {
                        None
                    } else {
                        into()
                    };
                }
                let (wide, low) = (r.w / 2, r.h / 2);
                let half = match side {
                    Side::Left => Rect { w: wide, ..r },
                    Side::Up => Rect { h: low, ..r },
                    Side::Right => Rect {
                        x: r.x + wide,
                        w: r.w - wide,
                        ..r
                    },
                    Side::Down => Rect {
                        y: r.y + low,
                        h: r.h - low,
                        ..r
                    },
                };
                Some((MoveTarget::NewGroup(g, side), Some(half)))
            }
            _ => None,
        }
    }

    /// The drag ends at (X, Y), where OVER is what is there: its one command, if any.  A tab not moved past the
    /// threshold, or dropped on its own group's middle, moves nothing; a divider not moved resizes nothing.
    pub fn end(
        mut self,
        wb: &Draft,
        cards: &Cards,
        over: &Over,
        x: i32,
        y: i32,
    ) -> Option<DropCommand> {
        self.motion(wb, cards, x, y);
        if !self.started {
            return None;
        }
        match self.what {
            What::Tab(t) => {
                let (target, _) = self.zone(wb, cards, over)?;
                if let MoveTarget::Group(g) = target
                    && wb.group_of(t) == Some(g)
                {
                    return None;
                }
                Some(DropCommand::TabMove { tab: t, target })
            }
            _ => self.resize(wb, cards),
        }
    }

    /// The resize the pointer asks for now.
    fn resize(&self, wb: &Draft, cards: &Cards) -> Option<DropCommand> {
        let s = cards.scale;
        let (x, y) = self.at;
        match &self.what {
            What::Tab(_) => None,
            What::Region(region) => {
                let r = region_card(cards, *region)?;
                let size = match region {
                    Region::Left => x - r.x,
                    Region::Right => r.x + r.w - x,
                    _ => r.y + r.h - y,
                };
                Some(DropCommand::RegionResize {
                    region: *region,
                    size: (size.max(0) as f32 / s).round() as u32,
                })
            }
            What::Split { path, index, .. } => {
                let tree = &wb.windows.iter().find(|o| o.id == self.w)?.center.tree;
                let Node::Split { axis, children, .. } = node_at(tree, path)? else {
                    return None;
                };
                let ext: Vec<i32> = children
                    .iter()
                    .map(|c| extent(cards, c).map_or(0, |r| span(r, *axis).1))
                    .collect();
                let a = span(extent(cards, &children[*index])?, *axis);
                let d = &wb.defaults;
                let min = (match axis {
                    Axis::Row => d.split_min_w,
                    Axis::Column => d.split_min_h,
                } as f32
                    * s) as i32;
                let pair = ext[*index] + ext[index + 1];
                let at = match axis {
                    Axis::Row => x,
                    Axis::Column => y,
                };
                let first = (at - a.0).clamp(min.min(pair / 2), (pair - min).max(pair / 2));
                let mut out = ext;
                out[*index] = first;
                out[index + 1] = pair - first;
                let total: i32 = out.iter().sum();
                Some(DropCommand::SplitResize {
                    path: path.clone(),
                    weights: out.iter().map(|v| *v as f32 / total as f32).collect(),
                })
            }
        }
    }
}

fn node_at<'a>(n: &'a Node, path: &[usize]) -> Option<&'a Node> {
    match path.split_first() {
        None => Some(n),
        Some((i, rest)) => match n {
            Node::Split { children, .. } => node_at(children.get(*i)?, rest),
            Node::Leaf(_) => None,
        },
    }
}

impl Draft {
    /// A press at (X, Y) of OS window W, where OVER is what is there and CARDS where the cards are, starts a drag: on a
    /// tab (not its ×) a tab drag, on a divider a resize; None elsewhere.
    pub fn drag_begin(&self, w: WinId, cards: &Cards, over: &Over, x: i32, y: i32) -> Option<Drag> {
        let what = match (over.tab, over.zone) {
            (Some(t), _) => {
                // a tab the model has (a stale hit is no drag)
                if !self.tabs.contains_key(&t) {
                    return None;
                }
                What::Tab(t)
            }
            (None, Zone::Control) => return None,
            (None, _) => self.divider_at(w, cards, x, y)?,
        };
        Some(Drag {
            what,
            w,
            from: (x, y),
            at: (x, y),
            started: false,
            pending: None,
        })
    }

    /// Whether (X, Y) is on a divider of OS window W (OVER is what is there: a control is none).
    pub fn on_divider(&self, w: WinId, cards: &Cards, over: &Over, x: i32, y: i32) -> bool {
        over.zone != Zone::Control && self.divider_at(w, cards, x, y).is_some()
    }

    /// The divider at (X, Y): the gap beside a side region's card (towards the center) or between two parts of a
    /// split; a hand's width of slack around a gap.
    fn divider_at(&self, w: WinId, cards: &Cards, x: i32, y: i32) -> Option<What> {
        let gap = px(self.defaults.gap as f32, cards.scale);
        let slack = px(2.0, cards.scale);
        let near = |r: Rect| {
            x >= r.x - slack && x < r.x + r.w + slack && y >= r.y - slack && y < r.y + r.h + slack
        };
        for (region, gap_rect) in [Region::Left, Region::Right, Region::Bottom]
            .into_iter()
            .filter_map(|reg| Some((reg, region_card(cards, reg)?)))
            .map(|(reg, r)| {
                let g = match reg {
                    Region::Left => Rect {
                        x: r.x + r.w,
                        w: gap,
                        ..r
                    },
                    Region::Right => Rect {
                        x: r.x - gap,
                        w: gap,
                        ..r
                    },
                    _ => Rect {
                        y: r.y - gap,
                        h: gap,
                        ..r
                    },
                };
                (reg, g)
            })
        {
            if near(gap_rect) {
                return Some(What::Region(region));
            }
        }
        let tree = &self.windows.iter().find(|o| o.id == w)?.center.tree;
        let mut all = Vec::new();
        dividers(cards, tree, &mut Vec::new(), &mut all);
        all.into_iter()
            .find(|(_, _, _, r)| near(*r))
            .map(|(path, index, axis, _)| What::Split { path, index, axis })
    }
}

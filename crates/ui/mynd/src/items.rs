//! Display items: each placed block's `glitnir` prims, with stable ids `(instance, part, sub)`. A card is its shadow,
//! its surface and its ring; a text is one run; a button is its surface and its label or icon; a field is its ring and
//! its value (or its hint). Placing walks the laid-out blocks from each root, so the items come in drawing order; a
//! card and a list clip what is inside them.

use std::sync::Arc;

use glitnir::atlas::Atlases;
use glitnir::frames::HAIRLINE;
use glitnir::geom::Rect;
use glitnir::path::Path;
use glitnir::prim::{Axis, Prim};
use kvardi::{Lp, Px, Scale};
use mot::{Theme, Token};
use stafr::{Fonts, LineCache, Role as TextRole};

use crate::block::{BlockId, Cut, Ink, Kind, Size, Tree};
use crate::form::Level;
use crate::layout::pass::{CODE_PAD, ICON, PAD, ink_style, text_style};
use crate::layout::text::{Piece, ellipsize, ellipsize_folder, ellipsize_middle};
use crate::layout::{Layout, LpRect, Placed as LayoutPlaced};
use crate::picked::{Letters, Marked, Words, bytes_of, end_of};
use crate::spatial::Geom;

mod control;

/// The thumb of a list ([`crate::BlockRef::thumb`]): the room between it and the end edge, how wide it is, its corners and
/// its least height (logical px), and how strong it is, as an alpha of the text's colour. With its room it is as wide as
/// the inset of a row ([`crate::kit::size::TREE_PAD`]), so it never lies on one.
const THUMB: (f32, f32, f32, f32) = (2.0, 4.0, 2.0, 24.0);
const THUMB_ALPHA: u8 = 51;
/// 45 % of the text's colour is 3:1 or more against the background.
const THUMB_ALPHA_HC: u8 = 115;

/// One placing walk: it fills the layout's places and gives the items.
pub(crate) struct Emit<'a> {
    pub tree: &'a Tree,
    pub lay: &'a mut Layout,
    pub fonts: &'a Fonts,
    pub cache: &'a mut LineCache,
    pub atlases: &'a mut Atlases,
    pub theme: &'a Theme,
    pub scale: &'a Scale,
    /// The content layer's items.
    pub out: Vec<Prim>,
    /// The pictures that are in view, and how wide.
    pub drawn: Vec<crate::picture::Drawn>,
    /// Each floating layer's items, in drawing order (`crate::layers`): an overlay card's, or a `place`d child's. Each
    /// with its origin (device px): its items are in its own coordinates, so a move is the layer's position only.
    pub floats: Vec<Float>,
    /// Where the text of each view that the walk drew stands: what a scroll is known by (`crate::layers`).
    pub stands: Vec<crate::layers::Stand>,
    /// The float the walk is inside, else `None` (the content layer).
    pub into: Option<usize>,
    /// The innermost card that the walk is inside (device px), and the radius of its corners.
    pub card: Option<(Rect, f32)>,
    /// The window (device px): a popup stays inside it, whatever its stack is cut by.
    pub window: Rect,
    /// The host's values of the views.
    pub rules: crate::Rules,
    /// The documents' text, which the view blocks draw (and record what they drew in).
    pub text: &'a mut crate::view::Texts,
    /// What the input method still composes, by field: shown, never in the field's value.
    pub preedit: &'a std::collections::HashMap<BlockId, (String, Option<usize>)>,
    /// What is selected in a field.
    pub edits: &'a std::collections::HashMap<BlockId, crate::field::FieldEdits>,
    /// What the frame read for each view block: its focus, its blink, its decorations.
    pub views: &'a std::collections::HashMap<BlockId, crate::view::ViewIn>,
    /// The canvas shape being dragged, drawn again on a layer of its own.
    pub drag: Option<crate::drag::ShapeDrag>,
    /// The blocks of the hover link (`Documents::link`): each is drawn with an accent ring.
    pub linked: &'a [BlockId],
    /// The window's focus, and the selected row of each list (the row's block, and whether its list has the focus): the
    /// focus ring and the selection surface are drawn from these, for every list and every block that takes the focus.
    pub focus: Option<BlockId>,
    /// The caret this walk drew for the focused field.
    pub caret: Option<(BlockId, Rect)>,
    pub selected: &'a std::collections::HashMap<BlockId, bool>,
    /// What is selected in each text that has some of the selection of its list's words.
    pub words: &'a std::collections::HashMap<BlockId, Marked>,
    /// The block under the pointer that a click runs something on.
    pub hover: Option<BlockId>,
    /// The block whose menu is open.
    pub menu_on: Option<BlockId>,
    /// Whether the block being emitted is dimmed.
    pub dim: bool,
    /// Whether what the block being emitted shows may be out of date.
    pub stale: bool,
}

/// A floating layer's block, its items and its origin in the window (device px).
pub(crate) type Float = (BlockId, Vec<Prim>, (i32, i32));

/// The radius of the corners of a card at LEVEL.
fn corner(level: Level) -> Token {
    match level {
        Level::Modal => Token::RModal,
        Level::Overlay => Token::RPop,
        _ => Token::RCard,
    }
}

/// A rectangle R (device px) and the CLIP it is drawn inside.
#[derive(Clone, Copy)]
pub(crate) struct Placed {
    pub r: Rect,
    pub clip: Rect,
}

impl Emit<'_> {
    /// Item P into the layer the walk is in, in that layer's coordinates.
    fn push(&mut self, p: Prim) {
        match self.into.and_then(|i| self.floats.get_mut(i)) {
            Some((_, f, (0, 0))) => f.push(p),
            Some((_, f, (ox, oy))) => f.push(p.translated(-*ox, -*oy)),
            None => self.out.push(p),
        }
    }
    /// Place B at (X, Y) (logical px) and its children under it; CLIP is what an item of it may show in (device px).
    /// A `place`d block is at its position in its stack.
    pub fn place(
        &mut self,
        b2: &saman::Blocking,
        b: BlockId,
        x: f32,
        y: f32,
        clip: Rect,
    ) -> villa::Result<()> {
        let (x, y) = match self.lay.places.get(&b) {
            Some((dx, dy)) => (x + dx, y + dy),
            None => (x, y),
        };
        let Some(en) = self.lay.cache.get(&b) else {
            return Ok(());
        };
        let (size, kids, baseline) = (en.size, en.kids.clone(), en.baseline);
        let (content, lines, pieces) = (en.content.clone(), en.lines.clone(), en.pieces.clone());
        let (x, y, clip) = match self.tree.get(b).and_then(|n| n.mods.popup) {
            Some(anchor) => {
                // the window's right and lower edge in logical px
                let factor = self.scale.effective();
                let right = (self.window.x + self.window.w) as f32 / factor;
                let bottom = (self.window.y + self.window.h) as f32 / factor;
                let x = x.min(right - size.0).max(0.0);
                // with no room below it stands above its button
                let y = if y + size.1 > bottom {
                    (y - anchor - size.1 - 2.0).max(0.0)
                } else {
                    y
                };
                (x, y, self.window)
            }
            None => (x, y, clip),
        };
        let rect = LpRect::new(Lp(x), Lp(y), Lp(size.0), Lp(size.1));
        self.lay.placed.insert(
            b,
            LayoutPlaced {
                rect,
                baseline: baseline.map(|v| Lp(y + v)),
            },
        );
        let px = rect.to_px(self.scale);
        let tree = self.tree;
        let kind = tree.get(b).map(|n| &n.kind);
        // an overlay card and a placed child, with what is inside each, are a floating layer of their own (one inside
        // it stays in it)
        let outer = self.into;
        match kind {
            Some(Kind::Card(Level::Overlay | Level::Modal)) if outer.is_none() => {
                self.floats.push((b, Vec::new(), (0, 0)));
                self.into = Some(self.floats.len() - 1);
            }
            Some(Kind::Place { .. }) if outer.is_none() => {
                self.floats.push((b, Vec::new(), (px.x, px.y)));
                self.into = Some(self.floats.len() - 1);
            }
            _ => {}
        }
        if !px.intersect(&clip).is_empty() {
            let shown = (
                content.as_deref().unwrap_or(""),
                lines.as_slice(),
                pieces.as_slice(),
            );
            // a surface and a ring are drawn at the block's whole size: a block that the edge of its list cuts is cut
            // with all it draws, not its text only
            let cut = px.intersect(&clip) != px;
            if let Some(n) = tree.get(b).filter(|_| cut) {
                self.push(Prim::Clip {
                    id: n.key.item(224),
                    rect: clip,
                });
            }
            self.items(b2, b, px, clip, shown)?;
            if let Some(n) = tree.get(b).filter(|_| cut) {
                self.push(Prim::Unclip {
                    id: n.key.item(225),
                });
            }
        }
        let inner = match kind {
            Some(Kind::Card(_) | Kind::Each { windowed: true, .. }) => px.intersect(&clip),
            _ => clip,
        };
        // a split's sides each scroll by their offset, inside their own half
        let scroll = match kind {
            Some(Kind::Split { .. }) => Some(
                self.lay
                    .splits
                    .get(&b)
                    .copied()
                    .unwrap_or((Lp(0.0), Lp(0.0))),
            ),
            _ => None,
        };
        let around = self.card;
        if let Some(Kind::Card(level)) = kind {
            let round = tree.get(b).and_then(|n| n.mods.round);
            let round = self.theme.metric(round.unwrap_or(corner(*level)));
            self.card = Some((px, round.to_px_f32(self.scale)));
        }
        for (i, (k, off)) in kids.into_iter().enumerate() {
            let Some((dx, dy)) = off else { continue };
            match scroll {
                Some(s) => {
                    let size = self.lay.cache.get(&k).map_or((0.0, 0.0), |en| en.size);
                    let side = LpRect::new(Lp(x + dx), Lp(y + dy), Lp(size.0), Lp(size.1));
                    let by = if i == 0 { s.0.0 } else { s.1.0 };
                    let side_clip = side.to_px(self.scale).intersect(&inner);
                    self.place(b2, k, x + dx, y + dy - by, side_clip)?;
                }
                None => self.place(b2, k, x + dx, y + dy, inner)?,
            }
            self.cover(b, k);
        }
        self.card = around;
        if tree.get(b).is_some_and(|n| n.mods.thumb) {
            self.thumb(b, rect, clip);
        }
        self.into = outer;
        Ok(())
    }

    /// The room (logical px) between the end edge of B at RECT and the one of the block that B fills: a thumb stands there.
    fn room_after(&self, b: BlockId, rect: LpRect) -> f32 {
        let up = |b: &BlockId| self.tree.get(*b).and_then(|n| n.parent);
        let mut above = std::iter::successors(up(&b), up);
        let padded = above.find_map(|x| {
            let pad = self.tree.get(x)?.mods.pad?;
            Some((self.lay.placed.get(&x)?.rect.right().0, pad.right))
        });
        let room = padded.filter(|(end, pad)| (end - pad - rect.right().0).abs() < 0.5);
        room.map_or(0.0, |(_, pad)| pad)
    }

    /// The surface SHAPE (a rectangle and its radius) of a block with square corners that reaches a corner of its card: with
    /// the card's radius there, and so much larger at the other sides that the clip at the block's edge leaves them square.
    /// None: it reaches no corner.
    fn in_corner(&self, (r, radius): (Rect, f32)) -> Option<(Rect, f32)> {
        let (card, round) = self.card.filter(|(_, round)| *round > 0.0)?;
        let r = r.intersect(&card);
        if radius > 0.0 || r.is_empty() {
            return None;
        }
        let out = round.ceil() as i32 + 1;
        let more = |touches: bool| if touches { 0 } else { out };
        let left = more(r.x == card.x);
        let right = more(r.x + r.w == card.x + card.w);
        let top = more(r.y == card.y);
        let bottom = more(r.y + r.h == card.y + card.h);
        let meets = (left == 0 || right == 0) && (top == 0 || bottom == 0);
        let rect = Rect::new(
            Px(r.x - left),
            Px(r.y - top),
            Px(r.w + left + right),
            Px(r.h + top + bottom),
        );
        meets.then_some((rect, round))
    }

    /// The thumb of list B at RECT, beside its rows; none while all of them are in view.
    fn thumb(&mut self, b: BlockId, rect: LpRect, clip: Rect) {
        let (Some(n), Some((over, all))) = (self.tree.get(b), self.lay.bars.get(&b).copied())
        else {
            return;
        };
        let room = rect.h.0;
        if all <= room + 0.5 || room <= 0.0 {
            return;
        }
        let (side, wide, round, least) = THUMB;
        let high = (room * room / all).max(least).min(room);
        let y = rect.y.0 + (room - high) * (over / (all - room)).clamp(0.0, 1.0);
        let end = rect.right().0 + self.room_after(b, rect);
        let at = LpRect::new(Lp(end - side - wide), Lp(y), Lp(wide), Lp(high));
        let mut ink = self.theme.colour(Token::Fg);
        ink.a = if self.theme.current_rings() {
            THUMB_ALPHA_HC
        } else {
            THUMB_ALPHA
        };
        self.push(Prim::Quad {
            id: n.key.item(230),
            rect: at.to_px(self.scale).intersect(&clip),
            radius: Lp(round).to_px_f32(self.scale),
            fill: ink.to_argb(),
        });
    }

    /// The holders between K and B (a `when`, an `each`, an item whose blocks B laid out as its own) cover K's place:
    /// each has the box around what it holds, so a point on K is a point in them.
    fn cover(&mut self, b: BlockId, k: BlockId) {
        let Some(LayoutPlaced { rect: r, .. }) = self.lay.placed.get(&k).copied() else {
            return;
        };
        let mut at = self.tree.get(k).and_then(|n| n.parent);
        while let Some(p) = at.filter(|p| *p != b) {
            let rect = self.lay.placed.get(&p).map_or(r, |old| {
                let o = old.rect;
                let (x, y) = (o.x.0.min(r.x.0), o.y.0.min(r.y.0));
                let right = (o.x.0 + o.w.0).max(r.x.0 + r.w.0);
                let bottom = (o.y.0 + o.h.0).max(r.y.0 + r.h.0);
                LpRect::new(Lp(x), Lp(y), Lp(right - x), Lp(bottom - y))
            });
            self.lay.placed.insert(
                p,
                LayoutPlaced {
                    rect,
                    baseline: None,
                },
            );
            at = self.tree.get(p).and_then(|n| n.parent);
        }
    }

    /// Whether B, or a block above it, is disabled.
    fn disabled(&self, b: BlockId) -> bool {
        self.above(b, |n, _| n.mods.disabled)
    }

    /// Whether B, or a block above it, is dimmed.
    fn dimmed(&self, b: BlockId) -> bool {
        self.above(b, |n, _| n.mods.dim)
    }

    /// Whether B, or a block above it, is stale.
    fn staled(&self, b: BlockId) -> bool {
        self.above(b, |n, _| n.mods.stale)
    }

    /// Whether B, or a block above it, is drawn on a selection's surface.
    fn selected_under(&self, b: BlockId) -> bool {
        use crate::kit::State;
        self.above(b, |n, id| {
            self.selected.contains_key(&id)
                || matches!(
                    n.mods.shows,
                    Some(State::Selected | State::SelectedQuiet | State::MenuHover | State::MenuOn)
                )
                || (self.focus == Some(id) && n.mods.press.is_some())
        })
    }

    /// Whether F holds for B or a block above it.
    fn above(&self, b: BlockId, f: impl Fn(&crate::block::Node, BlockId) -> bool) -> bool {
        std::iter::successors(Some(b), |x| self.tree.get(*x).and_then(|n| n.parent))
            .any(|x| self.tree.get(x).is_some_and(|n| f(n, x)))
    }

    /// Block B's items at R (device px), inside CLIP; TEXT is what it shows, and LINES that text as the layout broke it,
    /// when it wraps; PIECES is the same for a text of several looks.
    fn items(
        &mut self,
        b2: &saman::Blocking,
        b: BlockId,
        r: Rect,
        clip: Rect,
        (text, lines, pieces): (&str, &[String], &[Vec<Piece>]),
    ) -> villa::Result<()> {
        let tree = self.tree;
        let Some(n) = tree.get(b) else {
            return Ok(());
        };
        if tree.unseen(b) {
            return Ok(());
        }
        let (t, s) = (self.theme, self.scale);
        let name = n.key;
        // a block's own surface and ring (a chip, a tab, a search box)
        let radius = n.mods.round.map_or(0.0, |r| t.metric(r).to_px_f32(s));
        // a card draws its own surface (the `fill` option replaces the level's colour)
        let own = !matches!(n.kind, Kind::Card(_));
        // a surface with a square lower edge is the round one, taller than the block and cut at its edge
        let top = n.mods.round_top.map(|v| Lp(v).to_px_f32(s));
        let shape = top.map_or((r, radius), |round| {
            let below = round.ceil() as i32 + hairline(s) as i32;
            (Rect::new(Px(r.x), Px(r.y), Px(r.w), Px(r.h + below)), round)
        });
        let strong = n.mods.fill_current.filter(|_| t.current_rings());
        let filled = strong.or(n.mods.fill).filter(|_| own);
        // a surface at the corner of its card is round there, as the card is: it would lie over the card's own corner
        let cornered = filled.and_then(|_| self.in_corner(shape));
        let shape = cornered.unwrap_or(shape);
        if top.is_some() || cornered.is_some() {
            self.push(Prim::Clip {
                id: name.item(13),
                rect: r.intersect(&clip),
            });
        }
        if let Some(fill) = filled {
            let (rect, radius) = shape;
            let fill = t.colour(fill).to_argb();
            self.push(match n.mods.gradient {
                Some(to) => Prim::GradQuad {
                    id: name.item(3),
                    rect,
                    radius,
                    axis: Axis::H,
                    stops: [(0.0, fill), (1.0, t.colour(to).to_argb())],
                },
                None => Prim::Quad {
                    id: name.item(3),
                    rect,
                    radius,
                    fill,
                },
            });
        }
        if top.is_some()
            && let Some(ring) = n.mods.ring.filter(|_| own)
        {
            let (rect, radius) = shape;
            self.push(Prim::Ring {
                id: name.item(4),
                rect,
                radius,
                width: hairline(s),
                argb: t.colour(ring).to_argb(),
            });
        }
        if top.is_some() || cornered.is_some() {
            self.push(Prim::Unclip { id: name.item(14) });
        }
        if let Some(mark) = n.mods.mark_top {
            let inset = Lp(10.0).to_px(s).0;
            self.push(Prim::Quad {
                // past the sub ids of a wrapped text's lines
                id: name.item(220),
                rect: Rect::new(
                    Px(r.x + inset),
                    Px(r.y),
                    Px((r.w - 2 * inset).max(0)),
                    Px(Lp(2.0).to_px(s).0.max(1)),
                ),
                radius: Lp(1.0).to_px_f32(s),
                fill: t.colour(mark).to_argb(),
            });
        }
        if let Some(rule) = n.mods.rule_below {
            let line = hairline(s) as i32;
            self.push(Prim::Quad {
                id: name.item(15),
                rect: Rect::new(Px(r.x), Px(r.y + r.h - line), Px(r.w), Px(line)),
                radius: 0.0,
                fill: t.colour(rule).to_argb(),
            });
        }
        // the focus state, one for every list and every block that takes the focus: the selected row of a list has a surface
        // (the quiet one; the selection's own while its list has the focus, with the focus ring), and a focused block that
        // is no list or view (a row with a `press`, a button, a field) has the ring (and the selection's surface when it is
        // a row that runs something)
        let shown = n.mods.shows.map(|state| match state {
            crate::kit::State::Hover => (Some(Token::Hover), false),
            crate::kit::State::Selected => (Some(Token::Sel), true),
            crate::kit::State::SelectedQuiet => (Some(Token::SelQuiet), false),
            crate::kit::State::Focus => (None, true),
            crate::kit::State::MenuHover => (Some(Token::Sel), false),
            crate::kit::State::MenuOn => (Some(Token::Sel), true),
        });
        let menu_hover = n.mods.shows == Some(crate::kit::State::MenuHover);
        // a row of a menu stands inside the menu's round corner: its own is smaller
        let state_radius = if menu_hover || n.mods.shows == Some(crate::kit::State::MenuOn) {
            Token::RChip
        } else {
            Token::RBtn
        };
        let state_radius = t.metric(state_radius).to_px_f32(s);
        // a button draws its own states (its surface would cover these)
        let button = matches!(n.kind, Kind::Button { .. });
        let (surface, ring) = shown.unwrap_or_else(|| match self.selected.get(&b) {
            // the thing whose menu is open looks the same, whether it is selected, has the keys, or none of the two
            _ if self.menu_on == Some(b) => (Some(Token::SelQuiet), false),
            Some(true) => (Some(Token::Sel), true),
            Some(false) => (Some(Token::SelQuiet), false),
            None if self.focus == Some(b)
                && !matches!(
                    n.kind,
                    Kind::Each { .. } | Kind::View(_) | Kind::Input { .. }
                ) =>
            {
                (n.mods.press.is_some().then_some(Token::Sel), true)
            }
            // a selection's surface is stronger than hover, so a selected block has no hover surface
            None => ((self.hover == Some(b)).then_some(Token::Hover), false),
        });
        let (surface, ring) = if button || n.mods.control.is_some() {
            (None, false)
        } else {
            (surface, ring)
        };
        let off = self.disabled(b);
        if let Some(what) = n.mods.control {
            self.control(b, name, what, r, off);
        }
        let selected = self.selected_under(b);
        let hc = t.current_rings();
        // on a selection, high contrast has one ink (the selection's own), for a dimmed text too
        // (what stands on a surface of its own would go into it)
        self.dim = self.dimmed(b) && !(hc && selected) && !n.mods.own_ink;
        self.stale = self.staled(b);
        // a key hint on a selection is muted, not subtle
        let ink = |colour: Token| match colour {
            _ if off && !n.mods.why => Token::Disabled,
            // it stands on a surface of its own, also in a row that is selected: a key, or the sign of a writer
            Token::OnAccent | Token::Editor => colour,
            c if n.mods.own_ink => c,
            _ if selected && (hc || n.mods.strong_selected) => Token::Fg,
            Token::Subtle if selected && matches!(n.kind, Kind::Text { .. }) => Token::Muted,
            c => c,
        };
        if let Some(fill) = surface {
            self.push(Prim::Quad {
                id: name.item(7),
                rect: r,
                radius: state_radius,
                fill: t.colour(fill).to_argb(),
            });
        }
        if let Some(mark) = n.mods.mark_left {
            let wide = Lp(2.0).to_px(s).0.max(1);
            // the left piece of a ring, so that the line is round where the row is
            self.push(Prim::Clip {
                id: name.item(221),
                rect: Rect::new(Px(r.x), Px(r.y), Px(wide), Px(r.h)).intersect(&clip),
            });
            self.push(Prim::Ring {
                id: name.item(222),
                rect: r,
                radius: state_radius,
                width: u32::try_from(wide).unwrap_or(1),
                argb: t.colour(mark).to_argb(),
            });
            self.push(Prim::Unclip { id: name.item(223) });
        }
        // the pointer's row and the keys' row have one surface: in high contrast the pointer's has a ring of its own; and
        // the thing whose menu is open has it in each theme
        let menu_on = self.menu_on == Some(b) && surface == Some(Token::SelQuiet);
        if menu_on || (menu_hover && hc) {
            self.push(Prim::Ring {
                id: name.item(12),
                rect: r,
                radius: state_radius,
                width: hairline(s),
                argb: t.colour(Token::BorderStrong).to_argb(),
            });
        }
        // a quiet selection has the theme's ring too, where the theme's is not clear (high contrast)
        let edge = t.colour(Token::SelQuietRing).to_argb();
        if surface == Some(Token::SelQuiet) && edge >> 24 != 0 && !menu_on {
            self.push(Prim::Ring {
                id: name.item(12),
                rect: r,
                radius: t.metric(Token::RBtn).to_px_f32(s),
                width: hairline(s),
                argb: edge,
            });
        }
        // a block's ring lies over its state surface: a surface drawn later would cover it (a button draws its own ring)
        // a field's box shows the focus of the field in it, also a box that has no ring at rest
        let within =
            n.mods.focus_within && self.focus.is_some_and(|f| self.above(f, |_, id| id == b));
        let rest = n.mods.ring.or(within.then_some(Token::Focus));
        if let Some(ring) = rest.filter(|_| own && top.is_none()) {
            // a box that has a ring at rest too, in a theme with rings only: another colour alone is too weak a sign
            let strong = within && hc && n.mods.ring_current;
            let width = n.mods.ring_width.or(strong.then_some(2.0));
            let width = width.map_or(hairline(s), |w| {
                u32::try_from(Lp(w).to_px(s).0.max(1)).unwrap_or(1)
            });
            let argb = t.colour(if within { Token::Focus } else { ring }).to_argb();
            self.push(if n.mods.lifted {
                control::cap_line(name.item(4), r, radius, width, argb)
            } else {
                Prim::Ring {
                    id: name.item(4),
                    rect: r,
                    radius,
                    width,
                    argb,
                }
            });
            // the look's soft line outside a field that has the keys; high contrast has the ring alone
            if within && !hc {
                let wide = Lp(2.0).to_px(s).0;
                self.push(Prim::Ring {
                    id: name.item(10),
                    rect: Rect::new(
                        Px(r.x - wide),
                        Px(r.y - wide),
                        Px(r.w + 2 * wide),
                        Px(r.h + 2 * wide),
                    ),
                    radius: radius + wide as f32,
                    width: u32::try_from(wide).unwrap_or(1),
                    argb: t.colour(Token::AccentTint).to_argb(),
                });
            }
        }
        // the look's `currentColor` ring on a tinted item: the block's own colour, in a theme that has such rings; it
        // would lie over the ring of the keys
        if n.mods.ring_current && own && t.current_rings() && !within {
            let (_, text) = text_style(n.mods.style, false);
            self.push(Prim::Ring {
                id: name.item(6),
                rect: r,
                radius,
                width: hairline(s),
                argb: t.colour(n.mods.colour.unwrap_or(text)).to_argb(),
            });
        }
        if ring {
            self.push(Prim::Ring {
                id: name.item(8),
                rect: r,
                radius: state_radius,
                width: hairline(s),
                argb: t.colour(Token::Focus).to_argb(),
            });
        }
        // the hover link's blocks lie under their content
        if self.linked.contains(&b) {
            self.push(Prim::Ring {
                id: name.item(5),
                rect: r,
                radius,
                width: hairline(s) * 2,
                argb: t.colour(Token::Accent).to_argb(),
            });
        }
        match &n.kind {
            Kind::Card(level) => {
                let (shadow, blur, fall, ring) = match level {
                    Level::Modal => (
                        Token::ShModal,
                        Token::ShModalBlur,
                        Token::ShModalY,
                        Token::ShModalRing,
                    ),
                    Level::Overlay => (
                        Token::ShPop,
                        Token::ShPopBlur,
                        Token::ShPopY,
                        Token::ShPopRing,
                    ),
                    _ => (
                        Token::ShCard,
                        Token::ShCardBlur,
                        Token::ShCardY,
                        Token::ShCardRing,
                    ),
                };
                let radius = t.metric(n.mods.round.unwrap_or(corner(*level)));
                let radius = radius.to_px_f32(s);
                // a card's hairline lies outside it (the look's `box-shadow: 0 0 0 1px`): what it holds goes to its edge.
                // A modal's ring is as wide as the theme says (two in high contrast)
                let wide = if *level == Level::Modal {
                    u32::try_from(t.metric(Token::ShModalRingW).to_px(s).0.max(1)).unwrap_or(1)
                } else {
                    hairline(s)
                };
                let line = wide as i32;
                let out = Rect::new(
                    Px(r.x - line),
                    Px(r.y - line),
                    Px(r.w + 2 * line),
                    Px(r.h + 2 * line),
                );
                let round = radius + wide as f32;
                let raised = *level != Level::InBuffer;
                if raised {
                    self.push(Prim::Shadow {
                        id: name.item(0),
                        rect: r,
                        radius,
                        blur: t.metric(blur).to_px_f32(s),
                        offset: (0.0, t.metric(fall).to_px_f32(s)),
                        spread: 0.0,
                        argb: t.colour(shadow).to_argb(),
                    });
                }
                self.push(Prim::Quad {
                    id: name.item(1),
                    rect: r,
                    radius,
                    fill: t.colour(n.mods.fill.unwrap_or(level.surface())).to_argb(),
                });
                if raised {
                    self.push(Prim::Ring {
                        id: name.item(2),
                        rect: out,
                        radius: round,
                        width: wide,
                        argb: t.colour(ring).to_argb(),
                    });
                }
                // a card's own `ring` (a focus ring) lies over its surface
                if let Some(own_ring) = n.mods.ring {
                    self.push(Prim::Ring {
                        id: name.item(4),
                        rect: out,
                        radius: round,
                        width: hairline(s),
                        argb: t.colour(own_ring).to_argb(),
                    });
                }
            }
            Kind::Text { .. } if n.mods.cells.is_some() => {
                if let Some(cells) = n.mods.cells.clone() {
                    self.cells(b2, name, Placed { r, clip }, &cells)?;
                }
            }
            Kind::Text { .. } if n.mods.rich.is_some() => {
                let looks = |look| {
                    let (role, colour) = ink_style(n.mods.style, look);
                    let own = n.mods.colour.filter(|_| look == Ink::Plain);
                    (role, ink(own.unwrap_or(colour)))
                };
                let line = n.mods.line_high.map(|l| l.to_px(s).0);
                let words = n.mods.part.map(|_| {
                    let runs = n.mods.rich.as_deref().unwrap_or_default().iter();
                    let words: String = runs.map(|(_, words)| words.as_str()).collect();
                    (b, words)
                });
                let lines = (pieces, line);
                self.rich(b2, name, Placed { r, clip }, lines, looks, words)?;
            }
            Kind::Text { heading, .. } => {
                let (role, colour) = text_style(n.mods.style, *heading);
                let style = (role, ink(n.mods.colour.unwrap_or(colour)));
                if n.mods.wrap {
                    let line = self.fonts.metrics(b2, role, s).line_height.0;
                    // the sub ids 16.. are the lines'; a text of more lines than the ids hold shows the first
                    for (i, words) in (0u8..200).zip(lines) {
                        let y = r.y + i32::from(i) * line;
                        let at = Placed {
                            r: Rect { y, h: line, ..r },
                            clip,
                        };
                        self.text(b2, name.item(16 + i), style, words, at, 0)?;
                    }
                } else if n.mods.cut
                    && self.cache.get(b2, self.fonts, role, text, None, s).width() > r.w + 1
                {
                    // a text its row made narrower than its words ends in an ellipsis; "narrower" is by the width the
                    // cached shaped line has, not by the sum of the rounded glyph advances
                    let cut = match n.mods.cut_at {
                        Cut::End => ellipsize,
                        Cut::Middle => ellipsize_middle,
                        Cut::Folder => ellipsize_folder,
                    };
                    let words = cut(b2, self.fonts, role, text, r.w, s);
                    self.found_text(b2, b, style, &words, Placed { r, clip })?;
                } else {
                    self.found_text(b2, b, style, text, Placed { r, clip })?;
                }
                if n.mods.struck {
                    let wide = self
                        .cache
                        .get(b2, self.fonts, role, text, None, s)
                        .width()
                        .min(r.w);
                    let line = hairline(s) as i32;
                    self.push(Prim::Quad {
                        id: name.item(9),
                        rect: Rect::new(Px(r.x), Px(r.y + r.h / 2), Px(wide), Px(line))
                            .intersect(&clip),
                        radius: 0.0,
                        fill: self.ink(style.1),
                    });
                }
            }
            Kind::Icon(_) => {
                let size = match n.mods.width {
                    Some(Size::Fixed(w)) => w.0,
                    _ => ICON,
                };
                let colour = n.mods.colour.unwrap_or(Token::Subtle);
                // a picture has no clip of its own: one that the edge of its list cuts gets it here
                let cut = r.intersect(&clip) != r;
                if cut {
                    self.push(Prim::Clip {
                        id: name.item(24),
                        rect: r.intersect(&clip),
                    });
                }
                self.icon(name.item(0), text, size, r, ink(colour));
                if cut {
                    self.push(Prim::Unclip { id: name.item(25) });
                }
            }
            Kind::Button { icon, .. } => {
                // the look's button: a quiet surface with a hairline ring; the primary one the accent; an icon button
                // and a flat one no surface; hover is the hover surface; focus two px inside, one px of editor in it
                let hovered = !off
                    && (self.hover == Some(b) || n.mods.shows == Some(crate::kit::State::Hover));
                let focused =
                    self.focus == Some(b) || n.mods.shows == Some(crate::kit::State::Focus);
                let primary = n.mods.primary && !off;
                // the main button that is off has no surface: a quiet ring and words that can still be read
                let main_off = n.mods.primary && off;
                let quiet = n.mods.quiet;
                let plain = icon.is_some() || n.mods.flat;
                let bare = plain || quiet;
                // high contrast has no tint: there a line says that the quiet button is a button
                let lined = !quiet || (hc && !plain);
                let (surface, fg) = if primary {
                    (Some(Token::AccentFill), Token::OnAccent)
                } else if n.mods.danger && !off {
                    (Some(Token::Error), Token::Editor)
                } else if main_off && hc {
                    // the subtle words of high contrast are near its full ones, and its disabled ones can be read
                    (None, Token::Disabled)
                } else if main_off {
                    (None, Token::Subtle)
                } else if hovered {
                    (Some(Token::Hover), Token::Fg)
                } else if bare {
                    let fg = if icon.is_some() {
                        Token::Subtle
                    } else {
                        Token::Muted
                    };
                    (None, fg)
                } else {
                    (Some(Token::Control), Token::Fg)
                };
                let fg = if main_off {
                    fg
                } else {
                    ink(n.mods.colour.unwrap_or(fg))
                };
                let radius = t.metric(Token::RBtn).to_px_f32(s);
                if let Some(surface) = surface {
                    self.push(Prim::Quad {
                        id: name.item(0),
                        rect: r,
                        radius,
                        fill: t.colour(surface).to_argb(),
                    });
                }
                // the hover's surface is near the button's own in a dark theme: a strong ring says where the pointer is
                if lined && (hovered || !(primary || plain || n.mods.danger)) {
                    let ring = if hovered {
                        Token::BorderStrong
                    } else if main_off && hc {
                        Token::BorderSubtle
                    } else {
                        Token::Border
                    };
                    self.push(Prim::Ring {
                        id: name.item(2),
                        rect: r,
                        radius,
                        width: hairline(s),
                        argb: t.colour(ring).to_argb(),
                    });
                }
                if focused {
                    for (id, width, colour) in [(9, 3, Token::Editor), (10, 2, Token::Focus)] {
                        self.push(Prim::Ring {
                            id: name.item(id),
                            rect: r,
                            radius,
                            width: hairline(s) * width,
                            argb: t.colour(colour).to_argb(),
                        });
                    }
                }
                match icon {
                    // nothing, or a dot, in the button's place until the pointer is on what the button is in, or the
                    // keys are on it
                    Some(_)
                        if (n.mods.rest_dot || n.mods.rest_hidden)
                            && !hovered
                            && !focused
                            && !self.above(b, |_, id| self.hover == Some(id)) =>
                    {
                        if !n.mods.rest_dot {
                            return Ok(());
                        }
                        let side = Lp(crate::kit::size::DOT).to_px(s).0;
                        self.push(Prim::Quad {
                            id: name.item(1),
                            rect: Rect::new(
                                Px(r.x + (r.w - side) / 2),
                                Px(r.y + (r.h - side) / 2),
                                Px(side),
                                Px(side),
                            ),
                            radius: side as f32 / 2.0,
                            fill: self.ink(ink(Token::Muted)),
                        });
                    }
                    Some(i) => {
                        let side = n.mods.glyph.unwrap_or(ICON);
                        self.icon(name.item(1), i.0, side, r, fg);
                        if let Some(words) = n.mods.badge.as_deref() {
                            self.badge(b2, name, words, Placed { r, clip })?;
                        }
                    }
                    None => self.button_words(b2, n, fg, text, Placed { r, clip })?,
                }
            }
            Kind::Input { .. } => {
                let focused = self.focus == Some(b);
                // a box around a plain field may show its focus already
                let boxed = self.above(b, |m, _| m.mods.focus_within && m.mods.ring.is_some());
                // the field that is the head of its card has none, in any theme: the caret and the line under it are
                // the sign
                let ringed = !n.mods.head && (!n.mods.plain || (focused && !boxed));
                if ringed {
                    self.push(Prim::Ring {
                        id: name.item(0),
                        rect: r,
                        radius: t.metric(Token::RBtn).to_px_f32(s),
                        width: hairline(s),
                        // the field that has the focus has the focus ring
                        argb: t
                            .colour(if focused { Token::Focus } else { Token::Border })
                            .to_argb(),
                    });
                }
                let pad = match (n.mods.plain, boxed) {
                    // the box around a plain field has the room
                    (true, true) => 0.0,
                    (true, false) => PAD / 2.0,
                    // a field with a box of its own has the room of the look's field
                    (false, _) => PAD,
                };
                let pad = Lp(pad).to_px(s).0;
                // the letters, and the caret: how wide and how high it is
                let (role, thin, tall) = if n.mods.large {
                    let (wide, high) = crate::kit::size::LARGE_CARET;
                    (TextRole::Field, Lp(wide).to_px(s).0, Lp(high).to_px(s).0)
                } else {
                    let line = self.fonts.metrics(b2, TextRole::Ui, s).line_height;
                    (TextRole::Ui, hairline(s) as i32, line.0)
                };
                // the value, with the text that the input method still composes at the cursor
                let cut = self
                    .edits
                    .get(&b)
                    .map_or_else(|| crate::line::Cut::at(text.len()), |x| x.cut(text));
                let composed = self.preedit;
                let preedit = composed.get(&b).map(|(text, _)| text);
                // where the input method's caret stands in it; none when it hides the caret
                let at_caret = composed.get(&b).map(|(_, caret)| *caret);
                let from = cut.range().start;
                let shown = preedit.map_or_else(
                    || std::borrow::Cow::Borrowed(text),
                    |p| {
                        let after = &text[cut.range().end..];
                        std::borrow::Cow::Owned(format!("{}{p}{after}", &text[..from]))
                    },
                );
                // a password shows a dot for each of its characters
                let typed = n.mods.secret.then(|| shown.clone());
                let shown = typed.as_deref().map_or(shown, |t| {
                    std::borrow::Cow::Owned("\u{2022}".repeat(t.chars().count()))
                });
                let xs = if shown.is_empty() {
                    vec![(0, 0)]
                } else {
                    let run = self
                        .cache
                        .get(b2, self.fonts, role, &shown, None, self.scale);
                    caret_xs(&shown, &run.glyphs, run.width())
                };
                // the places of the dots, as places of the text
                let xs: Vec<(usize, i32)> = match typed.as_deref() {
                    Some(t) => {
                        let ends = t.char_indices().map(|(i, _)| i).chain([t.len()]);
                        ends.zip(xs).map(|(i, (_, x))| (i, x)).collect()
                    }
                    None => xs,
                };
                let x_of = |at: usize| {
                    xs.iter()
                        .find(|(i, _)| *i >= at)
                        .or(xs.last())
                        .map_or(0, |(_, x)| *x)
                };
                let caret_at = match at_caret {
                    None => Some(x_of(cut.head)),
                    Some(at) => at.map(|at| x_of(from + at)),
                };
                // where the caret is, or would be: a composed text's end when the input method hides it
                let shows = caret_at.unwrap_or_else(|| x_of(shown.len()));
                // a text longer than the field moves to the left, so that the caret shows
                let moved = if focused {
                    (pad + shows + thin - r.w).max(0)
                } else {
                    0
                };
                if preedit.is_none() {
                    let per = s.effective();
                    let stops = xs
                        .iter()
                        .map(|(i, x)| (*i, Lp((r.x + pad + x - moved) as f32 / per)))
                        .collect();
                    self.lay.stops.insert(b, stops);
                }
                let at = Placed {
                    r: Rect::new(Px(r.x - moved), Px(r.y), Px(r.w + moved), Px(r.h)),
                    clip: clip.intersect(&r),
                };
                // what is selected has the surface of a selection behind it, as in a text that has the keys
                if focused && preedit.is_none() && !cut.is_empty() {
                    let h = tall.max(thin);
                    let (a, z) = (x_of(cut.range().start), x_of(cut.range().end));
                    let under = Rect::new(
                        Px(r.x + pad + a.min(z) - moved),
                        Px(r.y + (r.h - h) / 2),
                        Px((z - a).abs()),
                        Px(h),
                    );
                    self.push(Prim::Quad {
                        id: name.item(3),
                        rect: under.intersect(&r.intersect(&clip)),
                        radius: 0.0,
                        fill: t.colour(Token::Sel).to_argb(),
                    });
                }
                match n.mods.hint.as_deref() {
                    Some(hint) if shown.is_empty() => {
                        let (role, from) = if n.mods.hint_end {
                            let role = TextRole::Small;
                            let words = self.cache.get(b2, self.fonts, role, hint, None, s);
                            (role, (r.w - pad - words.width()).max(pad))
                        } else {
                            // the caret stands at the start of the field, and the hint after it: with more room in the
                            // head of a card
                            let room = match (focused, n.mods.head) {
                                (true, true) => crate::kit::size::S2,
                                (true, false) => crate::kit::size::S1,
                                (false, _) => 0.0,
                            };
                            (role, pad + Lp(room).to_px(s).0)
                        };
                        let at = Placed { r, clip };
                        self.text(b2, name.item(1), (role, Token::Subtle), hint, at, from)?;
                    }
                    _ => self.text(b2, name.item(1), (role, Token::Fg), &shown, at, pad)?,
                }
                // the look's `.pre`: a thin underline in the text's colour, 3 px under the baseline
                if let Some(p) = preedit {
                    let m = self.fonts.metrics(b2, role, self.scale);
                    let baseline = r.y + (r.h + m.ascent.0 - m.descent.0) / 2;
                    let (a, z) = (x_of(from), x_of(from + p.len()));
                    self.push(Prim::Quad {
                        id: name.item(2),
                        rect: Rect::new(
                            Px(r.x + pad + a.min(z) - moved),
                            Px(baseline + Lp(3.0).to_px(s).0),
                            Px((z - a).abs()),
                            Px(hairline(s) as i32),
                        )
                        .intersect(&r.intersect(&clip)),
                        radius: 0.0,
                        fill: t.colour(Token::Fg).to_argb(),
                    });
                }
                // the caret
                if focused {
                    let x = (r.x + pad + shows - moved).min(r.x + r.w - thin);
                    let y = r.y + (r.h - tall) / 2;
                    let caret = Rect::new(Px(x), Px(y), Px(thin), Px(tall));
                    // the input method's window stands at it, also when it hides the caret
                    self.caret = Some((b, caret));
                    if caret_at.is_some() {
                        self.push(Prim::Quad {
                            id: name.item(13),
                            rect: caret,
                            radius: 0.0,
                            fill: t.colour(Token::Fg).to_argb(),
                        });
                    }
                }
            }
            Kind::Canvas { .. } => self.canvas(b2, b, r, clip)?,
            Kind::Picture(_) => self.picture(name.item(0), b, r, clip),
            Kind::View(_) => self.view(b2, b, r, clip)?,
            Kind::Minimap { view } => self.minimap(b2, b, *view, r, clip)?,
            _ => {}
        }
        Ok(())
    }

    /// Canvas B's shapes at R (device px), clipped to R inside CLIP: a rectangle and a circle are quads, a line a path
    /// one hairline wide, a path a filled path, a text one run. Each shape is an item of its own (the 254th and later
    /// share the last id: the damage compares an id's items together). A shape being dragged is drawn again on a layer
    /// of its own, at the drag's offset: moving it moves the layer, never its pixels.
    fn canvas(
        &mut self,
        b2: &saman::Blocking,
        b: BlockId,
        r: Rect,
        clip: Rect,
    ) -> villa::Result<()> {
        let (Some(n), Some(shapes)) = (self.tree.get(b), self.lay.shapes.get(&b).cloned()) else {
            return Ok(());
        };
        let name = n.key;
        let inner = r.intersect(&clip);
        self.push(Prim::Clip {
            id: name.item(0),
            rect: inner,
        });
        for (i, shape) in shapes.iter().enumerate() {
            let id = name.item(u8::try_from(i + 1).unwrap_or(254).min(254));
            if let Some(p) = self.shape(b2, shape, id, r, inner)? {
                self.push(p);
            }
        }
        self.push(Prim::Unclip { id: name.item(255) });
        if let Some(d) = self.drag.filter(|d| d.canvas == b)
            && let Some(shape) = shapes.get(d.index)
            && let Some(p) = self.shape(b2, shape, name.item(1), r, r)?
        {
            let s = self.scale;
            let dx = Lp(d.to.0.0 - d.from.0.0).to_px(s).0;
            let dy = Lp(d.to.1.0 - d.from.1.0).to_px(s).0;
            self.floats.push((b, vec![p], (dx, dy)));
        }
        Ok(())
    }

    /// SHAPE's item as ID, the canvas at R (device px), clipped to CLIP (its text's).
    fn shape(
        &mut self,
        b: &saman::Blocking,
        shape: &crate::spatial::ShapeSpec,
        id: u64,
        r: Rect,
        clip: Rect,
    ) -> villa::Result<Option<Prim>> {
        let (t, s) = (self.theme, self.scale);
        let at = |p: (Lp, Lp)| (r.x as f32 + p.0.to_px_f32(s), r.y as f32 + p.1.to_px_f32(s));
        let rect = |x: Lp, y: Lp, w: Lp, h: Lp| {
            LpRect::new(x, y, w, h).to_px(s).translate(Px(r.x), Px(r.y))
        };
        let token = shape.token.unwrap_or(Token::Fg);
        let fill = t.colour(token).to_argb();
        Ok(Some(match shape.geom.clone() {
            Geom::Text(p, text) => {
                let (x, y) = at(p);
                let h = self.fonts.metrics(b, TextRole::Ui, s).line_height.0;
                let (x, y) = (x.round() as i32, y.round() as i32);
                let tr = Rect::new(Px(x), Px(y), Px((r.x + r.w - x).max(0)), Px(h));
                return self.text_prim(
                    b,
                    id,
                    (TextRole::Ui, token),
                    &text,
                    Placed { r: tr, clip },
                    0,
                );
            }
            Geom::Path(p) => Prim::Path {
                id,
                path: Arc::new(Path {
                    contours: p
                        .contours
                        .iter()
                        .map(|c| c.iter().map(|q| at((Lp(q.0), Lp(q.1)))).collect())
                        .collect(),
                }),
                fill,
            },
            Geom::Rect((x, y), (w, h)) => Prim::Quad {
                id,
                rect: rect(x, y, w, h),
                radius: 0.0,
                fill,
            },
            Geom::Circle((cx, cy), rad) => Prim::Quad {
                id,
                rect: rect(
                    Lp(cx.0 - rad.0),
                    Lp(cy.0 - rad.0),
                    Lp(2.0 * rad.0),
                    Lp(2.0 * rad.0),
                ),
                radius: rad.to_px_f32(s),
                fill,
            },
            Geom::Line(a, z) => Prim::Path {
                id,
                path: Arc::new(Path::stroke_line(
                    at(a),
                    at(z),
                    HAIRLINE.to_px_f32(s).max(1.0),
                )),
                fill,
            },
        }))
    }

    /// The LINES of a text of several looks as the items of block NAME, each piece in what LOOKS gives for its look. Code
    /// has a surface of its own under it. HIGH: how high a line is, when its letters do not say it. WORDS: the block and its
    /// whole text, when it can be selected: where its letters are is noted, and what is selected has the selection's surface.
    fn rich(
        &mut self,
        b: &saman::Blocking,
        name: crate::block::BlockName,
        Placed { r, clip }: Placed,
        (lines, high): (&[Vec<Piece>], Option<i32>),
        looks: impl Fn(Ink) -> (TextRole, Token),
        words: Option<(BlockId, String)>,
    ) -> villa::Result<()> {
        let (t, s) = (self.theme, self.scale);
        let own = self.fonts.metrics(b, looks(Ink::Plain).0, s).line_height.0;
        let line = high.unwrap_or(own);
        let pad = Lp(CODE_PAD).to_px(s).0;
        let marked = words.as_ref().and_then(|w| self.words.get(&w.0)).copied();
        let mut letters: Vec<Letters> = Vec::new();
        for (row, pieces) in (0u64..).zip(lines) {
            let y = r.y + i32::try_from(row).unwrap_or(i32::MAX / line.max(1)) * line;
            let mut mark = None;
            if let Some((_, words)) = &words {
                // (a line of no letters starts after the one before it)
                let end = letters.last().map_or(0, |(first, edges)| {
                    edges.last().map_or(*first, |e| e.1).max(*first) + 1
                });
                let first = pieces.first().map_or(end, |p| p.at);
                let near = y + 2 * line > clip.y && y < clip.y + clip.h + line;
                let edges = if near {
                    self.letters(b, pieces, words, &looks)
                } else {
                    // out of view only its end is known
                    let end = pieces.last().map(|p| (p.x + p.w, end_of(p, words)));
                    end.into_iter().collect()
                };
                mark = marked.and_then(|m| marked_in((first, &edges), m));
                let eff = s.effective();
                let edges = edges.into_iter().map(|(x, at)| (x / eff, at)).collect();
                letters.push((first, edges));
            }
            if y + line <= clip.y || y >= clip.y + clip.h {
                continue;
            }
            for (i, piece) in (0u64..).zip(pieces) {
                if piece.ink == Ink::Code {
                    let x = r.x + piece.x.round() as i32;
                    let wide = piece.w.ceil() as i32;
                    let m = self.fonts.metrics(b, TextRole::SmallCode, s);
                    let high = m.ascent.0 + m.descent.0 + Lp(2.0).to_px(s).0;
                    self.push(Prim::Quad {
                        id: crate::view::piece_id(name, row, i, 1),
                        rect: Rect::new(Px(x), Px(y + (line - high) / 2), Px(wide), Px(high)),
                        radius: t.metric(Token::RChip).to_px_f32(s),
                        fill: t.colour(Token::Control).to_argb(),
                    });
                }
            }
            if let (Some((from, to, on)), Some((_, _, has))) = (mark, marked) {
                let (from, to) = (from.floor() as i32, to.ceil() as i32);
                // it goes on in the next line: a part of a blank after the letters says so
                let more = if on { Lp(4.0).to_px(s).0 } else { 0 };
                let colour = if has { Token::Sel } else { Token::SelQuiet };
                self.push(Prim::Quad {
                    id: crate::view::piece_id(name, row, 0xff, 2),
                    rect: Rect::new(Px(r.x + from), Px(y), Px(to - from + more), Px(line)),
                    radius: Lp(2.0).to_px_f32(s),
                    fill: t.colour(colour).to_argb(),
                });
            }
            for (i, piece) in (0u64..).zip(pieces) {
                let x = r.x + piece.x.round() as i32;
                let wide = piece.w.ceil() as i32;
                let at = Rect::new(Px(x), Px(y), Px(wide), Px(line));
                let inset = if piece.ink == Ink::Code { pad } else { 0 };
                // the edge of the last letter is not cut where its width was rounded
                let r = Rect {
                    w: at.w + hairline(s) as i32,
                    ..at
                };
                self.text(
                    b,
                    crate::view::piece_id(name, row, i, 0),
                    looks(piece.ink),
                    &piece.text,
                    Placed { r, clip },
                    inset,
                )?;
            }
        }
        if let Some((block, _)) = words {
            let line = line as f32 / s.effective();
            let lines = letters;
            self.lay.words.insert(block, Words { line, lines });
        }
        Ok(())
    }

    /// Where the letters of the line PIECES of the text WORDS start (device px), each with its byte, and the end of the last
    /// one.
    fn letters(
        &mut self,
        b: &saman::Blocking,
        pieces: &[Piece],
        words: &str,
        looks: &impl Fn(Ink) -> (TextRole, Token),
    ) -> Vec<(f32, usize)> {
        let s = self.scale;
        let pad = Lp(CODE_PAD).to_px(s).0;
        let mut out: Vec<(f32, usize)> = Vec::new();
        let mut end = None;
        for piece in pieces {
            let inset = if piece.ink == Ink::Code { pad } else { 0 };
            let left = piece.x.round() + inset as f32;
            let (role, _) = looks(piece.ink);
            let run = self.cache.get(b, self.fonts, role, &piece.text, None, s);
            let bytes = bytes_of(piece, words);
            for g in &run.glyphs {
                let at = bytes.binary_search_by_key(&(g.cluster as usize), |x| x.0);
                if let Ok(at) = at
                    && out.last().is_none_or(|e| e.1 < bytes[at].1)
                {
                    out.push((left + g.x as f32, bytes[at].1));
                }
            }
            end = Some((left + run.width() as f32, end_of(piece, words)));
        }
        out.extend(end);
        out
    }

    /// The grid CELLS in R, as the items of block NAME: each piece's ground, then its letters and lines, then the cursor.
    fn cells(
        &mut self,
        b: &saman::Blocking,
        name: crate::block::BlockName,
        Placed { r, clip }: Placed,
        grid: &crate::cells::Cells,
    ) -> villa::Result<()> {
        let (wide, line) = crate::cells::cell_size(b, self.fonts, self.scale);
        let thick = hairline(self.scale) as i32;
        let left = |col: u32| r.x + (col as f32 * wide).round() as i32;
        for (row, cells) in (0u64..).zip(&grid.rows) {
            let y = r.y + i32::try_from(row).unwrap_or(i32::MAX / line) * line;
            if y >= clip.y + clip.h {
                break;
            }
            if y + line <= clip.y {
                continue;
            }
            for (i, cell) in (0u64..).zip(cells) {
                // a row can hold more cells than an id has pieces: the cell's number goes beside the row's
                let at_cell = (row << 10) | i;
                let x = left(cell.col);
                let w = left(cell.col + cell.wide) - x;
                let at = Rect::new(Px(x), Px(y), Px(w), Px(line)).intersect(&clip);
                if let Some(ground) = cell.ground {
                    let fill = self.paint(ground);
                    self.push(Prim::Quad {
                        id: crate::view::piece_id(name, at_cell, 0, 1),
                        rect: at,
                        radius: 0.0,
                        fill,
                    });
                }
                if !cell.text.trim().is_empty() {
                    let role = match (cell.strong, cell.italic) {
                        (true, _) => TextRole::CodeStrong,
                        (false, true) => TextRole::CodeItalic,
                        (false, false) => TextRole::Code,
                    };
                    let style = (role, Token::Fg);
                    let r = Rect {
                        x,
                        y,
                        w: w + thick,
                        h: line,
                    };
                    let id = crate::view::piece_id(name, at_cell, 0, 0);
                    let prim = self.text_prim(b, id, style, &cell.text, Placed { r, clip }, 0)?;
                    if let Some(mut prim) = prim {
                        if let Prim::Text { run, .. } = &mut prim {
                            run.color = self.paint(cell.ink);
                        }
                        self.push(prim);
                    }
                }
                for (kind, on, down) in [
                    (2, cell.underline, line - 2 * thick),
                    (3, cell.strike, line / 2),
                ] {
                    if on {
                        let fill = self.paint(cell.ink);
                        self.push(Prim::Quad {
                            id: crate::view::piece_id(name, at_cell, 0, kind),
                            rect: Rect::new(Px(x), Px(y + down), Px(w), Px(thick)).intersect(&clip),
                            radius: 0.0,
                            fill,
                        });
                    }
                }
            }
        }
        if let Some((row, col, shape)) = grid.cursor {
            let y = r.y + i32::try_from(row).unwrap_or(0) * line;
            let (x, w) = (left(col), left(col + 1) - left(col));
            let bar = 2 * thick;
            let fill = self.paint(crate::cells::Paint::Token(Token::Fg));
            let id = |k: u64| crate::view::piece_id(name, u64::from(row), 1, k);
            let rect = |x: i32, y: i32, w: i32, h: i32| {
                Rect::new(Px(x), Px(y), Px(w), Px(h)).intersect(&clip)
            };
            let sides = match shape {
                crate::cells::Cursor::Bar => vec![rect(x, y, bar, line)],
                crate::cells::Cursor::Underline => vec![rect(x, y + line - bar, w, bar)],
                crate::cells::Cursor::Hollow => vec![
                    rect(x, y, w, thick),
                    rect(x, y + line - thick, w, thick),
                    rect(x, y, thick, line),
                    rect(x + w - thick, y, thick, line),
                ],
            };
            // one item for each side: SUB goes to 3
            for (k, rect) in (0u64..).zip(sides) {
                self.push(Prim::Quad {
                    id: id(k),
                    rect,
                    radius: 0.0,
                    fill,
                });
            }
        }
        Ok(())
    }

    /// The colour of PAINT as this block draws it.
    fn paint(&self, paint: crate::cells::Paint) -> u32 {
        match paint {
            crate::cells::Paint::Token(t) => self.ink(t),
            crate::cells::Paint::Program(c) => mot::Rgba::of_program(c).to_argb(),
        }
    }

    /// TEXT in ROLE and COLOUR as item ID: from INSET past R's left edge, centred in R's height by the font's ascent
    /// and descent, clipped to R inside CLIP. Its glyphs go into the atlases.
    pub(crate) fn text(
        &mut self,
        b: &saman::Blocking,
        id: u64,
        style: (TextRole, Token),
        text: &str,
        at: Placed,
        inset: i32,
    ) -> villa::Result<()> {
        if let Some(p) = self.text_prim(b, id, style, text, at, inset)? {
            self.push(p);
        }
        Ok(())
    }

    /// WORDS, what is drawn of B's text, with its found parts: a box under them, or their letters in the accent's colour.
    fn found_text(
        &mut self,
        b2: &saman::Blocking,
        b: BlockId,
        (role, colour): (TextRole, Token),
        words: &str,
        at: Placed,
    ) -> villa::Result<()> {
        let tree = self.tree;
        let Some(n) = tree.get(b) else {
            return Ok(());
        };
        let marks = &n.mods.marks;
        if marks.is_empty() || !n.mods.marks_ink || self.theme.current_rings() {
            self.marks(b2, b, role, words, at.r);
            return self.text(b2, n.key.item(0), (role, colour), words, at, 0);
        }
        let run = self
            .cache
            .get(b2, self.fonts, role, words, None, self.scale);
        let (found, rest): (Vec<_>, Vec<_>) = run.glyphs.iter().copied().partition(|g| {
            let at = g.cluster as usize;
            marks.iter().any(|(from, to)| (*from..*to).contains(&at))
        });
        // the sub ids 16.. are the marks', and these are in place of their boxes
        for (id, glyphs, colour) in [(0, rest, colour), (16, found, Token::Accent)] {
            if glyphs.is_empty() {
                continue;
            }
            let mut part = (*run).clone();
            part.glyphs = glyphs;
            let part = self.placed_run(b2, n.key.item(id), (role, colour), part, at, 0)?;
            self.push(part);
        }
        Ok(())
    }

    /// The marked parts of B's text ([`crate::BlockRef::marks`]) under it, where WORDS, what is drawn of the text, has
    /// them. High contrast has no tint: there a mark is a line under the letters.
    fn marks(&mut self, b2: &saman::Blocking, b: BlockId, role: TextRole, words: &str, r: Rect) {
        let tree = self.tree;
        let Some(n) = tree.get(b).filter(|n| !n.mods.marks.is_empty()) else {
            return;
        };
        let (t, s) = (self.theme, self.scale);
        let line = hairline(s) as i32;
        let run = self.cache.get(b2, self.fonts, role, words, None, s);
        let m = self.fonts.metrics(b2, role, s);
        let high = m.ascent.0 + m.descent.0 + 2 * line;
        let y = r.y + (r.h - high) / 2;
        // the sub ids 16.. are the lines' of a wrapped text, which has no marks
        for (i, &(from, to)) in (0u8..100).zip(&n.mods.marks) {
            let on = |g: &&glitnir::text::PlacedGlyph| (from..to).contains(&(g.cluster as usize));
            let ends = run.glyphs.iter().filter(on).map(|g| (g.x, g.x + g.adv));
            let Some((x0, x1)) = ends.reduce(|a, g| (a.0.min(g.0), a.1.max(g.1))) else {
                continue;
            };
            if t.current_rings() {
                self.push(Prim::Quad {
                    id: n.key.item(16 + 2 * i),
                    rect: Rect::new(
                        Px(r.x + x0),
                        Px(y + high - 2 * line),
                        Px(x1 - x0),
                        Px(2 * line),
                    ),
                    radius: 0.0,
                    fill: t.colour(Token::Fg).to_argb(),
                });
                continue;
            }
            let radius = Lp(2.0).to_px_f32(s);
            self.push(Prim::Quad {
                id: n.key.item(16 + 2 * i),
                rect: Rect::new(Px(r.x + x0), Px(y), Px(x1 - x0), Px(high)),
                radius,
                fill: t.colour(Token::AccentTint).to_argb(),
            });
            self.push(Prim::Ring {
                id: n.key.item(17 + 2 * i),
                rect: Rect::new(
                    Px(r.x + x0 - line),
                    Px(y - line),
                    Px(x1 - x0 + 2 * line),
                    Px(high + 2 * line),
                ),
                radius: radius + line as f32,
                width: hairline(s),
                argb: t.colour(Token::Accent).to_argb(),
            });
        }
    }

    /// The item [`Emit::text`] pushes, none for no text.
    fn text_prim(
        &mut self,
        b: &saman::Blocking,
        id: u64,
        style: (TextRole, Token),
        text: &str,
        at: Placed,
        inset: i32,
    ) -> villa::Result<Option<Prim>> {
        if text.is_empty() {
            return Ok(None);
        }
        let run = self
            .cache
            .get(b, self.fonts, style.0, text, None, self.scale);
        let run = (*run).clone();
        self.placed_run(b, id, style, run, at, inset).map(Some)
    }

    /// The item ID of the shaped RUN, placed as [`Emit::text`] says.
    fn placed_run(
        &mut self,
        b: &saman::Blocking,
        id: u64,
        (role, colour): (TextRole, Token),
        mut run: glitnir::text::TextRun,
        Placed { r, clip }: Placed,
        inset: i32,
    ) -> villa::Result<Prim> {
        let m = self.fonts.metrics(b, role, self.scale);
        stafr::place_masks(self.fonts, &mut run, self.atlases)?;
        run.x = r.x + inset;
        run.baseline = r.y + (r.h + m.ascent.0 - m.descent.0) / 2;
        run.color = self.ink(colour);
        run.clip = r.intersect(&clip);
        Ok(Prim::Text { id, run })
    }

    /// The picture of block B at R (device px), inside CLIP: its tiles that show, as item ID.
    fn picture(&mut self, id: u64, b: BlockId, r: Rect, clip: Rect) {
        let Some(shown) = self.lay.pictured.get(&b) else {
            return;
        };
        if r.intersect(&clip).is_empty() {
            return;
        }
        self.drawn.push(crate::picture::Drawn {
            key: shown.key,
            width: u32::try_from(r.w).unwrap_or(0),
        });
        if let Some(pixels) = shown.pixels.clone() {
            for run in crate::picture::runs(self.atlases, &pixels, r, clip) {
                self.push(Prim::Text { id, run });
            }
        }
    }

    /// Icon NAME as item ID, SIZE logical px, centred in R, tinted with COLOUR.
    pub(crate) fn icon(&mut self, id: u64, name: &str, size: f32, r: Rect, colour: Token) {
        let size = Lp(size).to_px(self.scale).0.max(1);
        let key = glitnir::icon::key(
            name,
            u32::try_from(size).unwrap_or(1),
            self.scale.effective(),
        );
        if !glitnir::icon::ensure(self.atlases, &key) {
            return;
        }
        let tint = self.ink(colour);
        self.push(Prim::Sprite {
            id,
            at: (r.x + (r.w - size) / 2, r.y + (r.h - size) / 2),
            key,
            tint,
        });
    }

    /// COLOUR as the block being emitted draws it: a dimmed block's ink is the theme's faded colour (the look's
    /// `.dim`); on a selection high contrast keeps the selection's ink, so no block is dimmed there. A stale block's
    /// ink is as strong as the alpha of the `stale` token says.
    fn ink(&self, colour: Token) -> u32 {
        let colour = if self.dim { Token::Faded } else { colour };
        let ink = self.theme.colour(colour).to_argb();
        if !self.stale {
            return ink;
        }
        let part = self.theme.colour(Token::Stale).to_argb() >> 24;
        weaker(ink, part)
    }
}

/// The part of a line of letters that is selected from byte FROM to byte TO: from where to where, and whether the selection
/// goes on after the line. FIRST is the byte that the line starts with, EDGES where its letters are.
fn marked_in(
    (first, edges): (usize, &[(f32, usize)]),
    (from, to, _): Marked,
) -> Option<(f32, f32, bool)> {
    let last = edges.last().map_or(first, |e| e.1);
    if from > last || to <= first {
        return None;
    }
    let on = to > last;
    let x = |at: usize| {
        let edge = edges.iter().find(|e| e.1 >= at).or(edges.last());
        edge.map_or(0.0, |e| e.0)
    };
    let (a, z) = (x(from), x(to));
    (on || a < z).then_some((a, z, on))
}

/// The part PART of 255 of the premultiplied colour ARGB: each channel takes it, the alpha too.
fn weaker(argb: u32, part: u32) -> u32 {
    [24u32, 16, 8, 0].into_iter().fold(0, |out, shift| {
        out | ((((argb >> shift) & 0xff) * part + 127) / 255) << shift
    })
}

/// A hairline at S: one logical px, at least one device px.
/// Where the cursor stands before each letter of TEXT and after the last, from the left of its run of GLYPHS of the
/// width END (device px). A letter of a script that reads from the right starts at its right side.
fn caret_xs(text: &str, glyphs: &[glitnir::text::PlacedGlyph], end: i32) -> Vec<(usize, i32)> {
    use unicode_segmentation::UnicodeSegmentation as _;
    let mut sides: std::collections::BTreeMap<usize, (i32, i32)> =
        std::collections::BTreeMap::new();
    for g in glyphs {
        let side = sides
            .entry(g.cluster as usize)
            .or_insert((g.x, g.x + g.adv));
        side.0 = side.0.min(g.x);
        side.1 = side.1.max(g.x + g.adv);
    }
    let from_right = |c: char| {
        matches!(c, '\u{590}'..='\u{8ff}' | '\u{fb1d}'..='\u{fdff}' | '\u{fe70}'..='\u{feff}')
            || matches!(c, '\u{10800}'..='\u{10fff}' | '\u{1e800}'..='\u{1efff}')
    };
    let rtl = |at: usize| text[at..].chars().next().is_some_and(from_right);
    let mut out = Vec::new();
    let mut last = 0;
    for (i, _) in text.grapheme_indices(true) {
        // a letter inside a joined glyph has no side of its own: the next one that has
        let x = sides
            .range(i..)
            .next()
            .map_or(end, |(at, (l, r))| if rtl(*at) { *r } else { *l });
        out.push((i, x));
        last = i;
    }
    let after = match sides.get(&last) {
        Some((l, _)) if rtl(last) => *l,
        _ => end,
    };
    out.push((text.len(), after));
    out
}

fn hairline(s: &Scale) -> u32 {
    u32::try_from(HAIRLINE.to_px(s).0.max(1)).unwrap_or(1)
}

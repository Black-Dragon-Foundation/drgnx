//! The layout pass: sizes in logical px, two passes per axis (a parent gives each child a width or lets it take its
//! content's; heights come up from the content unless the parent gives one), cached per block.
//!
//! Each block keeps its last layout keyed by what it was laid out for (its width and height from the parent): an entry
//! for another input is a miss, never a stale answer. Before a pass, every built block is compared with its entry (its
//! text, its children, a list's anchor and length); a block that differs is laid out again with the blocks above it,
//! up to the first one whose size is fixed on both axes (a relayout boundary: its size cannot change, so nothing outside
//! it moves). The blocks above a boundary only pass the pass down to it.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use kvardi::{Lp, Scale};
use stafr::{Fonts, LineCache, Role as TextRole};
use tafl::Engine;

use super::text::{Piece, wrap_code, wrap_lines, wrap_runs};
use super::{Anchor, Heights, Layout, LpRect};
use crate::block::{Axis, BlockId, Flow, Ink, Kind, Size, Style, Tree};
use crate::view::Texts;

/// A row's or a field's padding, and an icon's size (logical px).
pub(crate) const PAD: f32 = 8.0;
pub(crate) const ICON: f32 = 16.0;
/// A field's width when its track gives it none.
const FIELD_W: f32 = 160.0;
/// The passes a frame runs at most while its lists move their windows.
pub(crate) const MAX_PASSES: usize = 4;

/// What a block is laid out for: the width and the height its parent gives it (`None`: its content's).
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Cons {
    pub w: Option<f32>,
    pub h: Option<f32>,
}

/// A block's last layout: what it was laid out for, its size, its children with their offsets in it (`None`: hidden by
/// the drop order), the text it showed, its baseline, for a list the anchor and length it was laid out at, and the lines
/// that a text which wraps was set in: the drawing takes them from here and never breaks the text itself, so it has the
/// lines that the height is of.
pub(crate) struct Entry {
    pub cons: Cons,
    pub size: (f32, f32),
    pub kids: Vec<(BlockId, Option<(f32, f32)>)>,
    pub content: Option<String>,
    pub baseline: Option<f32>,
    pub list: Option<(Option<Anchor>, usize)>,
    pub lines: Vec<String>,
    /// The same of a text whose words have several looks ([`crate::Ui::rich`]).
    pub pieces: Rc<Vec<Vec<Piece>>>,
}

/// What laying a block out gives, before it is kept.
struct Out {
    size: (f32, f32),
    kids: Vec<(BlockId, Option<(f32, f32)>)>,
    baseline: Option<f32>,
    list: Option<(Option<Anchor>, usize)>,
    lines: Vec<String>,
    pieces: Rc<Vec<Vec<Piece>>>,
}

impl Out {
    fn leaf(size: (f32, f32)) -> Out {
        Out::of(size, Vec::new())
    }

    /// A box of SIZE with the children KIDS.
    fn of(size: (f32, f32), kids: Vec<(BlockId, Option<(f32, f32)>)>) -> Out {
        Out {
            size,
            kids,
            baseline: None,
            list: None,
            lines: Vec::new(),
            pieces: Rc::default(),
        }
    }
}

/// An instance's root and its rectangle.
pub(crate) struct Root {
    pub block: BlockId,
    pub rect: LpRect,
}

/// The sizing modifiers of a child, as its track reads them.
#[derive(Clone, Copy)]
struct Sizing {
    width: Option<Size>,
    height: Option<Size>,
    drop: Option<u32>,
    spacer: bool,
    /// A text the row may make narrower than its words.
    cut: bool,
    /// The most of a row that is too narrow that such a text has.
    share: Option<f32>,
    /// The most width that a block of a row has when it has no width of its own.
    at_most: Option<f32>,
    /// A list that gives way when its column has too little height.
    shrink: bool,
}

/// The text role and colour of a text in STYLE (HEADING: a heading's text).
pub(crate) fn text_style(style: Style, heading: bool) -> (TextRole, mot::Token) {
    if heading {
        return (TextRole::Heading, mot::Token::Fg);
    }
    match style {
        Style::Normal => (TextRole::Ui, mot::Token::Fg),
        Style::Strong => (TextRole::UiStrong, mot::Token::Fg),
        Style::Muted => (TextRole::Ui, mot::Token::Muted),
        Style::Subtle => (TextRole::Caption, mot::Token::Subtle),
        Style::Code => (TextRole::Code, mot::Token::Fg),
        Style::CodeStrong => (TextRole::CodeStrong, mot::Token::Fg),
        Style::Compare => (TextRole::Compare, mot::Token::Fg),
        Style::Heading => (TextRole::Heading, mot::Token::Fg),
        Style::Display => (TextRole::Display, mot::Token::Fg),
        Style::Italic => (TextRole::UiItalic, mot::Token::Fg),
        Style::LabelMedium => (TextRole::Button, mot::Token::Fg),
        Style::Label => (TextRole::Label, mot::Token::Fg),
        Style::LabelStrong => (TextRole::LabelStrong, mot::Token::Fg),
        Style::Small => (TextRole::Small, mot::Token::Muted),
        Style::Digits => (TextRole::Digits, mot::Token::Muted),
        Style::Section => (TextRole::Section, mot::Token::Subtle),
        Style::Mark => (TextRole::Mark, mot::Token::Fg),
        Style::Tag => (TextRole::Tag, mot::Token::Fg),
        Style::ListCode => (TextRole::ListCode, mot::Token::Fg),
        Style::Link => (TextRole::Button, mot::Token::Accent),
        Style::LinkSmall => (TextRole::ButtonSmall, mot::Token::Accent),
        Style::Group => (TextRole::Group, mot::Token::Muted),
        Style::State => (TextRole::State, mot::Token::Fg),
        Style::Medium => (TextRole::UiMedium, mot::Token::Fg),
        Style::Control => (TextRole::Button, mot::Token::Fg),
        Style::SmallCode => (TextRole::SmallCode, mot::Token::Fg),
        Style::Time => (TextRole::Time, mot::Token::Subtle),
        Style::Sign => (TextRole::Sign, mot::Token::Editor),
    }
}

/// The room at each side of code in a sentence, logical px.
pub(crate) const CODE_PAD: f32 = 4.0;

/// The text role and colour of words with the look INK in a text that has STYLE.
pub(crate) fn ink_style(style: Style, ink: Ink) -> (TextRole, mot::Token) {
    let plain = text_style(style, false);
    match ink {
        Ink::Plain => plain,
        Ink::Strong if style == Style::Label => text_style(Style::LabelStrong, false),
        Ink::Strong => text_style(Style::Strong, false),
        Ink::Italic => text_style(Style::Italic, false),
        Ink::Code => text_style(Style::SmallCode, false),
        Ink::Link => (plain.0, mot::Token::Accent),
        Ink::Added => (plain.0, mot::Token::Ok),
        Ink::Gone => (plain.0, mot::Token::Error),
        Ink::Tint(colour) => (plain.0, colour),
    }
}

/// The padding of block B's node, or none: left, top, right, bottom (logical px).
fn pad_of(tree: &Tree, b: BlockId) -> crate::block::Pad {
    tree.get(b).and_then(|n| n.mods.pad).unwrap_or_default()
}

/// The gap of block B's own, or none.
fn pad_gap(tree: &Tree, b: BlockId) -> Option<Lp> {
    tree.get(b).and_then(|n| n.mods.gap)
}

/// C inside the padding P: what a track gives its blocks.
fn inner(c: Cons, p: crate::block::Pad) -> Cons {
    Cons {
        w: c.w.map(|w| (w - p.left - p.right).max(0.0)),
        h: c.h.map(|h| (h - p.top - p.bottom).max(0.0)),
    }
}

/// The text block B shows now: a text's value, an icon's name, a button's label, a field's value.
fn content_of(e: &mut Engine, kind: &Kind) -> Option<String> {
    match kind {
        Kind::Text { v, .. } => Some(v.pull(e)),
        Kind::Icon(v) => Some(v.pull(e).0.to_string()),
        Kind::Picture(v) => {
            let s = v.pull(e);
            let serial = s.pixels.as_ref().map(|p| p.serial);
            Some(format!("{}:{:?}:{serial:?}", s.key, s.natural))
        }
        Kind::Button { label, .. } => Some(label.clone()),
        Kind::Input { state } => Some(e.peek(*state)),
        _ => None,
    }
}

/// One layout pass over the roots of a window.
pub(crate) struct Pass<'a> {
    pub tree: &'a Tree,
    pub lay: &'a mut Layout,
    pub e: &'a mut Engine,
    pub fonts: &'a Fonts,
    pub cache: &'a mut LineCache,
    pub scale: &'a Scale,
    /// The documents' text: a view of words is as high as its rows.
    pub text: &'a mut Texts,
    relayout: HashSet<BlockId>,
    descend: HashSet<BlockId>,
    content: HashMap<BlockId, String>,
    /// The lists whose rows in view moved: (the list, its first row, how many).
    pub windows: Vec<(BlockId, usize, usize)>,
    /// The columns whose room is another one now ([`crate::Ui::room`]).
    pub rooms: Vec<(BlockId, (usize, usize))>,
    /// The lists with another number of lines below their view now ([`crate::Ui::code_reader`]).
    pub rests: Vec<(BlockId, (usize, bool))>,
}

impl<'a> Pass<'a> {
    pub fn new(
        tree: &'a Tree,
        lay: &'a mut Layout,
        e: &'a mut Engine,
        (fonts, cache): (&'a Fonts, &'a mut LineCache),
        scale: &'a Scale,
        text: &'a mut Texts,
    ) -> Pass<'a> {
        Pass {
            tree,
            lay,
            e,
            fonts,
            cache,
            scale,
            text,
            relayout: HashSet::new(),
            descend: HashSet::new(),
            content: HashMap::new(),
            windows: Vec::new(),
            rooms: Vec::new(),
            rests: Vec::new(),
        }
    }

    /// Lay ROOTS out: what changed since the last pass, and the blocks above it up to a boundary.
    pub fn run(&mut self, b: &saman::Blocking, roots: &[Root]) {
        self.scan(roots);
        for r in roots {
            self.lay(
                b,
                r.block,
                Cons {
                    w: Some(r.rect.w.0),
                    h: Some(r.rect.h.0),
                },
            );
        }
    }

    /// Compare every built block with its entry and mark the changed ones.
    fn scan(&mut self, roots: &[Root]) {
        let tree = self.tree;
        let mut dirty = Vec::new();
        for r in roots {
            for b in tree.subtree(r.block) {
                let Some(n) = tree.get(b) else { continue };
                // it has no box of its own: the track above holds its blocks, and compares them
                if self.spliced(b) {
                    continue;
                }
                let content = content_of(self.e, &n.kind).or_else(|| self.text.words_text(&n.kind));
                let list = match &n.kind {
                    Kind::Each {
                        list,
                        windowed: true,
                        ..
                    } => Some((self.lay.anchors.get(&b).copied(), list.len_now(self.e))),
                    _ => None,
                };
                let changed = match self.lay.cache.get(&b) {
                    None => true,
                    Some(en) => {
                        en.content != content
                            || en.list != list
                            || (list.is_some() && self.lay.shows.contains_key(&b))
                            || !en.kids.iter().map(|k| k.0).eq(self.laid(b))
                    }
                };
                if let Some(c) = content {
                    self.content.insert(b, c);
                }
                if changed {
                    dirty.push(b);
                }
            }
        }
        for d in dirty {
            self.mark(d);
        }
    }

    /// D changed: it and the blocks above it are laid out again up to a boundary; the blocks above that pass down.
    fn mark(&mut self, d: BlockId) {
        let mut at = Some(d);
        let mut inside = true;
        while let Some(b) = at {
            if inside {
                self.relayout.insert(b);
                inside = !self.boundary(b);
            } else if !self.descend.insert(b) {
                break;
            }
            at = self.tree.get(b).and_then(|n| n.parent);
        }
    }

    /// Whether B's size is fixed whatever its content: a root, or a fixed width and a fixed height.
    fn boundary(&self, b: BlockId) -> bool {
        self.tree.get(b).is_some_and(|n| {
            matches!(n.kind, Kind::Root)
                || matches!(
                    (n.mods.width, n.mods.height),
                    (Some(Size::Fixed(_)), Some(Size::Fixed(_)))
                )
        })
    }

    fn sizing(&self, b: BlockId) -> Sizing {
        let n = self.tree.get(b);
        let own = Sizing {
            width: n.and_then(|n| n.mods.width),
            height: n.and_then(|n| n.mods.height),
            drop: n.and_then(|n| n.mods.drop_order),
            spacer: n.is_some_and(|n| matches!(n.kind, Kind::Spacer)),
            cut: n.is_some_and(|n| n.mods.cut),
            share: n.and_then(|n| n.mods.share),
            at_most: n.and_then(|n| n.mods.at_most).map(|l| l.0),
            shrink: n.is_some_and(|n| n.mods.shrink),
        };
        // a branch (a `when`, a `switch`) with one block takes that block's sizes: a fill inside it fills the parent's room
        if n.is_some_and(|n| matches!(n.kind, Kind::Branch { .. }))
            && own.width.is_none()
            && own.height.is_none()
            && let [only] = self.tree.children(b).as_slice()
        {
            let inner = self.sizing(*only);
            return Sizing {
                drop: own.drop,
                spacer: false,
                ..inner
            };
        }
        own
    }

    /// Whether B is only a holder of blocks (a `when`, a `switch`, an `each` and its items) with no modifier that makes
    /// it a box of its own: its blocks are then blocks of the track that holds it, with that track's axis, gap and
    /// alignment, and it has no place itself.
    fn spliced(&self, b: BlockId) -> bool {
        let Some(n) = self.tree.get(b) else {
            return false;
        };
        let Some(up) = n.parent.and_then(|p| self.tree.get(p)) else {
            return false;
        };
        let holder = match n.kind {
            Kind::Branch { .. }
            | Kind::Each {
                windowed: false, ..
            } => true,
            Kind::Item { .. } => matches!(
                up.kind,
                Kind::Each {
                    windowed: false,
                    ..
                }
            ),
            _ => false,
        };
        let m = &n.mods;
        holder
            && !matches!(
                up.kind,
                Kind::Stack | Kind::Split { .. } | Kind::Each { windowed: true, .. }
            )
            && m.width.is_none()
            && m.height.is_none()
            && m.drop_order.is_none()
            && m.gap.is_none()
            && m.pad.is_none()
            && m.fill.is_none()
            && m.ring.is_none()
            && m.press.is_none()
            && m.label.is_none()
            && m.role.is_none()
            && m.round.is_none()
            && m.mark_top.is_none()
            && m.mark_left.is_none()
            && m.rule_below.is_none()
            && !m.centre
            && !m.ring_current
    }

    /// The blocks B lays out: its children, a holder among them replaced by what it holds. A stack, a split and a
    /// windowed list lay their own children.
    fn laid(&self, b: BlockId) -> Vec<BlockId> {
        let mut out = Vec::new();
        for c in self.tree.children(b) {
            if self.spliced(c) {
                out.extend(self.laid(c));
            } else {
                out.push(c);
            }
        }
        out
    }

    /// The row or column a box of blocks (B: a `show`, or a `when` with modifiers) stands in, through the holders above
    /// it: B lays its blocks along that track. `None`: B is no such box, or stands in no track.
    fn track_above(&self, b: BlockId) -> Option<(BlockId, Axis)> {
        let holds = |k: &Kind| {
            matches!(
                k,
                Kind::Branch { .. }
                    | Kind::Show { .. }
                    | Kind::Item { .. }
                    | Kind::Each {
                        windowed: false,
                        ..
                    }
            )
        };
        let n = self.tree.get(b)?;
        if !holds(&n.kind) {
            return None;
        }
        let mut at = n.parent;
        while let Some(p) = at {
            let up = self.tree.get(p)?;
            match up.kind {
                Kind::Track(axis) => return Some((p, axis)),
                ref k if holds(k) => at = up.parent,
                _ => return None,
            }
        }
        None
    }

    /// The line height of ROLE, logical px.
    fn line(&self, b: &saman::Blocking, role: TextRole) -> f32 {
        self.fonts.metrics(b, role, self.scale).line_height.0 as f32 / self.scale.effective()
    }

    /// The room of TEXT in ROLE, logical px (shaped through the one line cache: a new text or scale is a measure).
    fn measure(&mut self, b: &saman::Blocking, role: TextRole, text: &str) -> f32 {
        self.cache.room(b, self.fonts, role, text, self.scale) as f32 / self.scale.effective()
    }

    /// Block B's size for C: its entry when C is what it was laid out for and nothing in it changed.
    pub fn lay(&mut self, b2: &saman::Blocking, b: BlockId, c: Cons) -> (f32, f32) {
        if !self.relayout.contains(&b)
            && let Some(en) = self.lay.cache.get(&b)
            && en.cons == c
        {
            let size = en.size;
            if self.descend.contains(&b) {
                let kids: Vec<(BlockId, Cons)> = en
                    .kids
                    .iter()
                    .filter_map(|k| self.lay.cache.get(&k.0).map(|x| (k.0, x.cons)))
                    .collect();
                for (k, kc) in kids {
                    self.lay(b2, k, kc);
                }
            }
            return size;
        }
        *self.lay.runs.entry(b).or_default() += 1;
        self.lay.counters.layouts += 1;
        let tree = self.tree;
        let Some(n) = tree.get(b) else {
            return (0.0, 0.0);
        };
        let out = match &n.kind {
            Kind::Text { .. }
            | Kind::Icon(_)
            | Kind::Picture(_)
            | Kind::Button { .. }
            | Kind::Input { .. }
            | Kind::Canvas { .. }
            | Kind::View(_)
            | Kind::Minimap { .. }
            | Kind::Spacer => self.leaf(b2, b, c),
            Kind::Track(Axis::Row) if n.mods.strip => self.strip(b2, b, c),
            Kind::Track(Axis::Row) if n.mods.free_room => self.free_room(b2, b, c),
            Kind::Track(Axis::Row) if n.mods.flow.is_some() => self.flow(b2, b, c),
            Kind::Track(Axis::Row) => self.row(b2, b, c),
            Kind::Branch { .. }
            | Kind::Show { .. }
            | Kind::Each {
                windowed: false, ..
            } if matches!(self.track_above(b), Some((_, Axis::Row))) => self.row(b2, b, c),
            Kind::Split { .. } => self.split(b2, b, c),
            Kind::Stack => self.stack(b2, b, c),
            Kind::Each { windowed: true, .. } => self.list(b2, b, c),
            _ => self.column(b2, b, c),
        };
        if let Some(room) = &n.mods.room {
            // a side that is not given is only measured: it says nothing about the place
            let was = self.e.peek(room.now);
            let reached = |steps: &[f32], given: Option<f32>, was: usize| {
                given.map_or(was, |g| steps.iter().filter(|s| **s <= g).count())
            };
            let now = (
                reached(&room.widths, c.w, was.0),
                reached(&room.heights, c.h, was.1),
            );
            if now != was {
                self.rooms.push((b, now));
            }
        }
        let size = out.size;
        self.relayout.remove(&b);
        self.lay.cache.insert(
            b,
            Entry {
                cons: c,
                size,
                kids: out.kids,
                content: self.content.get(&b).cloned(),
                baseline: out.baseline,
                list: out.list,
                lines: out.lines,
                pieces: out.pieces,
            },
        );
        size
    }

    /// A text, an icon, a button, a field or a spacer.
    fn leaf(&mut self, b2: &saman::Blocking, b: BlockId, c: Cons) -> Out {
        let tree = self.tree;
        let Some(n) = tree.get(b) else {
            return Out::leaf((0.0, 0.0));
        };
        let text = self.content.get(&b).cloned().unwrap_or_default();
        match &n.kind {
            // an empty text of no given size takes no room, so no gap either
            Kind::Text { .. } if text.is_empty() && c.w.is_none() && c.h.is_none() => {
                Out::leaf((0.0, 0.0))
            }
            Kind::Text { .. } if n.mods.rich.is_some() => {
                let runs = n.mods.rich.as_deref().unwrap_or_default();
                let eff = self.scale.effective();
                let room =
                    c.w.map_or(f32::INFINITY, |w| Lp(w).to_px(self.scale).0 as f32);
                let style = n.mods.style;
                let role = |ink: Ink| ink_style(style, ink).0;
                let pad = Lp(CODE_PAD).to_px_f32(self.scale);
                let fonts = (self.fonts, self.scale);
                let pieces = wrap_runs(b2, fonts, role, runs, (room, pad));
                let ends = pieces.iter().filter_map(|l| l.last());
                let wide = ends.map(|p| p.x + p.w).fold(0.0, f32::max);
                let high = n.mods.line_high.map(|l| l.0);
                let high = high.unwrap_or_else(|| self.line(b2, role(Ink::Plain)));
                let h = high * pieces.len().max(1) as f32;
                Out {
                    pieces: Rc::new(pieces),
                    ..Out::leaf((c.w.unwrap_or((wide / eff).ceil()), c.h.unwrap_or(h)))
                }
            }
            Kind::View(_) if c.h.is_none() && n.mods.max_rows.is_some() => {
                let most = n.mods.max_rows.unwrap_or(1).max(1);
                let w = c.w.unwrap_or(FIELD_W);
                let fonts = (self.fonts, self.scale);
                let rows = self.text.words_rows(b2, fonts, &n.kind, w).unwrap_or(1);
                let rows = usize::try_from(rows).unwrap_or(most).clamp(1, most);
                Out::leaf((w, rows as f32 * crate::view::words::LINE))
            }
            Kind::Text { heading, .. } => {
                let (role, _) = text_style(n.mods.style, *heading);
                let w = self.measure(b2, role, &text);
                let m = self.fonts.metrics(b2, role, self.scale);
                let eff = self.scale.effective();
                let line = m.line_height.0 as f32 / eff;
                let lines = match c.w {
                    _ if !n.mods.wrap => Vec::new(),
                    Some(room) => {
                        let room = Lp(room).to_px(self.scale).0;
                        let code = matches!(
                            role,
                            TextRole::Code | TextRole::CodeStrong | TextRole::SmallCode
                        );
                        let wrap = if code { wrap_code } else { wrap_lines };
                        wrap(b2, self.fonts, role, &text, room, self.scale)
                    }
                    // its own width: one line, whatever the rounding to px gives the box
                    None => vec![text],
                };
                let h = c.h.unwrap_or(line * lines.len().max(1) as f32);
                Out {
                    baseline: Some((h + (m.ascent.0 - m.descent.0) as f32 / eff) / 2.0),
                    lines,
                    ..Out::leaf((c.w.unwrap_or(w), h))
                }
            }
            Kind::Icon(_) => Out::leaf((c.w.unwrap_or(ICON), c.h.unwrap_or(ICON))),
            Kind::Picture(v) => Out::leaf(v.pull(self.e).sized(c.w)),
            Kind::Button { icon: Some(_), .. } => {
                Out::leaf((c.w.unwrap_or(ICON + PAD), c.h.unwrap_or(ICON + PAD)))
            }
            Kind::Button { .. } => {
                let (role, pad) = crate::kit::button_text(&n.mods);
                let h = if n.mods.small {
                    crate::kit::size::BUTTON_SMALL
                } else {
                    crate::kit::size::BUTTON
                };
                let key = n.mods.keycap.as_deref().map_or(0.0, |key| {
                    self.measure(b2, TextRole::Caption, key)
                        + 2.0 * crate::kit::size::KEY_PAD
                        + crate::kit::size::BUTTON_KEY_GAP
                });
                let lead = crate::kit::size::CHEVRON + crate::kit::size::TREE_GAP;
                let lead = n.mods.lead.map_or(0.0, |_| lead);
                let w = lead + self.measure(b2, role, &text) + key + 2.0 * pad;
                Out::leaf((c.w.unwrap_or(w), c.h.unwrap_or(h)))
            }
            Kind::Input { .. } => {
                let role = if n.mods.large {
                    TextRole::Field
                } else {
                    TextRole::Ui
                };
                let h = self.line(b2, role) + PAD;
                Out::leaf((c.w.unwrap_or(FIELD_W), c.h.unwrap_or(h)))
            }
            _ => Out::leaf((c.w.unwrap_or(0.0), c.h.unwrap_or(0.0))),
        }
    }

    /// A row: fixed and content widths first, then the drop order hides blocks (lowest first) until the rest fits,
    /// then the fills share what is left. Its height is its tallest block's.
    fn row(&mut self, b2: &saman::Blocking, b: BlockId, outer: Cons) -> Out {
        let tree = self.tree;
        let p = pad_of(tree, b);
        let c = inner(outer, p);
        // a `show` or a boxed `when` in a row centres and spaces its blocks as that row does
        let like = tree.get(self.track_above(b).map_or(b, |t| t.0));
        let centre = like.is_some_and(|n| n.mods.centre);
        let kids = self.laid(b);
        let gap = pad_gap(tree, b).or_else(|| like.and_then(|n| n.mods.gap));
        let gap = gap.map_or(0.0, |g| g.0);
        let n = kids.len();
        let mut size = vec![(0.0f32, 0.0f32); n];
        let mut fill: Vec<Option<f32>> = vec![None; n];
        let sizings: Vec<Sizing> = kids.iter().map(|k| self.sizing(*k)).collect();
        let cross = |s: &Sizing| match s.height {
            Some(Size::Fixed(l)) => Some(l.0),
            Some(Size::Fill(_)) => c.h,
            Some(Size::Percent(p)) => c.h.map(|h| h * p / 100.0),
            _ => None,
        };
        for (i, k) in kids.iter().enumerate() {
            let s = sizings[i];
            fill[i] = match s.width {
                Some(Size::Fill(f)) => Some(f),
                None if s.spacer => Some(1.0),
                _ => None,
            };
            if fill[i].is_some() {
                continue;
            }
            let w = match s.width {
                Some(Size::Fixed(l)) => Some(l.0),
                Some(Size::Percent(p)) => c.w.map(|w| w * p / 100.0),
                _ => None,
            };
            size[i] = self.lay(b2, *k, Cons { w, h: cross(&s) });
            // and never wider than the row: a text in it breaks its lines there
            let most = s.at_most.map(|m| c.w.map_or(m, |room| m.min(room)));
            if let Some(most) = most.filter(|m| w.is_none() && size[i].0 > *m) {
                let w = Some(most);
                size[i] = self.lay(b2, *k, Cons { w, h: cross(&s) });
            }
        }
        // a block that is empty (a `when` with its condition false, a `switch` with nothing to show) takes no gap
        let mut hidden: Vec<bool> = (0..n)
            .map(|i| fill[i].is_none() && size[i] == (0.0, 0.0))
            .collect();
        let used = |hidden: &[bool], size: &[(f32, f32)]| {
            let shown: Vec<usize> = (0..n).filter(|i| !hidden[*i]).collect();
            shown.iter().map(|i| size[*i].0).sum::<f32>()
                + gap * shown.len().saturating_sub(1) as f32
        };
        // too narrow: a text that may have only a share of the row is cut to it first; what fills the row wants its words
        let mut wants = 0.0;
        if c.w.is_some() && sizings.iter().any(|s| s.share.is_some()) {
            for (i, k) in kids.iter().enumerate().filter(|(i, _)| fill[*i].is_some()) {
                let h = cross(&sizings[i]);
                wants += self.lay(b2, *k, Cons { w: None, h }).0;
            }
        }
        if let Some(room) = c.w.filter(|room| used(&hidden, &size) + wants > *room) {
            for (i, k) in kids.iter().enumerate() {
                let most = sizings[i].share.map(|share| room * share);
                if let Some(w) = most.filter(|w| *w < size[i].0) {
                    let h = cross(&sizings[i]);
                    size[i] = self.lay(b2, *k, Cons { w: Some(w), h });
                }
            }
        }
        if let Some(room) = c.w {
            let mut ranks: Vec<u32> = sizings.iter().filter_map(|s| s.drop).collect();
            ranks.sort_unstable();
            ranks.dedup();
            for r in ranks {
                if used(&hidden, &size) <= room {
                    break;
                }
                for i in 0..n {
                    if sizings[i].drop == Some(r) {
                        hidden[i] = true;
                    }
                }
            }
        }
        // still too wide: the texts that may be cut give up what is over, first first (in a row that keeps its first,
        // last first), and last those that have only a share already
        if let Some(room) = c.w {
            let mut over = used(&hidden, &size) - room;
            let first_kept = tree.get(b).is_some_and(|n| n.mods.first_kept);
            let mut order: Vec<(usize, &BlockId)> = kids.iter().enumerate().collect();
            order.sort_by_key(|(i, _)| {
                let turn = if first_kept { n - *i } else { *i };
                (sizings[*i].share.is_some(), turn)
            });
            for (i, k) in order {
                if over <= 0.0 || hidden[i] || fill[i].is_some() || !sizings[i].cut {
                    continue;
                }
                // a block with room at its sides (a chip) keeps that and the room of one mark: it never shrinks to nothing
                let pad = pad_of(tree, *k);
                let sides = pad.left + pad.right;
                let least = if sides > 0.0 {
                    (sides + crate::kit::size::CHEVRON).min(size[i].0)
                } else {
                    0.0
                };
                let w = (size[i].0 - over).max(least);
                over -= size[i].0 - w;
                let h = cross(&sizings[i]);
                size[i] = self.lay(b2, *k, Cons { w: Some(w), h });
            }
        }
        let free = c.w.map(|room| (room - used(&hidden, &size)).max(0.0));
        let weights: f32 = (0..n).filter(|i| !hidden[*i]).filter_map(|i| fill[i]).sum();
        for (i, k) in kids.iter().enumerate() {
            let Some(f) = fill[i].filter(|_| !hidden[i]) else {
                continue;
            };
            let w = free.map(|free| {
                if weights > 0.0 {
                    free * f / weights
                } else {
                    0.0
                }
            });
            size[i] = self.lay(
                b2,
                *k,
                Cons {
                    w,
                    h: cross(&sizings[i]),
                },
            );
        }
        let tall = (0..n)
            .filter(|i| !hidden[*i])
            .map(|i| size[i].1)
            .fold(0.0f32, f32::max);
        let room = c.h.unwrap_or(tall);
        let mut x = 0.0f32;
        let mut out = Vec::with_capacity(n);
        let mut shown = 0;
        for (i, k) in kids.iter().enumerate() {
            if hidden[i] {
                out.push((*k, None));
                continue;
            }
            if shown > 0 {
                x += gap;
            }
            shown += 1;
            let dy = if centre {
                ((room - size[i].1) / 2.0).max(0.0)
            } else {
                0.0
            };
            out.push((*k, Some((p.left + x, p.top + dy))));
            x += size[i].0;
        }
        let size = (
            outer.w.unwrap_or(x + p.left + p.right),
            outer.h.unwrap_or(tall + p.top + p.bottom),
        );
        Out::of(size, out)
    }

    /// A strip: an icon, words and buttons. All on one line, the buttons at the right, when they fit; else the buttons go
    /// below the words, at the left, on as many lines as they need, and the words have what the icon leaves. A button is
    /// never cut. A text after the words is one that must be read: when the two do not fit on one line, it goes to a line of
    /// its own under them.
    fn strip(&mut self, b2: &saman::Blocking, b: BlockId, outer: Cons) -> Out {
        use crate::kit::size;
        let p = pad_of(self.tree, b);
        let room = inner(outer, p).w;
        let gap = pad_gap(self.tree, b).map_or(0.0, |g| g.0);
        let kids = self.laid(b);
        let given = |s: Sizing| match s.width {
            Some(Size::Fixed(l)) => Some(l.0),
            _ => None,
        };
        let mut sizes = Vec::with_capacity(kids.len());
        for k in &kids {
            let w = given(self.sizing(*k));
            sizes.push(self.lay(b2, *k, Cons { w, h: None }));
        }
        let own = kids.get(2).and_then(|k| self.tree.get(*k));
        let own = own.is_some_and(|n| matches!(n.kind, Kind::Text { .. }));
        let head = kids.len().min(if own { 3 } else { 2 });
        // the room after a part
        let after = |i: usize| if own && i == 1 { size::S1 } else { gap };
        let whole = (0..sizes.len())
            .map(|i| {
                let gap = if i + 1 < sizes.len() { after(i) } else { 0.0 };
                sizes[i].0 + gap
            })
            .sum::<f32>();
        let mut at = Vec::with_capacity(kids.len());
        let high = if room.is_none_or(|room| whole <= room) {
            let mut tall = sizes.iter().map(|s| s.1).fold(size::HEAD, f32::max);
            // words of several lines do not touch the edges
            if tall > size::HEAD {
                tall += 2.0 * size::STRIP_PAD;
            }
            let mut x = 0.0;
            for (i, s) in sizes.iter().enumerate() {
                if i == head {
                    x += room.map_or(0.0, |room| room - whole);
                }
                at.push((p.left + x, (tall - s.1) / 2.0));
                x += s.0 + after(i);
            }
            tall
        } else {
            let room = room.unwrap_or(whole);
            // the words, in what is before them on their line
            let before = sizes.first().map_or(0.0, |s| s.0 + gap);
            // the text after the words stays beside them while the two fit
            let beside = own && before + sizes[1].0 + size::S1 + sizes[2].0 <= room;
            if !beside {
                for (size, k) in sizes.iter_mut().zip(&kids).take(head).skip(1) {
                    let w = Some((room - before).max(0.0));
                    *size = self.lay(b2, *k, Cons { w, h: None });
                }
            }
            let tall = |s: &[(f32, f32)]| s.iter().map(|s| s.1).fold(0.0f32, f32::max);
            let first = &sizes[..if beside { head } else { head.min(2) }];
            let (mut x, mut y, mut line) = (0.0, size::STRIP_PAD, tall(first));
            for (i, s) in sizes.iter().enumerate() {
                if own && i == 2 && !beside {
                    x = before;
                    y += line + size::S1;
                    line = s.1;
                } else if i == head || (i > head && x + s.0 > room) {
                    x = 0.0;
                    y += line + size::S1;
                    line = tall(&sizes[i..]);
                }
                at.push((p.left + x, y + (line - s.1) / 2.0));
                x += s.0 + after(i);
            }
            y + line + size::STRIP_PAD
        };
        Out::of(
            (outer.w.unwrap_or(whole + p.left + p.right), high),
            kids.into_iter().zip(at.into_iter().map(Some)).collect(),
        )
    }

    /// A row whose first block is its name and whose second stands beside it: the others stand at its end, and the room
    /// between is free ([`super::free_room`] says what gives way in a narrow one). With no width of its own, or with less
    /// than two blocks, it is a row as any other.
    fn free_room(&mut self, b2: &saman::Blocking, b: BlockId, outer: Cons) -> Out {
        let p = pad_of(self.tree, b);
        let c = inner(outer, p);
        let gap = pad_gap(self.tree, b).map_or(0.0, |g| g.0);
        let kids = self.laid(b);
        let (Some(wide), [_, _, ..]) = (outer.w, kids.as_slice()) else {
            return self.row(b2, b, outer);
        };
        let sizings: Vec<Sizing> = kids.iter().map(|k| self.sizing(*k)).collect();
        let high = |i: usize| match sizings[i].height {
            Some(Size::Fixed(l)) => Some(l.0),
            Some(Size::Fill(_)) => c.h,
            _ => None,
        };
        let mut size = vec![(0.0f32, 0.0f32); kids.len()];
        for (i, k) in kids.iter().enumerate() {
            let w = match sizings[i].width {
                Some(Size::Fixed(l)) => Some(l.0),
                _ => None,
            };
            size[i] = self.lay(b2, *k, Cons { w, h: high(i) });
        }
        let end = wide - p.right;
        // where the parts at the end begin, less a gap: an empty one takes no room
        let before = |all: bool| {
            let there = (2..kids.len()).filter(|i| size[*i] != (0.0, 0.0));
            let there = there.filter(|i| all || sizings[*i].drop.is_none());
            end - there.map(|i| size[i].0 + gap).sum::<f32>()
        };
        let fit = super::free_room::fit(super::free_room::Measured {
            left: p.left,
            name: size[0].0,
            beside: size[1].0,
            gap,
            all: before(true),
            least: before(false),
        });
        let mut x = before(fit.all) + gap;
        // in a window with no room at all it lies over the name, not over the parts at the end
        let beside = (p.left + fit.name + gap).min(x - gap - size[1].0);
        if fit.name < size[0].0 {
            let w = Some(fit.name);
            size[0] = self.lay(b2, kids[0], Cons { w, h: high(0) });
        }
        let tall = size.iter().map(|s| s.1).fold(0.0f32, f32::max);
        let room = c.h.unwrap_or(tall);
        let mut out = Vec::with_capacity(kids.len());
        for (i, k) in kids.iter().enumerate() {
            let y = p.top + ((room - size[i].1) / 2.0).max(0.0);
            let gone = size[i] == (0.0, 0.0) || (i > 1 && !fit.all && sizings[i].drop.is_some());
            let at = match i {
                0 => Some((p.left, y)),
                1 => Some((beside, y)),
                _ if gone => None,
                _ => {
                    let at = x;
                    x += size[i].0 + gap;
                    Some((at, y))
                }
            };
            out.push((*k, at));
        }
        let high = outer.h.unwrap_or(tall + p.top + p.bottom);
        Out::of((wide, high), out)
    }

    /// A row that goes on in more lines: each block as wide as it says or as its content, and at most as wide as the row;
    /// one that does not fit beside the ones before it starts a new line. The blocks of a line stand in its middle.
    fn flow(&mut self, b2: &saman::Blocking, b: BlockId, outer: Cons) -> Out {
        let p = pad_of(self.tree, b);
        let room = inner(outer, p).w;
        let gap = pad_gap(self.tree, b).map_or(0.0, |g| g.0);
        let end = self.tree.get(b).and_then(|n| n.mods.flow) == Some(Flow::End);
        let kids = self.laid(b);
        let mut lines: Vec<Vec<(BlockId, (f32, f32))>> = vec![Vec::new()];
        let mut x = 0.0f32;
        let mut hidden = Vec::new();
        for k in kids {
            let own = self.sizing(k);
            let fixed = |size: Option<Size>| match size {
                Some(Size::Fixed(l)) => Some(l.0),
                _ => None,
            };
            let (w, h) = (fixed(own.width), fixed(own.height));
            let mut s = self.lay(b2, k, Cons { w, h });
            if s == (0.0, 0.0) {
                hidden.push((k, None));
                continue;
            }
            if let Some(room) = room.filter(|room| s.0 > *room) {
                let w = Some(room);
                s = self.lay(b2, k, Cons { w, h });
            }
            let line_is_new = lines.last().is_none_or(Vec::is_empty);
            if !line_is_new && room.is_some_and(|room| x + gap + s.0 > room) {
                lines.push(Vec::new());
                x = 0.0;
            } else if !line_is_new {
                x += gap;
            }
            x += s.0;
            if let Some(line) = lines.last_mut() {
                line.push((k, s));
            }
        }
        let mut out = hidden;
        let (mut y, mut wide) = (0.0f32, 0.0f32);
        for (i, line) in lines.iter().filter(|l| !l.is_empty()).enumerate() {
            if i > 0 {
                y += gap;
            }
            let tall = line.iter().map(|(_, s)| s.1).fold(0.0f32, f32::max);
            let long = line.iter().map(|(_, s)| s.0).sum::<f32>()
                + gap * line.len().saturating_sub(1) as f32;
            wide = wide.max(long);
            let mut x = match room {
                Some(room) if end => (room - long).max(0.0),
                _ => 0.0,
            };
            for (k, s) in line {
                let at = (p.left + x, p.top + y + (tall - s.1) / 2.0);
                out.push((*k, Some(at)));
                x += s.0 + gap;
            }
            y += tall;
        }
        // the blocks in their own order: the next pass compares them with it
        let order = self.laid(b);
        out.sort_by_key(|(k, _)| order.iter().position(|x| x == k));
        let size = (
            outer.w.unwrap_or(wide + p.left + p.right),
            outer.h.unwrap_or(y + p.top + p.bottom),
        );
        Out::of(size, out)
    }

    /// A split: its two sides share its width half and half and take its height (each scrolls inside it).
    fn split(&mut self, b2: &saman::Blocking, b: BlockId, c: Cons) -> Out {
        let kids = self.tree.children(b);
        let half = c.w.map(|w| w / 2.0);
        let mut out = Vec::with_capacity(kids.len());
        let mut tall = 0.0f32;
        for (i, k) in kids.iter().enumerate() {
            if i > 1 {
                out.push((*k, None));
                continue;
            }
            let s = self.lay(b2, *k, Cons { w: half, h: c.h });
            out.push((*k, Some((half.unwrap_or(s.0) * i as f32, 0.0))));
            tall = tall.max(s.1);
        }
        Out::of((c.w.unwrap_or(0.0), c.h.unwrap_or(tall)), out)
    }

    /// A stack: its blocks over each other at its top left, in z order; a `place`d one takes its content's size (its
    /// position is the frame's, never the layout's: a move lays nothing out), and so does one at the foot, which stands in
    /// the middle over the stack's lower edge; the others have its width.
    fn stack(&mut self, b2: &saman::Blocking, b: BlockId, c: Cons) -> Out {
        let kids = self.tree.children(b);
        let (mut wide, mut tall) = (0.0f32, 0.0f32);
        let mut out = Vec::with_capacity(kids.len());
        let fixed = |s: Option<Size>, room: Option<f32>| match s {
            Some(Size::Fixed(l)) => Some(l.0),
            Some(Size::Percent(p)) => room.map(|r| r * p / 100.0),
            _ => room,
        };
        // a minimap takes the stack's height, or its tallest block's: it is laid out after the others
        let (maps, rest): (Vec<BlockId>, Vec<BlockId>) = kids.iter().partition(|k| {
            matches!(
                self.tree.get(**k).map(|n| &n.kind),
                Some(Kind::Minimap { .. })
            )
        });
        let mut feet = Vec::new();
        for k in rest.into_iter().chain(maps.iter().copied()) {
            let n = self.tree.get(k);
            let placed = matches!(n.map(|n| &n.kind), Some(Kind::Place { .. }));
            let foot = n.is_some_and(|n| n.mods.foot);
            let popup = n.and_then(|n| n.mods.popup);
            let s = if placed || foot || popup.is_some() {
                self.lay(b2, k, Cons { w: None, h: None })
            } else if maps.contains(&k) {
                let h = c.h.unwrap_or(tall);
                self.lay(b2, k, Cons { w: c.w, h: Some(h) })
            } else {
                let sz = self.sizing(k);
                let w = fixed(sz.width, c.w);
                let h = match sz.height {
                    None => None,
                    some => fixed(some, c.h),
                };
                self.lay(b2, k, Cons { w, h })
            };
            // a popup takes no room in its stack
            if popup.is_none() {
                wide = wide.max(s.0);
                tall = tall.max(s.1);
            }
            if foot {
                feet.push((out.len(), s));
            }
            out.push((k, Some((0.0, popup.unwrap_or(0.0)))));
        }
        let size = (c.w.unwrap_or(wide), c.h.unwrap_or(tall));
        for (i, s) in feet {
            let x = ((size.0 - s.0) / 2.0).max(0.0);
            out[i].1 = Some((x, (size.1 - s.1 - PAD).max(0.0)));
        }
        // in z order again
        out.sort_by_key(|(k, _)| kids.iter().position(|x| x == k));
        Out::of(size, out)
    }

    /// A column (and a card, a branch, an item, a presentation, a root): its blocks stretch to its width unless they
    /// say otherwise; content heights first, then the fills share what is left of a height it was given.
    fn column(&mut self, b2: &saman::Blocking, b: BlockId, outer: Cons) -> Out {
        let tree = self.tree;
        let p = pad_of(tree, b);
        let c = inner(outer, p);
        let kids = self.laid(b);
        let like = self.track_above(b).and_then(|t| tree.get(t.0));
        let gap = pad_gap(tree, b).or_else(|| like.and_then(|n| n.mods.gap));
        let gap = gap.map_or(0.0, |g| g.0);
        let n = kids.len();
        let mut size = vec![(0.0f32, 0.0f32); n];
        let sizings: Vec<Sizing> = kids.iter().map(|k| self.sizing(*k)).collect();
        let width = |s: &Sizing| match s.width {
            Some(Size::Fixed(l)) => Some(l.0),
            Some(Size::Percent(p)) => c.w.map(|w| w * p / 100.0),
            Some(Size::Fit) => None,
            _ => c.w,
        };
        let fill: Vec<Option<f32>> = sizings
            .iter()
            .map(|s| match s.height {
                Some(Size::Fill(f)) => Some(f),
                None if s.spacer => Some(1.0),
                _ => None,
            })
            .collect();
        for (i, k) in kids.iter().enumerate() {
            if fill[i].is_some() {
                continue;
            }
            let s = sizings[i];
            let h = match s.height {
                Some(Size::Fixed(l)) => Some(l.0),
                Some(Size::Percent(p)) => c.h.map(|h| h * p / 100.0),
                _ => None,
            };
            size[i] = self.lay(b2, *k, Cons { w: width(&s), h });
        }
        // a block that is empty (a `when` with its condition false, a `switch` with nothing to show) takes no gap
        let empty: Vec<bool> = (0..n)
            .map(|i| fill[i].is_none() && size[i] == (0.0, 0.0))
            .collect();
        let gaps = gap * (empty.iter().filter(|e| !**e).count()).saturating_sub(1) as f32;
        let used: f32 = size.iter().map(|s| s.1).sum::<f32>() + gaps;
        // a list that may shrink gives up what is over, and is laid out in the height that it has then
        let mut over = c.h.map_or(0.0, |h| (used - h).max(0.0));
        for (i, k) in kids.iter().enumerate() {
            if !sizings[i].shrink || c.h.is_none() || empty[i] {
                continue;
            }
            let h = (size[i].1 - over).max(0.0);
            over -= size[i].1 - h;
            let w = width(&sizings[i]);
            size[i] = self.lay(b2, *k, Cons { w, h: Some(h) });
        }
        let used: f32 = size.iter().map(|s| s.1).sum::<f32>() + gaps;
        let free = c.h.map(|h| (h - used).max(0.0));
        let weights: f32 = fill.iter().flatten().sum();
        for (i, k) in kids.iter().enumerate() {
            let Some(f) = fill[i] else { continue };
            let h = free.map(|free| {
                if weights > 0.0 {
                    free * f / weights
                } else {
                    0.0
                }
            });
            size[i] = self.lay(
                b2,
                *k,
                Cons {
                    w: width(&sizings[i]),
                    h,
                },
            );
        }
        // a column with `centre` sets its blocks in the middle: each as wide as its content, and the whole of them in the
        // middle of the height it was given
        let centre = tree.get(b).is_some_and(|x| x.mods.centre);
        if centre && let Some(room) = c.w {
            for (i, k) in kids.iter().enumerate() {
                if fill[i].is_none() && !empty[i] && sizings[i].width.is_none() {
                    let h = Some(size[i].1);
                    let fit = self.lay(b2, *k, Cons { w: None, h });
                    size[i] = if fit.0 > room {
                        self.lay(b2, *k, Cons { w: c.w, h })
                    } else {
                        fit
                    };
                }
            }
        }
        let taken: f32 = size.iter().map(|s| s.1).sum::<f32>() + gaps;
        let mut y = match c.h {
            Some(h) if centre => ((h - taken) / 2.0).max(0.0),
            _ => 0.0,
        };
        let mut wide = 0.0f32;
        let mut out = Vec::with_capacity(n);
        let mut shown = 0;
        for (i, k) in kids.iter().enumerate() {
            if !empty[i] {
                if shown > 0 {
                    y += gap;
                }
                shown += 1;
            }
            let x = match c.w {
                Some(room) if centre => ((room - size[i].0) / 2.0).max(0.0),
                _ => 0.0,
            };
            out.push((*k, Some((p.left + x, p.top + y))));
            y += size[i].1;
            wide = wide.max(size[i].0);
        }
        let size = (
            outer.w.unwrap_or(wide + p.left + p.right),
            outer.h.unwrap_or(y + p.top + p.bottom),
        );
        Out::of(size, out)
    }

    /// A windowed list: its built rows are measured, then placed from its anchor (the anchor's row at its offset, the
    /// rows below it down, the rows above it up), the rows not built at the estimate. When the rows in view are not
    /// the ones built, the list asks for its new window, and the frame builds it and lays out again.
    /// The list's gap is a part of each row's height: the room after it.
    fn list(&mut self, b2: &saman::Blocking, b: BlockId, c: Cons) -> Out {
        let tree = self.tree;
        let Some(n) = tree.get(b) else {
            return Out::leaf((0.0, 0.0));
        };
        let Kind::Each {
            list, view, items, ..
        } = &n.kind
        else {
            return Out::leaf((0.0, 0.0));
        };
        let len = list.len_now(self.e);
        let line = self.line(b2, TextRole::Ui);
        let mut heights = self
            .lay
            .heights
            .remove(&b)
            .unwrap_or_else(|| Heights::new(Lp(line)));
        let mut hs = Vec::with_capacity(items.len());
        let mut wide = 0.0f32;
        let gap = pad_gap(tree, b).map_or(0.0, |g| g.0);
        for (k, id) in items {
            let s = self.lay(b2, *id, Cons { w: c.w, h: None });
            heights.set(*k, Lp(s.1 + gap));
            hs.push(s.1 + gap);
            wide = wide.max(s.0);
        }
        let built: HashSet<tafl::Key> = items.iter().map(|(k, _)| *k).collect();
        heights.retain(|k| built.contains(&k));
        let est = heights.estimate().0;
        let height = c.h.unwrap_or_else(|| match n.mods.max_rows {
            Some(m) => est * m.min(len) as f32,
            None => {
                let all = heights.total(len).0;
                n.mods.max_height.map_or(all, |most| all.min(most))
            }
        });
        self.lay.heights.insert(b, heights);
        let mut anchor = self.lay.anchors.get(&b).copied();
        let gone = anchor.is_some_and(|x| list.index_now(self.e, x.key).is_none());
        let (mut a, mut off) = self.lay.held(self.e, b, *list);
        // the rows built are the view's rows and one screen of overscan above (`Ui::list`'s formula)
        let (first, count) = self.e.peek(*view);
        let start = first.saturating_sub(count);
        let h_of = |i: usize| {
            if i >= start && i < start + hs.len() {
                hs[i - start]
            } else {
                est
            }
        };
        let sum = |lo: usize, hi: usize| {
            let (blo, bhi) = (lo.max(start), hi.min(start + hs.len()));
            let inside: f32 = if blo < bhi {
                hs[blo - start..bhi - start].iter().sum()
            } else {
                0.0
            };
            inside + est * (hi - lo - bhi.saturating_sub(blo).min(hi - lo)) as f32
        };
        // a list that was given no height is only measured: its position stays
        let bounded = c.h.is_some() || n.mods.max_rows.is_some() || n.mods.max_height.is_some();
        let was = (a, off);
        // a row that was asked for before the rows were there comes into view, whole, and only when it is out of it
        if bounded && let Some(k) = self.lay.shows.get(&b).copied() {
            let row = list.index_now(self.e, k);
            if let Some(i) = row {
                let top = if i >= a {
                    off + sum(a, i)
                } else {
                    off - sum(i, a)
                };
                if top < 0.0 {
                    (a, off) = (i, 0.0);
                } else if top + h_of(i) > height {
                    (a, off) = (i, (height - h_of(i)).max(0.0));
                }
            }
            // until the row is built, its place is an estimate
            if row.is_none() || built.contains(&k) {
                self.lay.shows.remove(&b);
            }
        }
        // a list that follows its end stands on it until the user moves it away
        let follow = n.mods.follow && bounded && len > 0;
        if follow && !self.lay.loose.contains(&b) {
            (a, off) = (len - 1, height - h_of(len - 1));
        }
        // the one limit of a list's position, whatever moved it (a key, a filter, a resize, the wheel): no room is left
        // above the first row, nor below the last while rows stand above the view
        if len > 0 && bounded {
            let under = height - (off + sum(a, len));
            if under > 0.0 {
                off += under;
            }
            // the first row would stand below the top: the list starts there. A short list that follows its end stands on
            // its foot
            let limit = if follow {
                (height - sum(0, len)).max(0.0)
            } else {
                0.0
            };
            if off - sum(0, a) > limit {
                (a, off) = (0, limit);
            }
            if ((a, off) != was || gone)
                && let Some(key) = list.key_now(self.e, a)
            {
                let held = Anchor {
                    key,
                    offset: Lp(off),
                };
                self.lay.anchors.insert(b, held);
                anchor = Some(held);
            }
        }
        // (the sums are of floats: a part of a pixel is no line)
        let below = off + sum(a, len) - height;
        if follow && below <= 0.5 && start + hs.len() >= len {
            self.lay.loose.remove(&b);
        }
        let want = if len == 0 {
            (0, 0)
        } else {
            let (mut top, mut y) = (a, off);
            while top > 0 && y > 0.0 {
                top -= 1;
                y -= h_of(top).max(1.0);
            }
            let (mut end, mut y) = (a, off);
            while end < len && y < height {
                y += h_of(end).max(1.0);
                end += 1;
            }
            (top, end - top)
        };
        if let Some(rest) = n.mods.rest {
            let now = match rest.line {
                Some(line) => (
                    ((below - 0.5) / line).ceil().max(0.0) as usize,
                    sum(0, len) > height + 0.5,
                ),
                None => (len - (want.0 + want.1), below > 0.5),
            };
            self.rests.retain(|(x, _)| *x != b);
            if self.e.peek(rest.now) != now {
                self.rests.push((b, now));
            }
        }
        // the last time that the list is laid out in a pass says which rows are in view
        self.windows.retain(|(x, ..)| *x != b);
        if want != (first, count) {
            self.windows.push((b, want.0, want.1));
        }
        let mut tops = Vec::with_capacity(items.len());
        let kids = items
            .iter()
            .enumerate()
            .map(|(j, (key, id))| {
                let i = start + j;
                let y = if i >= a {
                    off + sum(a, i)
                } else {
                    off - sum(i, a)
                };
                tops.push((*key, y));
                (*id, Some((0.0, y)))
            })
            .collect();
        if bounded {
            self.lay.tops.insert(b, tops);
        }
        if n.mods.thumb {
            self.lay.bars.insert(b, (sum(0, a) - off, sum(0, len)));
        }
        Out {
            list: Some((anchor, len)),
            ..Out::of((c.w.unwrap_or(wide), height), kids)
        }
    }
}

//! The object graph of a stopped program as cards with lines (docs/guide/debugging.md, "The object graph"). The hub lays
//! the cards out in cells; this draws the ones that are in sight, at the offset that scrolling and the keys move.

use std::sync::Arc;

use kvardi::Lp;
use mot::Token as T;
use runstav::methods::debug_heap::{DebugHeapGraph, HeapCard};

/// The size of a cell of the hub's layout.
const CELL_W: f32 = 7.5;
const CELL_H: f32 = 22.0;
/// The objects of a graph that is drawn without being asked for more, and the most that the hub draws.
pub(super) const MOST: u32 = 200;
/// The field of a hit on a card's title row.
pub(super) const TITLE: u32 = u32::MAX;
/// The fields that a card has rows for; the rest are one "+N more" row (the hub's layout).
const FIELDS: usize = 8;

/// One thing that is drawn; HIT is the card and the field that a click on it means.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Item {
    Box {
        at: (f32, f32),
        size: (f32, f32),
        token: T,
        hit: Option<(u32, u32)>,
        label: String,
    },
    Line {
        from: (f32, f32),
        to: (f32, f32),
        token: T,
    },
    Text {
        at: (f32, f32),
        words: String,
        token: T,
    },
}

/// The graph that the page shows and where the user is in it.
#[derive(Default)]
pub(super) struct Graph {
    pub(super) got: Option<DebugHeapGraph>,
    /// The read before this one: what changed, and the cards that are gone.
    before: Option<DebugHeapGraph>,
    /// The chosen card's place in the cards, and the chosen field of it.
    pub(super) card: usize,
    pub(super) field: u32,
    /// How far the cards are moved to the left and up.
    pub(super) offset: (f32, f32),
    /// The user chose the list.
    pub(super) list: bool,
}

impl Graph {
    /// A read of the graph came.
    pub(super) fn take(&mut self, got: DebugHeapGraph) {
        let chosen = self.chosen().map(|c| c.id.clone());
        self.before = self.got.take().filter(|b| b.graph == got.graph);
        let at = chosen.and_then(|id| got.cards.iter().position(|c| c.id == id));
        self.card = at.unwrap_or(0);
        if at.is_none() {
            self.field = TITLE;
        }
        self.got = Some(got);
    }

    fn chosen(&self) -> Option<&HeapCard> {
        self.got.as_ref()?.cards.get(self.card)
    }

    /// Choose the card AT and its FIELD, and move the cards so that it is in a view of SIZE.
    pub(super) fn choose(&mut self, at: usize, field: u32, size: (f32, f32)) {
        self.card = at;
        self.field = field;
        let Some(c) = self.chosen() else {
            return;
        };
        let (x, y) = (c.col as f32 * CELL_W, c.row as f32 * CELL_H);
        let (w, h) = (c.width as f32 * CELL_W, c.height as f32 * CELL_H);
        let within = |off: f32, from: f32, long: f32, room: f32| {
            off.min(from - CELL_H)
                .max(from + long + CELL_H - room)
                .min(from - CELL_H)
                .max(0.0)
        };
        self.offset = (
            within(self.offset.0, x, w, size.0),
            within(self.offset.1, y, h, size.1),
        );
    }

    /// The card next to the chosen one in the direction (DX, DY).
    pub(super) fn toward(&self, dx: i32, dy: i32) -> Option<usize> {
        let got = self.got.as_ref()?;
        let from = self.chosen()?;
        let centre = |c: &HeapCard| {
            (
                f64::from(c.col) + f64::from(c.width) / 2.0,
                f64::from(c.row) * 3.0 + f64::from(c.height) * 1.5,
            )
        };
        let here = centre(from);
        let mut best: Option<(f64, usize)> = None;
        for (i, c) in got.cards.iter().enumerate() {
            let there = centre(c);
            let (x, y) = (there.0 - here.0, there.1 - here.1);
            let ahead = x * f64::from(dx) + y * f64::from(dy);
            let aside = (x * f64::from(dy)).abs() + (y * f64::from(dx)).abs();
            if i == self.card || ahead <= 0.0 {
                continue;
            }
            let far = ahead + aside * 3.0;
            if best.is_none_or(|(d, _)| far < d) {
                best = Some((far, i));
            }
        }
        best.map(|(_, i)| i)
    }

    /// The next field of the chosen card, around.
    pub(super) fn next_field(&mut self) {
        let rows = self.got.as_ref().and_then(|g| {
            let id = &g.cards.get(self.card)?.id;
            Some(
                g.nodes
                    .iter()
                    .find(|n| n.id == *id)?
                    .fields
                    .len()
                    .min(FIELDS),
            )
        });
        let rows = u32::try_from(rows.unwrap_or(0)).unwrap_or(0);
        self.field = match self.field {
            TITLE if rows > 0 => 0,
            TITLE => TITLE,
            f if f + 1 < rows => f + 1,
            _ => TITLE,
        };
    }

    /// The card that the field FIELD of the card AT refers to.
    pub(super) fn target(&self, at: usize, field: u32) -> Option<usize> {
        let got = self.got.as_ref()?;
        let id = &got.cards.get(at)?.id;
        let node = got.nodes.iter().find(|n| n.id == *id)?;
        let to = node.fields.get(usize::try_from(field).ok()?)?.to.as_ref()?;
        got.cards.iter().position(|c| c.id == *to)
    }

    /// What the page says under its title: the number of objects, and that some are not drawn.
    pub(super) fn note(&self) -> String {
        match &self.got {
            None => String::new(),
            Some(g) if g.cut > 0 => format!(
                "{} objects are drawn; {} more are not.",
                g.nodes.len(),
                g.cut
            ),
            Some(g) => format!("{} objects", g.nodes.len()),
        }
    }

    /// Whether there is more to draw on the user's word.
    pub(super) fn more(&self) -> bool {
        self.got
            .as_ref()
            .is_some_and(|g| g.cut > 0 && (g.nodes.len() as u32) < MOST)
    }

    /// What is drawn in a view of SIZE: only what is in sight.
    pub(super) fn draw(&self, size: (f32, f32)) -> Arc<Vec<Item>> {
        let mut out = Vec::new();
        let Some(got) = &self.got else {
            return Arc::new(out);
        };
        let (ox, oy) = self.offset;
        let point = |p: [u32; 2]| (p[0] as f32 * CELL_W - ox, p[1] as f32 * CELL_H - oy);
        let in_sight = |at: (f32, f32), of: (f32, f32)| {
            at.0 < size.0 && at.1 < size.1 && at.0 + of.0 > 0.0 && at.1 + of.1 > 0.0
        };
        let chosen = self.chosen().map(|c| c.id.as_str());
        // the lines first: the cards lie on them; the chosen card's lines come last, in the accent
        let mut edges: Vec<_> = got.edges.iter().collect();
        edges.sort_by_key(|e| Some(e.from.as_str()) == chosen || Some(e.to.as_str()) == chosen);
        for e in edges {
            let ours = Some(e.from.as_str()) == chosen || Some(e.to.as_str()) == chosen;
            let token = if ours { T::Accent } else { T::BorderStrong };
            for pair in e.points.windows(2) {
                let (a, b) = (point(pair[0]), point(pair[1]));
                let from = (a.0.min(b.0), a.1.min(b.1));
                let long = ((a.0 - b.0).abs().max(1.0), (a.1 - b.1).abs().max(1.0));
                if !in_sight(from, long) {
                    continue;
                }
                if e.cut {
                    // a cut reference is drawn in dashes
                    let n = ((long.0 + long.1) / 8.0).floor().max(1.0) as usize;
                    let step = ((b.0 - a.0) / n as f32, (b.1 - a.1) / n as f32);
                    for i in 0..n {
                        let at = (a.0 + step.0 * i as f32, a.1 + step.1 * i as f32);
                        let to = (at.0 + step.0 / 2.0, at.1 + step.1 / 2.0);
                        out.push(Item::Line {
                            from: at,
                            to,
                            token,
                        });
                    }
                } else {
                    out.push(Item::Line {
                        from: a,
                        to: b,
                        token,
                    });
                }
            }
        }
        for (i, c) in got.cards.iter().enumerate() {
            let at = point([c.col, c.row]);
            let of = (c.width as f32 * CELL_W, c.height as f32 * CELL_H);
            if !in_sight(at, of) {
                continue;
            }
            self.card_items(got, u32::try_from(i).unwrap_or(0), at, of, &mut out);
        }
        for c in &got.cuts {
            let at = point([c.col, c.row]);
            if in_sight(at, (c.width as f32 * CELL_W, CELL_H)) {
                out.push(Item::Text {
                    at,
                    words: format!("+{} not shown", c.count),
                    token: T::Subtle,
                });
            }
        }
        // an object that is gone stands pale where it was, once
        if let Some(before) = &self.before {
            for c in before.cards.iter().filter(|c| got.gone.contains(&c.id)) {
                let at = point([c.col, c.row]);
                let of = (c.width as f32 * CELL_W, c.height as f32 * CELL_H);
                if !in_sight(at, of) {
                    continue;
                }
                frame(at, of, T::BorderSubtle, &mut out);
                let node = before.nodes.iter().find(|n| n.id == c.id);
                out.push(Item::Text {
                    at: (at.0 + CELL_W, at.1 + 2.0),
                    words: format!("{} (gone)", node.map_or("", |n| n.ty.as_str())),
                    token: T::Subtle,
                });
            }
        }
        Arc::new(out)
    }

    fn card_items(
        &self,
        got: &DebugHeapGraph,
        i: u32,
        at: (f32, f32),
        of: (f32, f32),
        out: &mut Vec<Item>,
    ) {
        let c = &got.cards[i as usize];
        let Some(node) = got.nodes.iter().find(|n| n.id == c.id) else {
            return;
        };
        let old = self
            .before
            .as_ref()
            .and_then(|b| b.nodes.iter().find(|n| n.id == c.id));
        let chosen = i as usize == self.card;
        out.push(Item::Box {
            at,
            size: of,
            token: T::Panel,
            hit: Some((i, TITLE)),
            label: format!("{} {}", node.ty, node.path),
        });
        let title = if got.added.contains(&c.id) {
            format!("{}  new", node.ty)
        } else {
            node.ty.clone()
        };
        let text = |row: usize| (at.0 + CELL_W, at.1 + row as f32 * CELL_H + 2.0);
        out.push(Item::Text {
            at: text(0),
            words: title,
            token: T::Muted,
        });
        for (f, field) in node.fields.iter().take(FIELDS).enumerate() {
            let changed = old.is_some_and(|o| {
                o.fields
                    .iter()
                    .any(|x| x.name == field.name && x.value != field.value)
            });
            let marked = chosen && self.field as usize == f;
            let row = (at.0, at.1 + (f + 1) as f32 * CELL_H);
            let token = match (marked, changed) {
                (true, _) => T::Sel,
                (false, true) => T::SelQuiet,
                (false, false) => T::Panel,
            };
            out.push(Item::Box {
                at: row,
                size: (of.0, CELL_H),
                token,
                hit: Some((i, u32::try_from(f).unwrap_or(0))),
                label: format!("{} {}", field.name, field.value),
            });
            out.push(Item::Text {
                at: text(f + 1),
                words: format!("{}  {}", field.name, field.value),
                token: if field.to.is_some() { T::Accent } else { T::Fg },
            });
        }
        if node.fields.len() > FIELDS {
            out.push(Item::Text {
                at: text(FIELDS + 1),
                words: format!("+{} more", node.fields.len() - FIELDS),
                token: T::Subtle,
            });
        }
        let ring = if chosen { T::Focus } else { T::BorderStrong };
        frame(at, of, ring, out);
    }
}

/// The four sides of a box.
fn frame(at: (f32, f32), of: (f32, f32), token: T, out: &mut Vec<Item>) {
    let (x, y, w, h) = (at.0, at.1, of.0, of.1);
    for (from, to) in [
        ((x, y), (x + w, y)),
        ((x, y + h), (x + w, y + h)),
        ((x, y), (x, y + h)),
        ((x + w, y), (x + w, y + h)),
    ] {
        out.push(Item::Line { from, to, token });
    }
}

/// How far the cards of GOT can be moved in a view of SIZE.
pub(super) fn most_offset(got: &DebugHeapGraph, size: (f32, f32)) -> (f32, f32) {
    (
        (got.width as f32 * CELL_W - size.0).max(0.0),
        (got.height as f32 * CELL_H - size.1).max(0.0),
    )
}

/// A point of the view for the canvas.
pub(super) fn lp(p: (f32, f32)) -> (Lp, Lp) {
    (Lp(p.0), Lp(p.1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use runstav::methods::debug_heap::{HeapField, HeapNode};

    fn graph(cards: u32) -> DebugHeapGraph {
        let node = |i: u32| HeapNode {
            id: format!("n{i}"),
            ty: "Gate".to_owned(),
            path: format!("gate{i}"),
            fields: vec![HeapField {
                name: "next".to_owned(),
                value: "Gate".to_owned(),
                to: Some(format!("n{}", i + 1)),
                cut: None,
            }],
        };
        let card = |i: u32| HeapCard {
            id: format!("n{i}"),
            col: 3,
            row: i * 3,
            width: 12,
            height: 2,
        };
        DebugHeapGraph {
            graph: "g".to_owned(),
            session: "s".to_owned(),
            expr: String::new(),
            locals: true,
            node: None,
            nodes: (0..cards).map(node).collect(),
            cut: 0,
            cards: (0..cards).map(card).collect(),
            edges: Vec::new(),
            cuts: Vec::new(),
            width: 20,
            height: cards * 3,
            added: Vec::new(),
            changed: Vec::new(),
            gone: Vec::new(),
        }
    }

    // Catches: a graph of many objects that draws each of them at each move, and arrows that leave the chosen card
    // out of sight
    #[test]
    fn two_hundred_cards_draw_only_those_in_sight_and_the_keys_keep_the_chosen_one_in_it() {
        let mut g = Graph::default();
        g.take(graph(200));
        let size = (600.0, 400.0);
        let boxes = |g: &Graph| {
            let drawn = g.draw(size);
            let all = drawn.iter().filter(|i| {
                matches!(
                    i,
                    Item::Box {
                        hit: Some((_, TITLE)),
                        ..
                    }
                )
            });
            all.count()
        };
        assert!((5..=8).contains(&boxes(&g)), "{}", boxes(&g));
        for _ in 0..40 {
            let next = g.toward(0, 1).expect("a card below");
            g.choose(next, TITLE, size);
        }
        assert_eq!(g.card, 40);
        let y = 40.0 * 3.0 * CELL_H - g.offset.1;
        assert!((0.0..size.1).contains(&y), "{y}");
        assert!(boxes(&g) <= 8);
        assert_eq!(g.target(40, 0), Some(41));
    }
}

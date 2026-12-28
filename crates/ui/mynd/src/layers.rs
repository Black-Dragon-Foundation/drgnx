//! A window's layers: the `Content` layer, and one `Floating` layer per overlay card (docs/develop/ui.md, "The frame"). A card keeps its layer id while it shows, so a change under it never damages it and moving it is the
//! layer's position, not a redraw of what it covered.
//!
//! This is the one store of what each layer drew last, and of where the text of each view stood then; the frame is its
//! only writer. A view that scrolled is a [`Move`] of the window's picture: the raster moves the pixels, and the damage is
//! what differs after it ([`crate::damage`]).

use std::collections::HashMap;
use std::sync::Arc;

use glitnir::committed::Committed;
use glitnir::geom::Rect;
use glitnir::layer::{LayerCommit, LayerId, LayerKind, LayerProps, Move};
use glitnir::prim::Prim;

use kvardi::Px;

use crate::block::{BlockId, BlockName};
use crate::items::Float;

/// The content layer's id in a window's frame.
pub(crate) const CONTENT: LayerId = LayerId(1);

/// Where the text of a view stood in a frame: the view's block and its pane, the AREA that its rows are drawn in (device
/// px), the height of a LINE, and how far the text is scrolled (AT, device px from its start). A frame whose view
/// differs in AT only is a scroll.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Stand {
    pub name: BlockName,
    pub pane: tafl::Key,
    pub area: Rect,
    pub line: i32,
    pub at: i64,
}

/// Each window's layers and what each drew in its last frame.
#[derive(Default)]
pub(crate) struct Layers {
    /// The floating layer of each overlay card that shows, per window.
    ids: HashMap<(u64, BlockId), LayerId>,
    /// The next floating layer's id (above `CONTENT`).
    next: u32,
    /// Each layer's display items of its last frame, in drawing order.
    drawn: HashMap<(u64, LayerId), Vec<Prim>>,
    /// Where the text of each window's views stood in its last frame.
    stands: HashMap<u64, Vec<Stand>>,
}

impl Layers {
    /// Window WINDOW's commits for this frame's items: BASE for the content layer, FLOATS for the overlay cards and the
    /// placed children (each in its own coordinates, at its origin), over FULL (device px). A layer that changed has
    /// its scene and its damage; a new floating layer's damage is its own items' reach (it covered nothing before), and
    /// one whose block went commits an empty scene over its old reach once. A floating layer that only moved commits
    /// its new position, no scene and no damage. A view of STANDS that scrolled since the last frame is a move of the
    /// window's picture, with the content layer.
    pub fn commits(
        &mut self,
        window: u64,
        base: Vec<Prim>,
        floats: Vec<Float>,
        stands: Vec<Stand>,
        full: Rect,
    ) -> Vec<LayerCommit> {
        // a layer that is not at the window's origin has its items in other coordinates than the picture
        let still = floats.iter().all(|(_, _, origin)| *origin == (0, 0));
        let moves = self.moves(window, stands, full, still);
        let mut content = self.commit(window, CONTENT, base, full, &moves);
        content.damage.extend(moves.iter().map(Move::exposed));
        let mut out = vec![content];
        let mut live = Vec::with_capacity(floats.len());
        for (b, prims, (x, y)) in floats {
            let id = match self.ids.get(&(window, b)) {
                Some(id) => *id,
                None => {
                    self.next = self.next.max(CONTENT.0) + 1;
                    let id = LayerId(self.next);
                    self.ids.insert((window, b), id);
                    id
                }
            };
            live.push(id);
            let mut c = self.commit(window, id, prims, full, &moves);
            c.props.pos = (Px(x), Px(y));
            out.push(c);
        }
        let gone: Vec<(BlockId, LayerId)> = self
            .ids
            .iter()
            .filter(|((w, _), id)| *w == window && !live.contains(id))
            .map(|((_, b), id)| (*b, *id))
            .collect();
        for (b, id) in gone {
            self.ids.remove(&(window, b));
            let old = self.drawn.remove(&(window, id)).unwrap_or_default();
            out.push(LayerCommit {
                id,
                kind: LayerKind::Floating,
                scene: Some(Committed::one(full, Vec::new())),
                damage: crate::damage::diff(Some(&old), &[], full, &moves).damage,
                moves: Vec::new(),
                props: LayerProps::default(),
            });
        }
        if let Some(content) = out.first_mut() {
            content.moves = moves;
        }
        out
    }

    /// Window WINDOW's layers drew nothing before: the next commits carry every item as damage (a frame the compositor
    /// never showed is drawn again whole).
    pub fn forget(&mut self, window: u64) {
        self.drawn.retain(|(w, _), _| *w != window);
        self.stands.remove(&window);
    }

    /// The moves of window WINDOW's picture (FULL) from its last frame to one whose views stand at STANDS: none when the
    /// layers are not STILL, or when two of them would overlap.
    fn moves(&mut self, window: u64, stands: Vec<Stand>, full: Rect, still: bool) -> Vec<Move> {
        let old = self
            .stands
            .insert(window, stands.clone())
            .unwrap_or_default();
        let moves: Vec<Move> = stands
            .iter()
            .filter_map(|n| {
                // the same view in the same place: only how far it is scrolled differs
                let o = old.iter().find(|o| Stand { at: n.at, ..**o } == *n)?;
                let dy = i32::try_from(o.at.saturating_sub(n.at)).ok()?;
                let band = n.area.intersect(&full);
                (dy != 0 && dy.saturating_abs() < band.h).then_some(Move { band, dy: Px(dy) })
            })
            .collect();
        let apart = moves.iter().enumerate().all(|(i, m)| {
            let rest = &moves[i + 1..];
            rest.iter().all(|o| o.band.intersect(&m.band).is_empty())
        });
        if still && apart { moves } else { Vec::new() }
    }

    /// Layer ID's commit for PRIMS after MOVES: with its scene when anything changed, or when what it drew last is not known
    /// here (the raster may still hold a scene from before [`Layers::forget`]: one with no items takes its place too). A
    /// floating layer with nothing drawn before covered nothing: its damage is only what it draws now.
    fn commit(
        &mut self,
        window: u64,
        id: LayerId,
        prims: Vec<Prim>,
        full: Rect,
        moves: &[Move],
    ) -> LayerCommit {
        let old = self.drawn.get(&(window, id)).map(Vec::as_slice);
        let unknown = old.is_none();
        let (kind, old) = if id == CONTENT {
            (LayerKind::Content, old)
        } else {
            (LayerKind::Floating, old.or(Some(&[])))
        };
        let crate::damage::Diff { damage, changed } = crate::damage::diff(old, &prims, full, moves);
        // an item that went with the text damages nothing, and its scene is a new one all the same
        let new_scene = unknown || !damage.is_empty() || (changed && !moves.is_empty());
        let scene: Option<Arc<Committed>> = new_scene.then(|| Committed::one(full, prims.clone()));
        self.drawn.insert((window, id), prims);
        LayerCommit {
            id,
            kind,
            scene,
            damage,
            moves: Vec::new(),
            props: LayerProps::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glitnir::backing::Backing;
    use glitnir::prim::Axis;
    use std::collections::BTreeMap;

    const BG: u32 = 0xff20_2020;
    const SHADE: u32 = 0x6000_0000;
    const EDGE: u32 = 0x8080_8080;
    const W: i32 = 64;
    const H: i32 = 90;
    /// The height of a row.
    const ROW: i32 = 6;

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect::new(Px(x), Px(y), Px(w), Px(h))
    }

    fn quad(id: u64, rect: Rect, radius: f32, fill: u32) -> Prim {
        Prim::Quad {
            id,
            rect,
            radius,
            fill,
        }
    }

    fn shadow(id: u64, rect: Rect) -> Prim {
        Prim::Shadow {
            id,
            rect,
            radius: 6.0,
            blur: 6.0,
            offset: (0.0, 2.0),
            spread: 0.0,
            argb: SHADE,
        }
    }

    /// A fixed row of numbers that look random.
    struct Dice(u32);

    impl Dice {
        fn roll(&mut self, sides: i32) -> i32 {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((self.0 >> 16) % sides.unsigned_abs()) as i32
        }
    }

    /// What the window shows at one time.
    #[derive(Clone, Copy, Debug)]
    struct Look {
        /// How far the rows are scrolled, and the row that has another colour.
        at: i32,
        current: i32,
        /// The top of the notice over the rows, when one shows.
        notice: Option<i32>,
        /// A clip that does not move is round some of the rows.
        clipped: bool,
    }

    const AREA: Rect = Rect::new(Px(6), Px(10), Px(50), Px(66));

    /// A card with rows, with a band of two colours and a translucent badge that do not move over them; and the notice.
    fn items(l: Look) -> (Vec<Prim>, Vec<Float>, Vec<Stand>) {
        let card = r(4, 4, 56, 74);
        let mut base = vec![
            quad(1, r(0, 0, W, H), 0.0, BG),
            shadow(2, card),
            quad(3, card, 7.0, 0xff30_3848),
            Prim::Ring {
                id: 4,
                rect: card,
                radius: 7.0,
                width: 1,
                argb: EDGE,
            },
        ];
        if l.clipped {
            base.push(Prim::Clip {
                id: 5,
                rect: r(0, 25, 40, 30),
            });
        }
        for row in l.at / ROW..=(l.at + AREA.h) / ROW {
            let whole = r(AREA.x, AREA.y + row * ROW - l.at, 50, ROW).intersect(&AREA);
            let id = 100 + row as u64;
            let fill = if row == l.current {
                0x8000_4080
            } else {
                0xff00_0000 | (row as u32 * 0x0011_0d07)
            };
            base.push(quad(id, whole, 0.0, fill));
            // a chip with round corners, as a selection has
            let chip = Rect {
                w: 10 + row % 20,
                ..whole
            };
            base.push(quad(1000 + id, chip, 2.0, 0x7070_2000));
        }
        if l.clipped {
            base.push(Prim::Unclip { id: 6 });
        }
        base.push(quad(7, r(40, 30, 12, 20), 3.0, 0x6000_6000));
        base.push(Prim::GradQuad {
            id: 8,
            rect: r(10, 40, 20, 14),
            radius: 0.0,
            axis: Axis::V,
            stops: [(0.0, 0x8080_0000), (1.0, 0x8000_0080)],
        });
        let caret = r(20, AREA.y + 9 * ROW - l.at, 2, ROW).intersect(&AREA);
        let mut floats = vec![(
            BlockId { idx: 1, round: 0 },
            vec![quad(1, caret, 0.0, !0)],
            (0, 0),
        )];
        if let Some(y) = l.notice {
            let at = r(24, y, 30, 18);
            let prims = vec![shadow(1, at), quad(2, at, 5.0, 0xff50_5058)];
            floats.push((BlockId { idx: 2, round: 0 }, prims, (0, 0)));
        }
        let stand = Stand {
            name: BlockName {
                instance: crate::block::InstanceId(1),
                part: 1,
            },
            pane: tafl::Key(1),
            area: AREA,
            line: ROW,
            at: i64::from(l.at),
        };
        (base, floats, vec![stand])
    }

    /// The picture after a scroll equals one that is painted whole, whatever else changed in the same frame. It is painted
    /// into the buffers of a window, as the raster does it.
    #[test]
    fn a_random_scroll_equals_a_full_picture() {
        use glitnir::paint::{By, Painters, Parts, paint};
        use glitnir::pool::{Memory, Pool, Shown};
        let full = r(0, 0, W, H);
        let mut dice = Dice(3);
        let mut layers = Layers::default();
        let mut scenes: BTreeMap<LayerId, Arc<Committed>> = BTreeMap::new();
        let mut pool = Pool::new();
        let mut on_screen: Option<Shown> = None;
        let mut look = Look {
            at: 0,
            current: 2,
            notice: None,
            clipped: false,
        };
        let mut moves = 0;
        for step in 0..600 {
            let old = look;
            match dice.roll(8) {
                0 => look.current = dice.roll(20),
                1 => look.notice = (dice.roll(3) > 0).then(|| 8 + dice.roll(50)),
                2 => look.clipped = !look.clipped,
                3 => {
                    look.at = dice.roll(120);
                    look.current = dice.roll(20);
                }
                _ => look.at = (look.at + dice.roll(25) - 12).max(0),
            }
            let (base, floats, stands) = items(look);
            let commits = layers.commits(1, base, floats, stands, full);
            let moved: Vec<Move> = commits.iter().flat_map(|c| c.moves.clone()).collect();
            let damage: Vec<Rect> = commits.iter().flat_map(|c| c.damage.clone()).collect();
            moves += moved.len();
            for c in &commits {
                if let Some(s) = &c.scene {
                    scenes.insert(c.id, Arc::clone(s));
                }
            }
            let all: Vec<&Committed> = scenes.values().map(|s| &**s).collect();
            let mut leases = pool
                .begin((W, H), 0, |_| Ok::<_, ()>(Memory::plain(W, H)))
                .unwrap();
            let mut canvas = leases.canvas();
            let parts = Parts::of(&canvas, &moved, &damage);
            let by = By::Painters(&Painters::exactly(1 + step % 4));
            paint(&parts, &all, BG, &mut canvas, by).unwrap();
            let mut whole = Backing::new(W, H);
            whole.compose_layers(&all, BG, None);
            assert!(
                leases.pixels() == whole.pixels(),
                "step {step}: from {old:?} to {look:?} the picture is not the full one"
            );
            // the compositor shows it, and gives the one before back
            let shown = pool.commit(leases, &parts.changed);
            if let Some(before) = std::mem::replace(&mut on_screen, shown) {
                pool.released(before.id);
            }
        }
        assert!(moves > 200, "only {moves} moves");
    }
}

//! A window's layers: the `Content` layer, and one `Floating` layer per overlay card (docs/develop/ui.md, "The frame"). A card keeps its layer id while it shows, so a change under it never damages it and moving it is the
//! layer's position, not a redraw of what it covered.
//!
//! This is the one store of what each layer drew last; the frame is its only writer.

use std::collections::HashMap;
use std::sync::Arc;

use glitnir::committed::Committed;
use glitnir::geom::Rect;
use glitnir::layer::{LayerCommit, LayerId, LayerKind, LayerProps};
use glitnir::prim::Prim;

use kvardi::Px;

use crate::block::BlockId;
use crate::items::Float;

/// The content layer's id in a window's frame.
pub(crate) const CONTENT: LayerId = LayerId(1);

/// Each window's layers and what each drew in its last frame.
#[derive(Default)]
pub(crate) struct Layers {
    /// The floating layer of each overlay card that shows, per window.
    ids: HashMap<(u64, BlockId), LayerId>,
    /// The next floating layer's id (above `CONTENT`).
    next: u32,
    /// Each layer's display items of its last frame, in drawing order.
    drawn: HashMap<(u64, LayerId), Vec<Prim>>,
}

impl Layers {
    /// Window WINDOW's commits for this frame's items: BASE for the content layer, FLOATS for the overlay cards and the
    /// placed children (each in its own coordinates, at its origin), over FULL (device px). A layer that changed has
    /// its scene and its damage; a new floating layer's damage is its own items' reach (it covered nothing before), and
    /// one whose block went commits an empty scene over its old reach once. A floating layer that only moved commits
    /// its new position, no scene and no damage.
    pub fn commits(
        &mut self,
        window: u64,
        base: Vec<Prim>,
        floats: Vec<Float>,
        full: Rect,
    ) -> Vec<LayerCommit> {
        let mut out = vec![self.commit(window, CONTENT, LayerKind::Content, base, full, false)];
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
            let mut c = self.commit(window, id, LayerKind::Floating, prims, full, true);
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
                damage: crate::damage::diff(Some(&old), &[], full),
                props: LayerProps::default(),
            });
        }
        out
    }

    /// Window WINDOW's layers drew nothing before: the next commits carry every item as damage (a frame the compositor
    /// never showed is drawn again whole).
    pub fn forget(&mut self, window: u64) {
        self.drawn.retain(|(w, _), _| *w != window);
    }

    /// Layer ID's commit for PRIMS: with its scene when anything changed. A FLOATING layer with nothing drawn before
    /// covered nothing: its damage is only what it draws now.
    fn commit(
        &mut self,
        window: u64,
        id: LayerId,
        kind: LayerKind,
        prims: Vec<Prim>,
        full: Rect,
        floating: bool,
    ) -> LayerCommit {
        let old = self.drawn.get(&(window, id)).map(Vec::as_slice);
        let old = match old {
            None if floating => Some(&[][..]),
            o => o,
        };
        let damage = crate::damage::diff(old, &prims, full);
        let scene: Option<Arc<Committed>> =
            (!damage.is_empty()).then(|| Committed::one(full, prims.clone()));
        self.drawn.insert((window, id), prims);
        LayerCommit {
            id,
            kind,
            scene,
            damage,
            props: LayerProps::default(),
        }
    }
}

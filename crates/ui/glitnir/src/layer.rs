//! A window's frame as layers: what the UI thread commits for one window at once, and the raster thread composes.
//!
//! A [`Frame`] is one atomic commit of a window's layer tree: each [`LayerCommit`] carries the layer's committed scene
//! (when it changed), the damage in the layer's pixels and the layer's properties. A frame stamped with a scale
//! generation older than the window's is stale and is dropped, never drawn. The viewer has one `Root` layer per
//! window; the other kinds come with the Living Document UI.

use crate::committed::Committed;
use crate::geom::Rect;
use kvardi::Px;
use std::sync::Arc;

/// A layer of a window, unique within it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct LayerId(pub u32);

/// What a layer is for: the window's own surface, a document's content, an overlay above it, a floating card, or a
/// cap (a sticky header or footer).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LayerKind {
    Root,
    Content,
    Overlay,
    Floating,
    Cap,
}

/// Where a layer sits in its parent (device pixels), the part of its buffer it shows scaled to a size, and its
/// opacity.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct LayerProps {
    pub pos: (Px, Px),
    pub crop: Option<(Rect, (Px, Px))>,
    pub opacity: f32,
}

impl Default for LayerProps {
    fn default() -> LayerProps {
        LayerProps {
            pos: (Px(0), Px(0)),
            crop: None,
            opacity: 1.0,
        }
    }
}

/// A part of the window's picture that moved by whole rows: the pixels in BAND go DY rows down (negative: up), before
/// the damage is composed. It moves the picture of all layers together, so the damage of each layer says what must be
/// painted again after it. The rows that it exposes are painted too ([`Move::exposed`], `crate::paint`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Move {
    pub band: Rect,
    pub dy: Px,
}

impl Move {
    /// The part of the band whose content came from the band: empty when the move is as high as the band.
    pub fn kept(&self) -> Rect {
        self.band.intersect(&self.band.translate(Px(0), self.dy))
    }

    /// The rows of the band that the move exposed: nothing of the old picture belongs there.
    pub fn exposed(&self) -> Rect {
        let Rect { x, y, w, h } = self.band;
        let dy = self.dy.0.clamp(-h.max(0), h.max(0));
        if dy < 0 {
            Rect::new(Px(x), Px(y + h + dy), Px(w), Px(-dy))
        } else {
            Rect::new(Px(x), Px(y), Px(w), Px(dy))
        }
    }

    /// DAMAGE that was not painted before the move, as it is after it: what lay in the band went with the content, and
    /// the exposed rows are damage too.
    pub fn carry(&self, damage: &mut Vec<Rect>) {
        let kept = self.kept();
        for d in std::mem::take(damage) {
            damage.extend(d.minus(&self.band));
            let went = d.intersect(&self.band).translate(Px(0), self.dy);
            damage.push(went.intersect(&kept));
        }
        damage.push(self.exposed());
        damage.retain(|d| !d.is_empty());
    }
}

/// One layer's part of a frame: its scene when it changed (`None`: keep the last one), the damage in its pixels, and
/// its properties. The moves come before the damage: only the content layer has any, one for each view that scrolled.
#[derive(Clone, Debug)]
pub struct LayerCommit {
    pub id: LayerId,
    pub kind: LayerKind,
    pub scene: Option<Arc<Committed>>,
    pub damage: Vec<Rect>,
    pub moves: Vec<Move>,
    pub props: LayerProps,
}

/// One commit of a window's layers, atomic for the window, stamped with the scale generation it was laid out at.
#[derive(Clone, Debug)]
pub struct Frame {
    pub window: u64,
    pub scale_gen: u64,
    pub layers: Vec<LayerCommit>,
}

impl Frame {
    /// Whether the frame was laid out at an older scale than `current`: drawing it would show the wrong scale.
    pub fn is_stale(&self, current: u64) -> bool {
        self.scale_gen < current
    }
}

// A frame crosses to the raster thread.
const _: fn() = || {
    fn sendable<T: Send>() {}
    sendable::<Frame>();
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_older_scale_generation_is_stale() {
        let f = Frame {
            window: 1,
            scale_gen: 3,
            layers: Vec::new(),
        };
        assert!(f.is_stale(4));
        assert!(!f.is_stale(3));
    }

    #[test]
    fn damage_goes_with_the_band_and_the_exposed_rows_join_it() {
        let r = |y, h| Rect::new(Px(0), Px(y), Px(64), Px(h));
        let down = Move {
            band: r(10, 30),
            dy: Px(8),
        };
        // half of the damage is above the band, and stays there
        let mut damage = vec![r(4, 12)];
        down.carry(&mut damage);
        let rows: Vec<i32> = (0..48)
            .filter(|y| damage.iter().any(|d| d.intersect(&r(*y, 1)) == r(*y, 1)))
            .collect();
        assert_eq!(rows, (4..24).collect::<Vec<_>>(), "{damage:?}");
        assert_eq!(damage.len(), 3, "{damage:?}");
    }
}

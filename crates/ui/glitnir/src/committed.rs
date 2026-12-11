//! A layer's committed picture: its lists of primitives, each over a rectangle, in paint order. The UI thread builds
//! it for a frame ([`crate::layer::LayerCommit::scene`]) and the raster thread composes it ([`crate::backing`]); it is
//! immutable once made, so the two never share a mutable store.

use crate::geom::Rect;
use crate::prim::Prim;
use std::sync::Arc;

/// One list of primitives, drawn clipped to RECT (device px).
#[derive(Debug, Clone, PartialEq)]
pub struct PrimLayer {
    pub id: u64,
    pub rect: Rect,
    pub prims: Arc<[Prim]>,
}

/// A layer's picture: its primitive lists in paint order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Committed {
    pub layers: Vec<PrimLayer>,
}

impl Committed {
    /// PRIMS over RECT as one list.
    pub fn one(rect: Rect, prims: impl Into<Arc<[Prim]>>) -> Arc<Committed> {
        Arc::new(Committed {
            layers: vec![PrimLayer {
                id: 1,
                rect,
                prims: prims.into(),
            }],
        })
    }
}

// A picture crosses to the raster thread.
const _: fn() = || {
    fn sendable<T: Send + Sync>() {}
    sendable::<Committed>();
};

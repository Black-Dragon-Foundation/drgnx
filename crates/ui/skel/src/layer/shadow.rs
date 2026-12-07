//! A floating layer's shadow (a palette, a menu) as a nine-slice: [`glitnir::shadow::NineSlice`] rasters one small
//! image once; eight layers show its corners and edges, the edges stretched by the viewport. A resize only moves and
//! crops them.

use crate::shell::Window;
use glitnir::geom::Rect;
use glitnir::layer::LayerId;
use glitnir::shadow::NineSlice;

/// The shadow of one floating layer.
#[derive(Debug)]
pub struct FloatShadow {
    image: NineSlice,
    layers: Vec<LayerId>,
}

impl FloatShadow {
    /// The shadow of a box at RECT (device px in PARENT), rastered once from IMAGE.
    pub fn new(
        w: &mut dyn Window,
        parent: LayerId,
        image: NineSlice,
        rect: Rect,
    ) -> villa::Result<FloatShadow> {
        let _stub = (w, parent, rect);
        Ok(FloatShadow {
            image,
            layers: Vec::new(),
        })
    }

    /// The box is now at RECT: the slices move and stretch, nothing is rastered.
    pub fn resize(&mut self, w: &mut dyn Window, rect: Rect) -> villa::Result<()> {
        let _stub = (w, rect);
        Ok(())
    }

    /// The shadow's layers.
    pub fn layers(&self) -> &[LayerId] {
        &self.layers
    }

    /// Shadow pixels rastered so far.
    pub fn rastered_px(&self) -> u64 {
        self.image.rastered_px()
    }
}

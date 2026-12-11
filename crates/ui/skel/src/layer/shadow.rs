//! A floating layer's shadow (a palette, a menu) as a nine-slice: [`glitnir::shadow::NineSlice`] rasters one small
//! image once; eight layers show its corners and edges, the edges stretched by the viewport. A resize only moves and
//! crops them.

use crate::shell::Window;
use glitnir::geom::Rect;
use glitnir::layer::{LayerId, LayerKind};
use glitnir::shadow::NineSlice;
use kvardi::Px;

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
        let mut layers = Vec::with_capacity(8);
        let (px, iw, _) = image.image();
        for (src, dst) in image.slices(rect) {
            let l = w.layer(LayerKind::Floating, Some(parent))?;
            let (b, buf) = w.buffer(l, src.w, src.h)?;
            // SAFETY: the buffer was just handed out, and no other slice of it lives.
            let (out, stride) = unsafe { super::words(buf) };
            for y in 0..src.h as usize {
                let from = (src.y as usize + y) * iw as usize + src.x as usize;
                out[y * stride..][..src.w as usize].copy_from_slice(&px[from..][..src.w as usize]);
            }
            w.set_buffer(l, b, &[Rect::new(Px(0), Px(0), Px(src.w), Px(src.h))])?;
            place(w, l, dst)?;
            layers.push(l);
        }
        Ok(FloatShadow { image, layers })
    }

    /// The box is now at RECT: the slices move and stretch, nothing is rastered.
    pub fn resize(&mut self, w: &mut dyn Window, rect: Rect) -> villa::Result<()> {
        for (l, (_, dst)) in self.layers.iter().zip(self.image.slices(rect)) {
            place(w, *l, dst)?;
        }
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

/// Slice L shows its whole buffer at DST.
fn place(w: &mut dyn Window, l: LayerId, dst: Rect) -> villa::Result<()> {
    w.set_position(l, dst.x, dst.y)?;
    w.set_crop(l, None, (dst.w, dst.h))
}

//! A pane's content as a column of opaque bands ([`BAND`] device px tall), each its own layer under the pane's parent.
//!
//! The bands cover the view and one band above and below it. A scroll moves every band (`set_position`) and crops the
//! ones that cross the pane's edge (`set_crop`: Wayland does not clip a subsurface to its parent); nothing is
//! rastered. A band that falls more than one band out of the view goes to the other end, and is [`Tiles::exposed`]
//! until the raster thread fills it.
//!
//! A band is written only in a buffer the compositor has let go of: [`Tiles::write`] on a band whose buffer is held
//! takes another buffer, and copies the held one's pixels into it first (the buffer-age rule).
//!
//! Without subsurfaces or a viewporter the pane is one surface: [`Tiles::single`] is true, and the viewer's
//! shift-and-band draws it into the parent.

use crate::api::NhShellBuffer;
use crate::shell::{BufferId, Window};
use glitnir::geom::Rect;
use glitnir::layer::LayerId;

/// A band's height, device px.
pub const BAND: i32 = 256;

/// How a write reached a band.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Written {
    /// Into the band's own buffer: the compositor did not hold it.
    InPlace,
    /// Into another buffer, the held one's pixels copied in first.
    Copied,
}

/// What a scroll did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TileWork {
    /// Bands moved or cropped.
    pub moved: usize,
    /// Bands that went to the other end and wait for their raster: their layer and document rectangle.
    pub exposed: Vec<(LayerId, Rect)>,
}

/// One band.
#[derive(Debug)]
struct Band {
    layer: LayerId,
    /// Its top in document px.
    doc_y: i32,
    /// The buffer it shows and that buffer's pixels.
    shown: Option<(BufferId, NhShellBuffer)>,
    filled: bool,
}

/// A pane's bands.
#[derive(Debug)]
pub struct Tiles {
    /// The pane in its parent's device px.
    pane: Rect,
    /// The document row at the pane's top.
    top: i32,
    bands: Vec<Band>,
    single: bool,
    rasters: u64,
}

impl Tiles {
    /// The bands of PANE (device px in PARENT) on window W, showing the document from row 0.
    pub fn new(w: &mut dyn Window, parent: LayerId, pane: Rect) -> villa::Result<Tiles> {
        let _stub = (w, parent);
        Ok(Tiles {
            pane,
            top: 0,
            bands: Vec::new(),
            single: false,
            rasters: 0,
        })
    }

    /// Whether the pane is one surface (no subsurfaces or no viewporter).
    pub fn single(&self) -> bool {
        self.single
    }

    /// The document row at the pane's top.
    pub fn top(&self) -> i32 {
        self.top
    }

    /// Every band's layer, top first.
    pub fn layers(&self) -> Vec<LayerId> {
        self.bands.iter().map(|b| b.layer).collect()
    }

    /// Scroll by DY document px (positive: the content moves up).
    pub fn scroll(&mut self, w: &mut dyn Window, dy: i32) -> villa::Result<TileWork> {
        let _stub = (w, dy, self.pane);
        Ok(TileWork::default())
    }

    /// The bands that wait for their raster: layer and document rectangle.
    pub fn exposed(&self) -> Vec<(LayerId, Rect)> {
        self.bands
            .iter()
            .filter(|b| !b.filled && b.shown.is_none() && b.doc_y < 0)
            .map(|b| (b.layer, Rect::default()))
            .collect()
    }

    /// Draw DAMAGE (document px) of band L with DRAW, which gets the band's words, their stride and the damage in
    /// the band's own px. The band shows the result at the window's next commit.
    pub fn write(
        &mut self,
        w: &mut dyn Window,
        l: LayerId,
        damage: Rect,
        draw: &mut dyn FnMut(&mut [u32], usize, Rect),
    ) -> villa::Result<Written> {
        let _stub = (w, l, damage, draw, &self.bands);
        Ok(Written::InPlace)
    }

    /// Bands rastered so far (every [`Tiles::write`]).
    pub fn rasters(&self) -> u64 {
        self.rasters
    }
}

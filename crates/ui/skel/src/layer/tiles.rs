//! A pane's content as a column of opaque bands ([`BAND`] device px tall), each its own layer under the pane's parent.
//!
//! The bands cover the view and one band above and below it. A scroll moves every band (`set_position`) and crops the
//! ones that cross the pane's edge (`set_crop`: Wayland does not clip a subsurface to its parent); a band out of the
//! view shows nothing (`set_shown`). Nothing is rastered. A band that falls more than one band out of the view goes to
//! the other end, and is [`Tiles::exposed`] until the raster thread fills it.
//!
//! A band is written only in a buffer the compositor has let go of: [`Tiles::write`] on a band whose buffer is held
//! takes another buffer, and copies the held one's pixels into it first (the buffer-age rule).
//!
//! Without subsurfaces or a viewporter the pane is one surface: [`Tiles::single`] is true, and the viewer's
//! shift-and-band draws it into the parent.

use crate::api::NhShellBuffer;
use crate::shell::{BufferId, Window};
use glitnir::geom::Rect;
use glitnir::layer::{LayerId, LayerKind};
use kvardi::Px;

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

/// Where a band sits: its position in the parent, its crop (band px) and whether it shows.
type Place = Option<((i32, i32), Rect)>;

/// One band.
#[derive(Debug)]
struct Band {
    layer: LayerId,
    /// Its top in document px.
    doc_y: i32,
    /// The buffer it shows and that buffer's pixels.
    shown: Option<(BufferId, NhShellBuffer)>,
    filled: bool,
    /// Its place as last sent (`None`: hidden).
    placed: Option<Place>,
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

/// The first band's top for a view from row TOP: one band above the band that holds TOP.
fn first_band(top: i32) -> i32 {
    (top.div_euclid(BAND) - 1) * BAND
}

impl Tiles {
    /// The bands of PANE (device px in PARENT) on window W, showing the document from row 0.
    pub fn new(w: &mut dyn Window, parent: LayerId, pane: Rect) -> villa::Result<Tiles> {
        let mut t = Tiles {
            pane,
            top: 0,
            bands: Vec::new(),
            single: !w.can_layer(),
            rasters: 0,
        };
        if t.single {
            return Ok(t);
        }
        let n = (pane.h.max(1) + BAND - 1) / BAND + 2;
        let start = first_band(0);
        for k in 0..n {
            t.bands.push(Band {
                layer: w.layer(LayerKind::Content, Some(parent))?,
                doc_y: start + k * BAND,
                shown: None,
                filled: false,
                placed: None,
            });
        }
        t.place(w)?;
        Ok(t)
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
        let mut b: Vec<&Band> = self.bands.iter().collect();
        b.sort_by_key(|b| b.doc_y);
        b.iter().map(|b| b.layer).collect()
    }

    /// Scroll by DY document px (positive: the content moves up). The view never starts above row 0.
    pub fn scroll(&mut self, w: &mut dyn Window, dy: i32) -> villa::Result<TileWork> {
        if self.single {
            self.top = (self.top + dy).max(0);
            return Ok(TileWork::default());
        }
        self.top = (self.top + dy).max(0);
        // bands out of reach go to the rows in reach that no band holds
        let start = first_band(self.top);
        let end = start + self.bands.len() as i32 * BAND;
        let mut free: Vec<i32> = (0..self.bands.len() as i32)
            .map(|k| start + k * BAND)
            .filter(|y| !self.bands.iter().any(|b| b.doc_y == *y))
            .collect();
        for b in &mut self.bands {
            if (b.doc_y < start || b.doc_y >= end)
                && let Some(y) = free.pop()
            {
                b.doc_y = y;
                b.filled = false;
            }
        }
        let moved = self.place(w)?;
        Ok(TileWork {
            moved,
            exposed: self.exposed(),
        })
    }

    /// Send each band's place where it changed; how many changed.
    fn place(&mut self, w: &mut dyn Window) -> villa::Result<usize> {
        let (pane, top) = (self.pane, self.top);
        let mut moved = 0;
        for b in &mut self.bands {
            let from = b.doc_y.max(top);
            let to = (b.doc_y + BAND).min(top + pane.h);
            let place: Place = (to > from).then(|| {
                let pos = (pane.x, pane.y + from - top);
                (
                    pos,
                    Rect::new(Px(0), Px(from - b.doc_y), Px(pane.w), Px(to - from)),
                )
            });
            if b.placed == Some(place) {
                continue;
            }
            moved += 1;
            let was_shown = b.placed.is_some_and(|p| p.is_some());
            match place {
                Some(((x, y), crop)) => {
                    w.set_position(b.layer, x, y)?;
                    w.set_crop(b.layer, Some(crop), (crop.w, crop.h))?;
                    if !was_shown {
                        w.set_shown(b.layer, true)?;
                    }
                }
                None => w.set_shown(b.layer, false)?,
            }
            b.placed = Some(place);
        }
        Ok(moved)
    }

    /// The bands that wait for their raster: layer and document rectangle (rows above the document's first wait for
    /// nothing).
    pub fn exposed(&self) -> Vec<(LayerId, Rect)> {
        self.bands
            .iter()
            .filter(|b| !b.filled && b.doc_y + BAND > 0)
            .map(|b| {
                (
                    b.layer,
                    Rect::new(Px(0), Px(b.doc_y), Px(self.pane.w), Px(BAND)),
                )
            })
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
        let pane_w = self.pane.w;
        let b = self
            .bands
            .iter_mut()
            .find(|b| b.layer == l)
            .ok_or_else(|| villa::Error::invalid("The pane has no such band."))?;
        let band = Rect::new(Px(0), Px(b.doc_y), Px(pane_w), Px(BAND));
        let d = damage.intersect(&band);
        let local = Rect::new(Px(d.x), Px(d.y - b.doc_y), Px(d.w), Px(d.h));
        let whole = local == Rect::new(Px(0), Px(0), Px(pane_w), Px(BAND));
        let (id, buf, how) = match b.shown {
            Some((id, buf)) if w.released(id) => (id, buf, Written::InPlace),
            held => {
                let (id, buf) = w.buffer(l, pane_w, BAND)?;
                let how = match held {
                    // the compositor holds the shown buffer: its pixels go into the new one first
                    Some((_, old)) if !whole => {
                        copy(&old, &buf);
                        Written::Copied
                    }
                    _ => Written::InPlace,
                };
                (id, buf, how)
            }
        };
        if !local.is_empty() {
            // SAFETY: `buf` is a buffer the compositor does not hold (released, or just handed out), and no other slice
            // of it lives.
            let (px, stride) = unsafe { super::words(buf) };
            draw(px, stride, local);
        }
        // a band filled for the first time (or for new rows) is new everywhere; else only the damage changed: the
        // rest of the buffer is what the compositor shows (written in place, or copied from the held buffer)
        let damaged = if !b.filled || b.shown.is_none() {
            Rect::new(Px(0), Px(0), Px(pane_w), Px(BAND))
        } else {
            local
        };
        w.set_buffer(l, id, &[damaged])?;
        b.shown = Some((id, buf));
        b.filled = true;
        self.rasters += 1;
        Ok(how)
    }

    /// Bands rastered so far (every [`Tiles::write`]).
    pub fn rasters(&self) -> u64 {
        self.rasters
    }
}

/// Copy every row of FROM into TO (two buffers of one band's size).
fn copy(from: &NhShellBuffer, to: &NhShellBuffer) {
    let rows = from.h.min(to.h).max(0) as usize;
    let row = (from.w.min(to.w).max(0) * 4) as usize;
    for y in 0..rows {
        // SAFETY: both are mappings of at least `h` rows of `stride` bytes; FROM is only read (the compositor may
        // read it too), TO is the caller's alone.
        unsafe {
            std::ptr::copy_nonoverlapping(
                from.pixels.add(y * from.stride as usize),
                to.pixels.add(y * to.stride as usize),
                row,
            );
        }
    }
}

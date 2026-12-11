//! A window's layers other than its root, on the compositor (`shell::Window`'s layer calls, docs/develop/ui.md
//! "Layers on the compositor").
//!
//! Each layer is a `wl_surface` on the main queue with a sync `wl_subsurface` of its parent's surface (the root's for a
//! top layer), a `wp_viewport`, an empty input region (the pointer falls through to the root) and, at the first
//! `set_opacity`, a `wp_alpha_modifier_surface_v1`. Its buffers are `wl_shm` buffers of its own, each with a flag the
//! reader thread sets at `wl_buffer.release`: a buffer the compositor holds is never handed out.
//!
//! Every change is pending surface state, so nothing shows before [`Layers::commit`]: it commits each changed layer and
//! its ancestors, the deepest first (a sync child's state applies with its parent's commit), and the caller then
//! commits the root. Positions and sizes are device px; the protocol's are logical (device px × 120 / the window's
//! scale times 120), so a layer's buffer has scale 1 and its viewport's destination is its logical size.
//!
//! A window has at most [`crate::layer::MAX_OS_LAYERS`] OS layers, the root included. A new layer past it takes the OS
//! layer of the one that moved least (it has no layers under it): that one is drawn into its parent from then on
//! ([`Layers::merged_into`]).

use crate::api::{NhShellBuffer, WindowId};
use crate::layer::MAX_OS_LAYERS;
use crate::shell::BufferId;
use crate::wayland::reader::ReaderState;
use crate::wayland::shm::ShmBuf;
use crate::wayland::{MainState, WaylandShell};
use glitnir::geom::Rect;
use glitnir::layer::LayerId;
use kvardi::Px;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use wayland_client::protocol::wl_buffer::{self, WlBuffer};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_shm::WlShm;
use wayland_client::protocol::wl_subcompositor::WlSubcompositor;
use wayland_client::protocol::wl_subsurface::WlSubsurface;
use wayland_client::protocol::wl_surface::{self, WlSurface};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::wp::alpha_modifier::v1::client::wp_alpha_modifier_surface_v1::WpAlphaModifierSurfaceV1;
use wayland_protocols::wp::alpha_modifier::v1::client::wp_alpha_modifier_v1::WpAlphaModifierV1;
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;

/// The root layer's id in every window.
pub const ROOT: LayerId = LayerId(0);

/// The high bit of a layer buffer's id: the root's buffers are its pool's slots, which never set it.
const LAYER_BUFFER: u64 = 1 << 63;

/// A layer's surface: its events (enter, preferred scale) concern nobody.
pub struct OsLayerMark;

impl Dispatch<WlSurface, OsLayerMark> for MainState {
    fn event(
        _: &mut Self,
        _: &WlSurface,
        _: wl_surface::Event,
        _: &OsLayerMark,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

/// A layer buffer's user data: set when the compositor lets go of it.
pub struct Free(Arc<AtomicBool>);

impl Dispatch<WlBuffer, Free> for ReaderState {
    fn event(
        _: &mut Self,
        _: &WlBuffer,
        event: wl_buffer::Event,
        free: &Free,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            free.0.store(true, Ordering::Release);
        }
    }
}

/// What a window's layers are made with: the globals, the queues and the root's surface.
pub struct Kit {
    compositor: WlCompositor,
    subcompositor: Option<WlSubcompositor>,
    viewporter: Option<WpViewporter>,
    alpha: Option<WpAlphaModifierV1>,
    shm: WlShm,
    mqh: QueueHandle<MainState>,
    rqh: QueueHandle<ReaderState>,
    root: WlSurface,
}

impl WaylandShell {
    /// What window `id`'s layers are made with; `None` for a window that is not there.
    pub(crate) fn layer_kit(&self, id: WindowId) -> Option<Kit> {
        let m = &self.main;
        let present = m.present_of(id)?;
        let root = crate::wayland::present::lock(&present)
            .commit
            .surface
            .clone();
        Some(Kit {
            compositor: m.compositor.clone()?,
            subcompositor: m.subcompositor.clone(),
            viewporter: m.viewporter.clone(),
            alpha: m.alpha_modifier.clone(),
            shm: m.shm.clone()?,
            mqh: self.main_queue.handle(),
            rqh: m.reader_qh.clone()?,
            root,
        })
    }
}

/// One buffer of a layer.
struct Buf {
    shm: ShmBuf,
    /// The compositor does not hold it (never attached, or released).
    free: Arc<AtomicBool>,
    /// The layer's commit count when it was last attached (0: never): its age is the commits since.
    shown_at: u64,
}

/// A layer's OS objects.
struct Os {
    surface: WlSurface,
    sub: WlSubsurface,
    viewport: WpViewport,
    alpha: Option<WpAlphaModifierSurfaceV1>,
    bufs: Vec<Buf>,
}

impl Drop for Os {
    fn drop(&mut self) {
        self.bufs.clear();
        if let Some(a) = &self.alpha {
            a.destroy();
        }
        self.viewport.destroy();
        self.sub.destroy();
        self.surface.destroy();
    }
}

/// The viewport a layer shows: the source in buffer px (`None`: the whole buffer) and the size in device px.
type Crop = (Option<Rect>, (i32, i32));

/// One layer other than the root.
struct Layer {
    parent: LayerId,
    /// Its OS objects; `None` once merged into its parent.
    os: Option<Os>,
    /// The buffer it shows from its next commit, and that buffer's damage (buffer px).
    attach: Option<(usize, Vec<Rect>)>,
    /// The buffer it shows now, or would show when hidden (index into `os.bufs`).
    shown: Option<usize>,
    /// Shows nothing (`set_shown`); `unmap` is the null attach not sent yet.
    hidden: bool,
    unmap: bool,
    /// Its viewport as asked (`None`: the shown buffer at its own size), and as sent.
    crop: Option<Crop>,
    sent_crop: Option<(Option<Rect>, (i32, i32))>,
    /// `set_position` calls: the layer that moved least merges first.
    moves: u64,
    /// Its position (device px) and opacity as asked last: a reconnect sends them again.
    pos: Option<(i32, i32)>,
    opacity: Option<f32>,
    /// Its commits so far.
    commits: u64,
}

/// A window's layers other than the root.
pub struct Layers {
    kit: Kit,
    next: u32,
    layers: BTreeMap<LayerId, Layer>,
    /// Layers with pending surface state since the last commit.
    dirty: BTreeSet<LayerId>,
}

/// OPACITY (0..1) as `wp_alpha_modifier_surface_v1`'s multiplier.
fn multiplier(opacity: f32) -> u32 {
    (f64::from(opacity.clamp(0.0, 1.0)) * f64::from(u32::MAX)).round() as u32
}

/// D device px as logical px at SCALE120.
fn logical(d: i32, scale120: u32) -> i32 {
    (i64::from(d) * 120 / i64::from(scale120.max(1))) as i32
}

impl Layers {
    pub fn new(kit: Kit) -> Layers {
        Layers {
            kit,
            next: 1,
            layers: BTreeMap::new(),
            dirty: BTreeSet::new(),
        }
    }

    /// Whether layers other than the root can be OS layers.
    pub fn can_layer(&self) -> bool {
        self.kit.subcompositor.is_some() && self.kit.viewporter.is_some()
    }

    /// The OS layers, the root included.
    pub fn os_layers(&self) -> usize {
        1 + self.layers.values().filter(|l| l.os.is_some()).count()
    }

    pub fn merged_into(&self, l: LayerId) -> Option<LayerId> {
        let layer = self.layers.get(&l)?;
        layer.os.is_none().then_some(layer.parent)
    }

    fn surface_of(&self, l: LayerId) -> Option<&WlSurface> {
        if l == ROOT {
            return Some(&self.kit.root);
        }
        self.layers.get(&l)?.os.as_ref().map(|o| &o.surface)
    }

    fn get(&mut self, l: LayerId) -> villa::Result<&mut Layer> {
        self.layers
            .get_mut(&l)
            .ok_or_else(|| villa::Error::invalid("The window has no such layer."))
    }

    fn os(&mut self, l: LayerId) -> villa::Result<&mut Os> {
        self.get(l)?.os.as_mut().ok_or_else(|| {
            villa::Error::refused(
                "The layer is drawn into its parent: it has no buffers of its own.",
            )
        })
    }

    /// A new layer under `parent` (the root when `None`). Every kind is the same OS layer; the kinds differ in what
    /// the editor draws and how it stacks them (`glitnir::layer`).
    pub fn layer(&mut self, parent: Option<LayerId>) -> villa::Result<LayerId> {
        let parent = parent.unwrap_or(ROOT);
        if !self.can_layer() {
            return Err(villa::Error::refused(
                "The compositor has no subsurfaces or no viewporter: the window is one surface.",
            ));
        }
        if self.surface_of(parent).is_none() {
            return Err(villa::Error::invalid(
                "The parent layer is not there, or is drawn into its own parent.",
            ));
        }
        if self.os_layers() >= MAX_OS_LAYERS {
            self.merge_one()?;
        }
        let parent_surface = self
            .surface_of(parent)
            .cloned()
            .ok_or_else(|| villa::Error::internal("The parent's surface went."))?;
        let os = self.make_os(&parent_surface)?;
        let id = LayerId(self.next);
        self.next += 1;
        self.layers.insert(
            id,
            Layer {
                parent,
                os: Some(os),
                attach: None,
                shown: None,
                hidden: false,
                unmap: false,
                crop: None,
                sent_crop: None,
                moves: 0,
                pos: None,
                opacity: None,
                commits: 0,
            },
        );
        self.dirty.insert(id);
        Ok(id)
    }

    fn make_os(&self, parent: &WlSurface) -> villa::Result<Os> {
        let k = &self.kit;
        let (Some(subcompositor), Some(viewporter)) = (&k.subcompositor, &k.viewporter) else {
            return Err(villa::Error::refused("The compositor cannot make layers."));
        };
        let surface = k.compositor.create_surface(&k.mqh, OsLayerMark);
        // sync (the default): the layer shows with its parent's commit
        let sub = subcompositor.get_subsurface(&surface, parent, &k.mqh, ());
        let viewport = viewporter.get_viewport(&surface, &k.mqh, ());
        let empty = k.compositor.create_region(&k.mqh, ());
        surface.set_input_region(Some(&empty));
        empty.destroy();
        surface.set_buffer_scale(1);
        Ok(Os {
            surface,
            sub,
            viewport,
            alpha: None,
            bufs: Vec::new(),
        })
    }

    /// The layer that moved least and has no OS layer under it goes into its parent.
    fn merge_one(&mut self) -> villa::Result<()> {
        let parents: BTreeSet<LayerId> = self
            .layers
            .values()
            .filter(|l| l.os.is_some())
            .map(|l| l.parent)
            .collect();
        let victim = self
            .layers
            .iter()
            .filter(|(id, l)| l.os.is_some() && !parents.contains(id))
            .min_by_key(|(id, l)| (l.moves, **id))
            .map(|(id, _)| *id)
            .ok_or_else(|| villa::Error::refused("Every OS layer has layers under it."))?;
        let parent = {
            let l = self.get(victim)?;
            l.os = None;
            l.attach = None;
            l.shown = None;
            l.sent_crop = None;
            l.parent
        };
        // its place in the parent's stacking goes with the parent's commit
        self.dirty.insert(parent);
        self.dirty.remove(&victim);
        Ok(())
    }

    /// Layer `l` and the layers under it go.
    pub fn drop_layer(&mut self, l: LayerId) -> villa::Result<()> {
        let parent = self.get(l)?.parent;
        let under: Vec<LayerId> = self
            .layers
            .iter()
            .filter(|(_, x)| x.parent == l)
            .map(|(id, _)| *id)
            .collect();
        for u in under {
            self.drop_layer(u)?;
        }
        self.layers.remove(&l);
        self.dirty.remove(&l);
        self.dirty.insert(parent);
        Ok(())
    }

    /// A buffer of `w` x `h` the compositor does not hold.
    pub fn buffer(
        &mut self,
        l: LayerId,
        w: i32,
        h: i32,
    ) -> villa::Result<(BufferId, NhShellBuffer)> {
        let commits = self.get(l)?.commits;
        let (shm, mqh, rqh) = (
            self.kit.shm.clone(),
            self.kit.mqh.clone(),
            self.kit.rqh.clone(),
        );
        let os = self.os(l)?;
        let at = match os
            .bufs
            .iter()
            .position(|b| b.free.load(Ordering::Acquire) && (b.shm.w, b.shm.h) == (w, h))
        {
            Some(i) => i,
            None => {
                // a buffer of another size that is free goes first
                os.bufs
                    .retain(|b| !b.free.load(Ordering::Acquire) || (b.shm.w, b.shm.h) == (w, h));
                let free = Arc::new(AtomicBool::new(true));
                let shm =
                    ShmBuf::create(&shm, &mqh, &rqh, w, h, Free(free.clone())).map_err(|e| {
                        villa::Error::io("The layer's buffer could not be made.")
                            .with_detail(e.to_string())
                    })?;
                os.bufs.push(Buf {
                    shm,
                    free,
                    shown_at: 0,
                });
                os.bufs.len() - 1
            }
        };
        let b = &os.bufs[at];
        let age = if b.shown_at == 0 {
            0
        } else {
            (commits + 1 - b.shown_at) as u32
        };
        let out = NhShellBuffer {
            pixels: b.shm.pixels(),
            w: b.shm.w,
            h: b.shm.h,
            stride: b.shm.stride,
            age,
        };
        Ok((
            BufferId(LAYER_BUFFER | (u64::from(l.0) << 16) | at as u64),
            out,
        ))
    }

    /// The layer and index of a layer buffer's id.
    fn unpack(b: BufferId) -> Option<(LayerId, usize)> {
        (b.0 & LAYER_BUFFER != 0).then_some((
            LayerId(((b.0 & !LAYER_BUFFER) >> 16) as u32),
            (b.0 & 0xffff) as usize,
        ))
    }

    /// Whether `b` is a layer buffer (not one of the root's).
    pub fn owns(b: BufferId) -> bool {
        b.0 & LAYER_BUFFER != 0
    }

    pub fn set_buffer(&mut self, l: LayerId, b: BufferId, damage: &[Rect]) -> villa::Result<()> {
        let Some((of, at)) = Self::unpack(b).filter(|(of, _)| *of == l) else {
            return Err(villa::Error::invalid(
                "The buffer is not one of the layer's.",
            ));
        };
        let os = self.os(of)?;
        if at >= os.bufs.len() {
            return Err(villa::Error::invalid("The buffer is gone."));
        }
        self.get(l)?.attach = Some((at, damage.to_vec()));
        self.dirty.insert(l);
        Ok(())
    }

    pub fn released(&self, b: BufferId) -> bool {
        Self::unpack(b)
            .and_then(|(l, at)| self.layers.get(&l)?.os.as_ref()?.bufs.get(at))
            .is_some_and(|b| b.free.load(Ordering::Acquire))
    }

    pub fn set_position(&mut self, l: LayerId, x: i32, y: i32, scale120: u32) -> villa::Result<()> {
        let layer = self.get(l)?;
        layer.moves += 1;
        layer.pos = Some((x, y));
        let parent = layer.parent;
        if let Some(os) = &layer.os {
            os.sub
                .set_position(logical(x, scale120), logical(y, scale120));
        }
        // a position is the parent's state: it applies with the parent's commit
        self.dirty.insert(parent);
        Ok(())
    }

    pub fn set_crop(
        &mut self,
        l: LayerId,
        src: Option<Rect>,
        size: (i32, i32),
    ) -> villa::Result<()> {
        self.get(l)?.crop = Some((src, size));
        self.dirty.insert(l);
        Ok(())
    }

    /// Hidden: a null attach at the next commit (the compositor lets the buffer go). Shown again: its buffer is attached
    /// again, damaged whole.
    pub fn set_shown(&mut self, l: LayerId, on: bool) -> villa::Result<()> {
        let layer = self.get(l)?;
        if layer.hidden == !on {
            return Ok(());
        }
        layer.hidden = !on;
        if on {
            layer.unmap = false;
            if layer.attach.is_none()
                && let (Some(at), Some(os)) = (layer.shown, &layer.os)
                && let Some(b) = os.bufs.get(at)
            {
                let whole = Rect::new(Px(0), Px(0), Px(b.shm.w), Px(b.shm.h));
                layer.attach = Some((at, vec![whole]));
            }
        } else {
            layer.unmap = true;
        }
        self.dirty.insert(l);
        Ok(())
    }

    /// False without `wp_alpha_modifier_v1`.
    pub fn set_opacity(&mut self, l: LayerId, opacity: f32) -> bool {
        let Some(manager) = self.kit.alpha.clone() else {
            return false;
        };
        let mqh = self.kit.mqh.clone();
        let Ok(layer) = self.get(l) else {
            return false;
        };
        layer.opacity = Some(opacity);
        let Some(os) = &mut layer.os else {
            return false;
        };
        let alpha = os
            .alpha
            .get_or_insert_with(|| manager.get_surface(&os.surface, &mqh, ()));
        alpha.set_multiplier(multiplier(opacity));
        self.dirty.insert(l);
        true
    }

    /// The connection was made again, and KIT is the new one's. Every OS layer gets new objects under its parent's new
    /// surface (in id order: a parent's id is lower than its children's), its buffers new `wl_buffer`s from their own
    /// memfds (the new compositor holds none), and its position, opacity, crop and shown buffer again; each owes a
    /// commit, which goes with the window's next one. A layer whose objects cannot be made now is drawn into its
    /// parent from then on.
    pub fn remake(&mut self, kit: Kit, scale120: u32) {
        self.kit = kit;
        let ids: Vec<LayerId> = self.layers.keys().copied().collect();
        for id in ids {
            let Some(parent) = self
                .layers
                .get(&id)
                .filter(|l| l.os.is_some())
                .map(|l| l.parent)
            else {
                continue;
            };
            let made = self
                .surface_of(parent)
                .cloned()
                .and_then(|s| self.make_os(&s).ok());
            let (k, alpha) = (&self.kit, self.kit.alpha.clone());
            let Some(layer) = self.layers.get_mut(&id) else {
                continue;
            };
            let old = layer.os.take();
            layer.attach = None;
            layer.sent_crop = None;
            layer.unmap = false;
            let Some(mut os) = made else {
                // drawn into its parent: the parent owes the commit that shows it
                layer.shown = None;
                self.dirty.insert(parent);
                continue;
            };
            // the old objects belonged to the old connection: dropping them sends nothing it would read
            if let Some(mut old) = old {
                os.bufs = std::mem::take(&mut old.bufs);
            }
            for b in &mut os.bufs {
                b.free.store(true, Ordering::Release);
                b.shown_at = 0;
                b.shm.remake(&k.shm, &k.mqh, &k.rqh, Free(b.free.clone()));
            }
            if let Some((x, y)) = layer.pos {
                os.sub
                    .set_position(logical(x, scale120), logical(y, scale120));
            }
            if let (Some(o), Some(manager)) = (layer.opacity, alpha) {
                let a = manager.get_surface(&os.surface, &k.mqh, ());
                a.set_multiplier(multiplier(o));
                os.alpha = Some(a);
            }
            if !layer.hidden
                && let Some(at) = layer.shown
                && let Some(b) = os.bufs.get(at)
            {
                let whole = Rect::new(Px(0), Px(0), Px(b.shm.w), Px(b.shm.h));
                layer.attach = Some((at, vec![whole]));
            }
            layer.os = Some(os);
            self.dirty.insert(id);
        }
    }

    /// Commit every changed layer and its ancestors, the deepest first. `true` when one was committed: the root must
    /// commit too (the caller's), so that they show.
    pub fn commit(&mut self, scale120: u32) -> bool {
        let mut todo = std::mem::take(&mut self.dirty);
        for l in todo.clone() {
            let mut at = l;
            while let Some(layer) = self.layers.get(&at) {
                todo.insert(layer.parent);
                at = layer.parent;
            }
        }
        let any = !todo.is_empty();
        // a parent is made before its children: the higher id is never an ancestor of the lower
        for l in todo.iter().rev().copied().filter(|l| *l != ROOT) {
            if let Some(layer) = self.layers.get_mut(&l) {
                layer.commit(scale120);
            }
        }
        any
    }
}

impl Layer {
    /// Send the pending buffer and viewport, and commit the surface.
    fn commit(&mut self, scale120: u32) {
        let Some(os) = &mut self.os else {
            return;
        };
        self.commits += 1;
        if std::mem::take(&mut self.unmap) {
            os.surface.attach(None, 0, 0);
        }
        if let Some((at, damage)) = self.attach.take() {
            self.shown = Some(at);
            if !self.hidden
                && let Some(b) = os.bufs.get_mut(at)
            {
                b.free.store(false, Ordering::Release);
                b.shown_at = self.commits;
                os.surface.attach(Some(&b.shm.buffer), 0, 0);
                for r in glitnir::pool::merged(&damage) {
                    os.surface.damage_buffer(r.x, r.y, r.w, r.h);
                }
            }
        }
        let size = self
            .shown
            .and_then(|i| os.bufs.get(i))
            .map(|b| (b.shm.w, b.shm.h));
        let crop = self.crop.or_else(|| size.map(|s| (None, s)));
        if let Some(c) = crop
            && self.sent_crop != Some(c)
        {
            let (src, (w, h)) = c;
            match src {
                Some(r) => os.viewport.set_source(
                    f64::from(r.x),
                    f64::from(r.y),
                    f64::from(r.w),
                    f64::from(r.h),
                ),
                None => os.viewport.set_source(-1.0, -1.0, -1.0, -1.0),
            }
            os.viewport
                .set_destination(logical(w, scale120).max(1), logical(h, scale120).max(1));
            self.sent_crop = Some(c);
        }
        os.surface.commit();
    }
}

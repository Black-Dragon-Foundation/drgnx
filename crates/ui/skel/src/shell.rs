//! The native-first shell: a [`Shell`] makes windows and hands out their events, and each [`Window`] is a tree of
//! layers whose buffers change together at one [`Window::commit`].
//!
//! A window's `Root` layer is the window's own surface and buffers ([`crate::api::ShellBackend`]'s present calls);
//! every other layer is an OS layer over it (a subsurface with a viewport, `wayland::oslayer`), up to
//! [`crate::layer::MAX_OS_LAYERS`]. [`crate::layer`] builds the editor's tiles, corner caps and shadows from them.

use crate::api::{NhShellBuffer, ShellError, WindowDesc, WindowId};
use crate::event::Record;
use glitnir::geom::Rect;
use glitnir::layer::{LayerId, LayerKind};
use glitnir::pool::Leases;
use std::os::fd::RawFd;

/// A buffer of a layer, as [`Window::buffer`] handed it out.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct BufferId(pub u64);

/// Windows and their events.
pub trait Shell {
    /// A new top-level window.
    fn window(&mut self, d: &WindowDesc) -> villa::Result<WindowId>;
    /// The next event, if one is queued (never waits).
    fn next_event(&mut self) -> Option<Record>;
    /// A descriptor that turns readable when an event is queued.
    fn wake_fd(&self) -> RawFd;
    /// Window `w`'s layers, `None` for a window that is not there.
    fn window_mut(&mut self, w: WindowId) -> Option<&mut dyn Window>;
}

/// One window's layers.
pub trait Window {
    /// A new layer of `kind` under `parent` (`None`: the window's root).
    fn layer(&mut self, kind: LayerKind, parent: Option<LayerId>) -> villa::Result<LayerId>;
    /// The leases for a picture of the root layer, `w` x `h` device pixels: its target, and the picture that shows now. They
    /// may go to another thread, and come back to [`Window::show`] or [`Window::give_back`]. `None`: every buffer is the
    /// compositor's still, and `FRAME_READY` follows its next release. An error: there is no buffer for another reason (a
    /// picture is open already, no memory), and nothing follows.
    fn target(&mut self, w: i32, h: i32) -> villa::Result<Option<Leases>>;
    /// The root layer shows the picture of `leases` at the next commit; `damage` is what differs in it (device pixels).
    /// `false`: its connection went meanwhile, so there is nothing to show.
    fn show(&mut self, leases: Leases, damage: &[Rect]) -> villa::Result<bool>;
    /// The picture of `leases` is not shown.
    fn give_back(&mut self, leases: Leases);
    /// A buffer of `w` x `h` device pixels for layer `l` (not the root) to draw into, which the compositor does not hold;
    /// `age` says which earlier frame it still shows.
    fn buffer(&mut self, l: LayerId, w: i32, h: i32) -> villa::Result<(BufferId, NhShellBuffer)>;
    /// Show buffer `b` on layer `l` at the next commit; `damage` is what changed in it (device pixels).
    fn set_buffer(&mut self, l: LayerId, b: BufferId, damage: &[Rect]) -> villa::Result<()>;
    /// Whether the compositor has let go of buffer `b` (it may be drawn into again).
    fn released(&self, b: BufferId) -> bool;
    /// Every layer's change since the last commit, at once. `true`: the commit asked the compositor for a frame
    /// callback, which `FRAME_READY` follows; `false`: it asked for none (no damage, or layers only), and none comes.
    fn commit(&mut self) -> villa::Result<bool>;
    /// Layer `l` and the layers under it go at the next commit (not the root).
    fn drop_layer(&mut self, l: LayerId) -> villa::Result<()>;
    /// Layer `l`'s top-left at (`x`, `y`) device px of its parent, from the next commit.
    fn set_position(&mut self, l: LayerId, x: i32, y: i32) -> villa::Result<()>;
    /// Layer `l` shows `src` of its buffer (buffer px; `None`: all of it) stretched to `size` device px.
    fn set_crop(&mut self, l: LayerId, src: Option<Rect>, size: (i32, i32)) -> villa::Result<()>;
    /// Layer `l` shows nothing (`on` false) from the next commit, keeping its buffer; shown again, that buffer comes back
    /// whole (not the root).
    fn set_shown(&mut self, l: LayerId, on: bool) -> villa::Result<()>;
    /// Layer `l`'s opacity, applied by the compositor. False when it cannot (no `wp_alpha_modifier_v1`): the caller
    /// draws the layer with the opacity itself.
    fn set_opacity(&mut self, l: LayerId, opacity: f32) -> bool;
    /// Whether layers other than the root can be OS layers (subsurfaces and a viewporter).
    fn can_layer(&self) -> bool;
    /// The OS layers of the window, the root included.
    fn os_layers(&self) -> usize;
    /// The layer `l` is drawn into, when it is not an OS layer of its own (past [`crate::layer::MAX_OS_LAYERS`]).
    fn merged_into(&self, l: LayerId) -> Option<LayerId>;
}

/// A shell error as the editor's error.
pub fn error(e: ShellError, what: &str) -> villa::Error {
    let base = match e {
        ShellError::Disconnected | ShellError::Reconnecting => villa::Error::unavailable,
        ShellError::Timeout => villa::Error::timeout,
        ShellError::Arg | ShellError::TooSmall => villa::Error::invalid,
        ShellError::Unsupported => villa::Error::refused,
        ShellError::State | ShellError::NoMem | ShellError::Busy => villa::Error::internal,
    };
    base(format!("The window could not {what}.")).with_detail(format!("{e:?}"))
}

#[cfg(feature = "wayland")]
pub use native::Native;

#[cfg(feature = "wayland")]
mod native {
    use super::*;
    use crate::api::ShellBackend;
    use crate::wayland::WaylandShell;
    use crate::wayland::oslayer::{Layers, ROOT};
    use std::collections::BTreeMap;

    /// A window: its root layer (the window's own surface and buffers) and the layers over it.
    #[derive(Default)]
    struct Win {
        made: bool,
        /// What the root shows at the next commit: the painted frame and its damage.
        pending: Option<(Leases, Vec<Rect>)>,
        /// Made with the root layer.
        layers: Option<Layers>,
    }

    /// The Wayland shell as a [`Shell`]: each window's root layer is drawn into the window's own buffers, and its other
    /// layers are subsurfaces (`wayland::oslayer`).
    pub struct Native {
        shell: WaylandShell,
        wins: BTreeMap<WindowId, Win>,
        /// The window `window_mut` handed out last.
        at: WindowId,
    }

    impl Native {
        pub fn new(shell: WaylandShell) -> Native {
            Native {
                shell,
                wins: BTreeMap::new(),
                at: 0,
            }
        }

        /// The backend, for what the layer traits do not cover yet (acks, scale, titles).
        pub fn backend(&mut self) -> &mut WaylandShell {
            &mut self.shell
        }

        fn win(&mut self) -> villa::Result<&mut Win> {
            self.wins
                .get_mut(&self.at)
                .filter(|w| w.made)
                .ok_or_else(|| villa::Error::invalid("The window has no layers yet."))
        }

        /// The window's layers other than the root, for layer `l` (never the root).
        fn layers(&mut self, l: LayerId) -> villa::Result<&mut Layers> {
            if l == ROOT {
                return Err(villa::Error::invalid(
                    "The root layer has no position, crop, parent or buffer of this kind.",
                ));
            }
            self.win()?
                .layers
                .as_mut()
                .ok_or_else(|| villa::Error::invalid("The window has no such layer."))
        }

        fn scale120(&self) -> u32 {
            self.shell.window_scale(self.at).unwrap_or(120)
        }

        /// The connection was made again (the windows were, before `RECONNECTED`): each window's layers get new
        /// objects under its new surface, and show at its next commit.
        fn layers_again(&mut self) {
            for (id, w) in &mut self.wins {
                if let Some(l) = w.layers.as_mut()
                    && let Some(kit) = self.shell.layer_kit(*id)
                {
                    l.remake(kit, self.shell.window_scale(*id).unwrap_or(120));
                }
            }
        }
    }

    impl Shell for Native {
        fn window(&mut self, d: &WindowDesc) -> villa::Result<WindowId> {
            let id = self.shell.window_new(d).map_err(|e| error(e, "be made"))?;
            self.wins.insert(id, Win::default());
            Ok(id)
        }

        fn next_event(&mut self) -> Option<Record> {
            // an error means the connection is gone, and its `Disconnected` record was the last one handed out
            let r = self.shell.next_event().unwrap_or(None);
            if let Some(rec) = &r
                && matches!(rec.event, crate::event::ShellEvent::Reconnected)
            {
                self.layers_again();
            }
            r
        }

        fn wake_fd(&self) -> RawFd {
            self.shell.wake_fd()
        }

        fn window_mut(&mut self, w: WindowId) -> Option<&mut dyn Window> {
            if !self.wins.contains_key(&w) {
                return None;
            }
            self.at = w;
            Some(self)
        }
    }

    impl Window for Native {
        fn layer(&mut self, kind: LayerKind, parent: Option<LayerId>) -> villa::Result<LayerId> {
            let at = self.at;
            if kind != LayerKind::Root {
                return self
                    .win()?
                    .layers
                    .as_mut()
                    .ok_or_else(|| villa::Error::internal("A window with a root has no layers."))?
                    .layer(parent);
            }
            let kit = self.shell.layer_kit(at);
            let Some(win) = self.wins.get_mut(&at) else {
                return Err(villa::Error::invalid("The window is gone."));
            };
            if parent.is_some() || win.made {
                return Err(villa::Error::refused("A window has one root layer."));
            }
            let kit = kit.ok_or_else(|| villa::Error::internal("The window has no surface."))?;
            win.layers = Some(Layers::new(kit));
            win.made = true;
            Ok(ROOT)
        }

        fn target(&mut self, w: i32, h: i32) -> villa::Result<Option<Leases>> {
            self.win()?;
            match self.shell.present_begin(self.at, w, h) {
                Ok(leases) => Ok(Some(leases)),
                Err(ShellError::Busy) => Ok(None),
                Err(e) => Err(error(e, "take a buffer")),
            }
        }

        fn show(&mut self, leases: Leases, damage: &[Rect]) -> villa::Result<bool> {
            let open = self.shell.present_open(self.at, &leases);
            let win = self.win()?;
            if open {
                win.pending = Some((leases, damage.to_vec()));
            }
            Ok(open)
        }

        fn give_back(&mut self, leases: Leases) {
            self.shell.present_drop(self.at, leases);
        }

        fn buffer(
            &mut self,
            l: LayerId,
            w: i32,
            h: i32,
        ) -> villa::Result<(BufferId, NhShellBuffer)> {
            self.layers(l)?.buffer(l, w, h)
        }

        fn set_buffer(&mut self, l: LayerId, b: BufferId, damage: &[Rect]) -> villa::Result<()> {
            self.layers(l)?.set_buffer(l, b, damage)
        }

        fn released(&self, b: BufferId) -> bool {
            self.wins
                .get(&self.at)
                .and_then(|w| w.layers.as_ref())
                .is_some_and(|l| l.released(b))
        }

        /// The layers first (sync subsurfaces: their state waits for the root), then the root: its begun buffer, or a
        /// bare commit when only layers changed. A commit with a buffer asks for the next `FRAME_READY`, which comes
        /// at the window's frame callback, on its own output's clock.
        fn commit(&mut self) -> villa::Result<bool> {
            let (at, scale120) = (self.at, self.scale120());
            let win = self.win()?;
            let layered = win.layers.as_mut().is_some_and(|l| l.commit(scale120));
            match win.pending.take() {
                Some((leases, damage)) => {
                    let asked = self
                        .shell
                        .present_commit(at, leases, &damage)
                        .map_err(|e| error(e, "show its frame"))?;
                    self.shell
                        .window_dirty(at)
                        .map_err(|e| error(e, "ask for its next frame"))?;
                    Ok(asked)
                }
                None if layered => {
                    self.shell
                        .present_bare(at)
                        .map_err(|e| error(e, "show its layers"))?;
                    Ok(false)
                }
                None => Ok(false),
            }
        }

        fn drop_layer(&mut self, l: LayerId) -> villa::Result<()> {
            self.layers(l)?.drop_layer(l)
        }

        fn set_position(&mut self, l: LayerId, x: i32, y: i32) -> villa::Result<()> {
            let scale120 = self.scale120();
            self.layers(l)?.set_position(l, x, y, scale120)
        }

        fn set_crop(
            &mut self,
            l: LayerId,
            src: Option<Rect>,
            size: (i32, i32),
        ) -> villa::Result<()> {
            self.layers(l)?.set_crop(l, src, size)
        }

        fn set_shown(&mut self, l: LayerId, on: bool) -> villa::Result<()> {
            self.layers(l)?.set_shown(l, on)
        }

        fn set_opacity(&mut self, l: LayerId, opacity: f32) -> bool {
            if l == ROOT {
                let m = (f64::from(opacity.clamp(0.0, 1.0)) * f64::from(u32::MAX)).round() as u32;
                return self.shell.set_alpha(self.at, m).is_ok();
            }
            self.layers(l).is_ok_and(|ls| ls.set_opacity(l, opacity))
        }

        fn can_layer(&self) -> bool {
            self.wins
                .get(&self.at)
                .and_then(|w| w.layers.as_ref())
                .is_some_and(Layers::can_layer)
        }

        fn os_layers(&self) -> usize {
            self.wins
                .get(&self.at)
                .and_then(|w| w.layers.as_ref())
                .map_or(1, Layers::os_layers)
        }

        fn merged_into(&self, l: LayerId) -> Option<LayerId> {
            self.wins
                .get(&self.at)
                .and_then(|w| w.layers.as_ref())?
                .merged_into(l)
        }
    }
}

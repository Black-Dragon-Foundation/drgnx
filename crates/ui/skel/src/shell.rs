//! The native-first shell: a [`Shell`] makes windows and hands out their events, and each [`Window`] is a tree of
//! layers whose buffers change together at one [`Window::commit`].
//!
//! For now every window has one layer, its `Root`, over today's [`crate::api::ShellBackend`]: the root layer's buffer
//! is the window's own, and a commit is one `wl_surface.commit` of it. The other layer kinds, positions, crops and
//! opacity come on these same traits (the Living Document UI's Task 8).

use crate::api::{NhShellBuffer, ShellError, WindowDesc, WindowId};
use crate::event::Record;
use glitnir::geom::Rect;
use glitnir::layer::{LayerId, LayerKind};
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
    /// A buffer of `w` x `h` device pixels for layer `l` to draw into, which the compositor does not hold; `age`
    /// says which earlier frame it still shows.
    fn buffer(&mut self, l: LayerId, w: i32, h: i32) -> villa::Result<(BufferId, NhShellBuffer)>;
    /// Show buffer `b` on layer `l` at the next commit; `damage` is what changed in it (device pixels).
    fn set_buffer(&mut self, l: LayerId, b: BufferId, damage: &[Rect]) -> villa::Result<()>;
    /// Whether the compositor has let go of buffer `b` (it may be drawn into again).
    fn released(&self, b: BufferId) -> bool;
    /// Every layer's change since the last commit, at once.
    fn commit(&mut self) -> villa::Result<()>;
    /// Layer `l` and the layers under it go at the next commit (not the root).
    fn drop_layer(&mut self, l: LayerId) -> villa::Result<()>;
    /// Layer `l`'s top-left at (`x`, `y`) device px of its parent, from the next commit.
    fn set_position(&mut self, l: LayerId, x: i32, y: i32) -> villa::Result<()>;
    /// Layer `l` shows `src` of its buffer (buffer px; `None`: all of it) stretched to `size` device px.
    fn set_crop(&mut self, l: LayerId, src: Option<Rect>, size: (i32, i32)) -> villa::Result<()>;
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
        ShellError::State | ShellError::NoMem => villa::Error::internal,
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
    use std::collections::BTreeMap;

    /// The root layer's id in every window.
    const ROOT: LayerId = LayerId(0);

    /// What a window's root layer will show at its next commit.
    #[derive(Debug, Default)]
    struct Root {
        made: bool,
        pending: Option<(BufferId, Vec<Rect>)>,
    }

    /// The Wayland shell as a [`Shell`]: one root layer per window, drawn into the window's own buffers.
    pub struct Native {
        shell: WaylandShell,
        roots: BTreeMap<WindowId, Root>,
        /// The window `window_mut` handed out last.
        at: WindowId,
    }

    impl Native {
        pub fn new(shell: WaylandShell) -> Native {
            Native {
                shell,
                roots: BTreeMap::new(),
                at: 0,
            }
        }

        /// The backend, for what the layer traits do not cover yet (acks, scale, titles).
        pub fn backend(&mut self) -> &mut WaylandShell {
            &mut self.shell
        }

        fn root(&mut self, l: LayerId) -> villa::Result<&mut Root> {
            match self.roots.get_mut(&self.at) {
                Some(r) if l == ROOT && r.made => Ok(r),
                _ => Err(villa::Error::invalid("The window has no such layer.")),
            }
        }
    }

    impl Shell for Native {
        fn window(&mut self, d: &WindowDesc) -> villa::Result<WindowId> {
            let id = self.shell.window_new(d).map_err(|e| error(e, "be made"))?;
            self.roots.insert(id, Root::default());
            Ok(id)
        }

        fn next_event(&mut self) -> Option<Record> {
            // an error means the connection is gone, and its `Disconnected` record was the last one handed out
            self.shell.next_event().unwrap_or(None)
        }

        fn wake_fd(&self) -> RawFd {
            self.shell.wake_fd()
        }

        fn window_mut(&mut self, w: WindowId) -> Option<&mut dyn Window> {
            if !self.roots.contains_key(&w) {
                return None;
            }
            self.at = w;
            Some(self)
        }
    }

    impl Window for Native {
        fn layer(&mut self, kind: LayerKind, parent: Option<LayerId>) -> villa::Result<LayerId> {
            let Some(r) = self.roots.get_mut(&self.at) else {
                return Err(villa::Error::invalid("The window is gone."));
            };
            if kind != LayerKind::Root {
                return Ok(LayerId(1));
            }
            if parent.is_some() || r.made {
                return Err(villa::Error::refused(
                    "A window has one root layer for now; other layers are not built yet.",
                ));
            }
            r.made = true;
            Ok(ROOT)
        }

        fn buffer(
            &mut self,
            l: LayerId,
            w: i32,
            h: i32,
        ) -> villa::Result<(BufferId, NhShellBuffer)> {
            self.root(l)?;
            let b = self
                .shell
                .present_begin(self.at, w, h)
                .map_err(|e| error(e, "take a buffer"))?;
            let slot = self
                .shell
                .begun_slot(self.at)
                .ok_or_else(|| villa::Error::internal("A begun buffer has no slot."))?;
            Ok((BufferId(slot as u64), b))
        }

        fn set_buffer(&mut self, l: LayerId, b: BufferId, damage: &[Rect]) -> villa::Result<()> {
            let begun = self.shell.begun_slot(self.at).map(|s| s as u64);
            if begun != Some(b.0) {
                return Err(villa::Error::invalid(
                    "The buffer is not the one the layer was given last.",
                ));
            }
            self.root(l)?.pending = Some((b, damage.to_vec()));
            Ok(())
        }

        fn released(&self, b: BufferId) -> bool {
            usize::try_from(b.0).is_ok_and(|slot| self.shell.buffer_free(self.at, slot))
        }

        fn commit(&mut self) -> villa::Result<()> {
            let at = self.at;
            let Some((_, damage)) = self.root(ROOT)?.pending.take() else {
                return Ok(());
            };
            self.shell
                .present_commit(at, &damage)
                .map_err(|e| error(e, "show its frame"))
        }

        fn drop_layer(&mut self, l: LayerId) -> villa::Result<()> {
            self.root(l).map(|_| ())
        }

        fn set_position(&mut self, l: LayerId, x: i32, y: i32) -> villa::Result<()> {
            let _stub = (x, y);
            self.root(l).map(|_| ())
        }

        fn set_crop(
            &mut self,
            l: LayerId,
            src: Option<Rect>,
            size: (i32, i32),
        ) -> villa::Result<()> {
            let _stub = (src, size);
            self.root(l).map(|_| ())
        }

        fn set_opacity(&mut self, l: LayerId, opacity: f32) -> bool {
            let _stub = (l, opacity);
            true
        }

        fn can_layer(&self) -> bool {
            true
        }

        fn os_layers(&self) -> usize {
            1
        }

        fn merged_into(&self, l: LayerId) -> Option<LayerId> {
            let _stub = l;
            None
        }
    }
}

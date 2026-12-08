//! The requests every window kind shares (position, input region, mapped), and the windows that hang on another.
//!
//! Wayland has no child windows here: `child_new` with `NHSHELL_KIND_CHILD` is `Unsupported` (no host made one; a
//! window's own subsurfaces are its layers, `oslayer.rs`). A window's dependents are its popups.

use crate::api::*;
use crate::wayland::WaylandShell;
use glitnir::geom::Rect;

impl WaylandShell {
    /// Windows whose parent is `id` (its popups), for destroying them with it.
    pub(super) fn dependents_of(&self, id: WindowId) -> Vec<WindowId> {
        let pops = self.main.popups.iter().filter(|(_, p)| p.parent == id);
        pops.map(|(k, _)| *k).collect()
    }

    pub(super) fn window_set_position(
        &mut self,
        id: WindowId,
        x: i32,
        y: i32,
    ) -> ShellResult<bool> {
        self.popup_reposition(id, x, y)
    }

    pub(super) fn window_set_input_region(&mut self, id: WindowId, rects: &[Rect]) -> ShellResult {
        if !self.main.surfaces.contains_key(&id) {
            return Err(ShellError::State);
        }
        // the region is double-buffered: it counts from the surface's next commit, which the window now owes
        self.main
            .present_record(id, |p| p.rec.input = Some(rects.to_vec()));
        self.main.present_owe(id);
        Ok(())
    }

    pub(super) fn window_set_mapped(&mut self, id: WindowId, on: bool) -> ShellResult {
        if !self.main.surfaces.contains_key(&id) {
            return Err(ShellError::State);
        }
        if on {
            // an unmap not sent yet is taken back
            self.main.present_record(id, |p| p.rec.unmap = false);
            // a frame callback the compositor dropped while the window was hidden must not hold the pacer back: a
            // waiting pacer asks again (frame callback and an empty commit)
            self.main.present_rearm(id);
            return Ok(());
        }
        // a null buffer with the window's next commit
        self.main.present_record(id, |p| p.rec.unmap = true);
        self.main.present_owe(id);
        Ok(())
    }
}

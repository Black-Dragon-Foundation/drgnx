//! The shape of the pointer: the one place that decides it (docs/develop/ui.md, "The shape of the pointer"). It is not
//! kept: it follows from what is held, from the window's edges and the dividers between the cards, and from what the
//! documents' last frame has at the pointer ([`mynd::Under`]). A view does nothing for it. The run loop asks after each
//! pointer event and after each turn, and the shell sends only a shape that the desktop does not show yet.

use mynd::Under;
use skel::api::{
    NHSHELL_CURSOR_DEFAULT, NHSHELL_CURSOR_POINTER, NHSHELL_CURSOR_RESIZE_EW,
    NHSHELL_CURSOR_RESIZE_NS, NHSHELL_CURSOR_TEXT, ShellBackend,
};
use smidja::Axis;

use crate::frame::App;

/// The shape over a divider that moves along AXIS.
pub(crate) fn resize_shape(axis: Axis) -> u32 {
    match axis {
        Axis::Row => NHSHELL_CURSOR_RESIZE_EW,
        Axis::Column => NHSHELL_CURSOR_RESIZE_NS,
    }
}

impl App {
    /// The window that has the pointer, and the shape (`NHSHELL_CURSOR_*`) that the pointer has there now. None while no
    /// window has the pointer: its shape is another program's then.
    pub fn pointer_shape(&mut self) -> Option<(u64, u32)> {
        let (os, at) = self.pointer?;
        // what is held keeps its shape wherever the pointer goes
        if let Some(shape) = self.held_shape(os) {
            return Some((os, shape));
        }
        if let Some(shape) = crate::window_frame::edge_shape(self.edges_at(os, at)) {
            return Some((os, shape));
        }
        // a divider reaches a little over the cards beside it, and a press there takes it
        if let Some(axis) = self.divider_at(os, at) {
            return Some((os, resize_shape(axis)));
        }
        let shape = match self.docs.docs().under(os, self.lp_at(os, at)) {
            Under::Text => NHSHELL_CURSOR_TEXT,
            Under::Link => NHSHELL_CURSOR_POINTER,
            Under::Other => NHSHELL_CURSOR_DEFAULT,
        };
        Some((os, shape))
    }
}

/// Give the pointer over APP's windows its shape now, through SHELL. A shape that is not taken is no error of the editor:
/// the pointer keeps the one it has.
pub(crate) fn show(app: &mut App, shell: &mut impl ShellBackend) {
    let Some((window, shape)) = app.pointer_shape() else {
        return;
    };
    if let Err(e) = shell.set_cursor(window, shape) {
        tracing::debug!("the pointer over window {window} keeps its shape: {e:?}");
    }
}

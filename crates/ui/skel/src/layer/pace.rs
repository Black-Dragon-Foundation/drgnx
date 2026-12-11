//! One window's frames: a window draws when its own frame callback says its output is ready, so two windows on outputs
//! of different rates each keep their own rate.

use crate::api::{NHSHELL_READY_CONTENT, WindowId};
use crate::event::{Record, ShellEvent};
use std::collections::BTreeMap;

/// The frames of every window, counted from their `FRAME_READY` records that let the window draw.
#[derive(Debug, Default)]
pub struct Pace {
    frames: BTreeMap<WindowId, u64>,
}

impl Pace {
    /// Record R: true when it is a frame for its window (the window may draw now). A `FRAME_READY` says the pacer
    /// changed; READY (the shell's `window_ready` bits for a window) says whether that change lets the window draw (a
    /// commit that is only owed, or a record taken after the window drew, does not).
    pub fn on_record(&mut self, r: &Record, ready: impl FnOnce(WindowId) -> u32) -> bool {
        if !matches!(r.event, ShellEvent::FrameReady)
            || ready(r.window) & NHSHELL_READY_CONTENT == 0
        {
            return false;
        }
        *self.frames.entry(r.window).or_default() += 1;
        true
    }

    /// Window W's frames so far.
    pub fn frames(&self, w: WindowId) -> u64 {
        self.frames.get(&w).copied().unwrap_or(0)
    }
}

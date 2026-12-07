//! One window's frames: a window draws when its own frame callback says its output is ready, so two windows on outputs
//! of different rates each keep their own rate.

use crate::api::WindowId;
use crate::event::{Record, ShellEvent};
use std::collections::BTreeMap;

/// The frames of every window, counted from their `FRAME_READY` records.
#[derive(Debug, Default)]
pub struct Pace {
    frames: BTreeMap<WindowId, u64>,
}

impl Pace {
    /// Record R: true when it is a frame for its window (the window may draw now).
    pub fn on_record(&mut self, r: &Record) -> bool {
        if !matches!(r.event, ShellEvent::FrameReady) {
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

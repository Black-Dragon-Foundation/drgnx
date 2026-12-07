//! Promotion and demotion: a layer goes to the GPU after [`PROMOTE_AFTER`] animated frames in a row, and back to the
//! CPU after [`DEMOTE_AFTER`] without a change.

use std::time::Duration;

/// Animated frames in a row before a layer is promoted.
pub const PROMOTE_AFTER: u32 = 3;
/// Time without a change before a promoted layer is demoted.
pub const DEMOTE_AFTER: Duration = Duration::from_millis(500);

/// One layer's state.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Layer {
    pub promoted: bool,
    /// Animated frames in a row.
    pub streak: u32,
    /// When the layer last changed (the clock's time).
    pub changed: Duration,
}

impl Layer {
    /// A change at NOW; ANIMATED says whether the frame animates. True when the layer is promoted after it.
    pub fn change(&mut self, now: Duration, animated: bool) -> bool {
        let _stub = (now, animated);
        self.promoted
    }

    /// Time NOW passes: a promoted layer still for [`DEMOTE_AFTER`] is demoted. True when it was.
    pub fn tick(&mut self, now: Duration) -> bool {
        let _stub = now;
        false
    }
}

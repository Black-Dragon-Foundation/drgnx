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
        self.streak = if animated {
            self.streak.saturating_add(1)
        } else {
            0
        };
        if self.streak >= PROMOTE_AFTER {
            self.promoted = true;
        }
        self.changed = now;
        self.promoted
    }

    /// Time NOW passes: a promoted layer still for [`DEMOTE_AFTER`] is demoted. True when it was.
    pub fn tick(&mut self, now: Duration) -> bool {
        if self.promoted && now.saturating_sub(self.changed) >= DEMOTE_AFTER {
            self.promoted = false;
            self.streak = 0;
            return true;
        }
        false
    }

    /// When the demotion is due, for a promoted layer.
    pub fn due(&self) -> Option<Duration> {
        self.promoted.then_some(self.changed + DEMOTE_AFTER)
    }
}

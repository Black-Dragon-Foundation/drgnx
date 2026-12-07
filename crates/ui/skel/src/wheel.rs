//! The wheel: scroll records become whole steps (from the glue's `scroll.rs`, which adapted pgtk's `scroll_event`).
//!
//! Wheel records (`v120x`, `v120y`, 120 to a notch) add up to whole notches; the fraction stays in the accumulator,
//! which a new window, a new source or a change of direction resets. A finger or continuous record has no notch: it
//! carries its own pixel delta. A stop record ends a gesture and empties the accumulator.

use crate::event::ScrollEv;

/// What a scroll record makes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Steps {
    /// Whole wheel notches: `dx` to the right and `dy` down are positive.
    Notches { dx: i32, dy: i32 },
    /// A finger or continuous record's own delta, in logical pixels as the record has it.
    Pixels { dx: f64, dy: f64 },
    /// The gesture ended (momentum begins).
    Stop,
}

/// The wheel's accumulator: the fractions of a notch not yet taken, and whose they are.
#[derive(Clone, Copy, Debug, Default)]
pub struct Wheel {
    acc_x: i32,
    acc_y: i32,
    window: u64,
    source: u32,
}

impl Wheel {
    pub fn new() -> Wheel {
        Wheel::default()
    }

    /// One scroll record of WINDOW: the steps it makes, if any.
    pub fn feed(&mut self, window: u64, ev: &ScrollEv) -> Option<Steps> {
        if ev.stop != 0 {
            self.acc_x = 0;
            self.acc_y = 0;
            return Some(Steps::Stop);
        }
        if ev.v120x == 0 && ev.v120y == 0 {
            return (ev.dx != 0.0 || ev.dy != 0.0).then_some(Steps::Pixels {
                dx: ev.dx,
                dy: ev.dy,
            });
        }
        // a new window or source starts afresh; so does a turn in either direction
        let turned = |acc: i32, v: i32| acc != 0 && v != 0 && (acc < 0) != (v < 0);
        if self.window != window
            || self.source != ev.source
            || turned(self.acc_x, ev.v120x)
            || turned(self.acc_y, ev.v120y)
        {
            self.acc_x = 0;
            self.acc_y = 0;
        }
        self.window = window;
        self.source = ev.source;
        self.acc_x = self.acc_x.saturating_add(ev.v120x);
        self.acc_y = self.acc_y.saturating_add(ev.v120y);
        let (dx, dy) = (self.acc_x / 120, self.acc_y / 120);
        self.acc_x -= dx * 120;
        self.acc_y -= dy * 120;
        (dx != 0 || dy != 0).then_some(Steps::Notches { dx, dy })
    }
}

//! Memory safety, the pure half: the platform's own memory-pressure levels (a Mac's kernel event). The controller that
//! acts on the pressure is [`crate::control`].

use serde::{Deserialize, Serialize};

/// A platform's own memory-pressure level (a Mac's kernel event): normal, tight, pressure, danger. Where no pressure
/// file can be read, the controller reads it as memory some of the system.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Level {
    Normal,
    Tight,
    Pressure,
    Danger,
}

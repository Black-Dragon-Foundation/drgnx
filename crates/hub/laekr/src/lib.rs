//! Laekr, the hub's edit history (`docs/develop/hub.md`, "Crates of the hub"): the streams service, the undo of
//! agents' work and the git actions.  It is above `einherjar`, since an undo stops, prompts and rewinds sessions; no
//! crate below names it.
//!
//! - [`host`]: what these services ask of the hub.

pub mod host;

//! Eykt, the hub's clock and what is bound to time: the clock (virtual in a test build), the stall watchdog, stage
//! timestamps, the ordered disk writer and the step snapshots (docs/develop/hub.md, "Crates of the hub").  It sits on
//! `stofn` and under every crate that waits, so the one process-wide virtual clock lives here, and every crate reaches
//! it as `eykt::clock`.

pub use stofn::proc;

pub mod clock;
pub mod disk;
pub mod snapshot;
pub mod stages;
pub mod stall;

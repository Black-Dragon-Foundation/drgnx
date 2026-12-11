//! What logi's gate benches share: tafl's gate report (a `vag::Report` per bench, exit 1 on a missed bar) and its real
//! clock.

#[path = "../../../tafl/benches/common/mod.rs"]
mod gate;

pub use gate::*;

//! The runners live in `leidangr` (`leidangr::runners`); this module re-exports them, so every `crate::runners::…`
//! path still holds.  What stays in the hub: the `runner/*` and `jobs/*` method handlers ([`methods`], [`jobs`]), which
//! read the front.

pub use leidangr::runners::*;

pub mod controls;
pub mod jobs;
pub mod methods;

#[cfg(test)]
mod returned_tests;

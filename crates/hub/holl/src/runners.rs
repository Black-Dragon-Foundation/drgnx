//! The runners live in `leidangr` (`leidangr::runners`); this module re-exports them, so every `crate::runners::…`
//! path still holds.  What stays in the hub: the registry's making and its first links ([`methods`]).

pub use leidangr::runners::*;

pub mod methods;

#[cfg(test)]
mod returned_tests;

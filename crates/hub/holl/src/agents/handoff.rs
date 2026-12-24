//! The hand-off summary lives in `einherjar::handoff` (re-exported here); its test that builds a front stays here.

pub use einherjar::handoff::*;

#[cfg(test)]
mod tests;

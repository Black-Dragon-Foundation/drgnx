//! Each browser session's web proxy lives in `einherjar::web` (re-exported here); its tests that build a front stay
//! here.

pub use einherjar::web::*;

#[cfg(test)]
mod tests;

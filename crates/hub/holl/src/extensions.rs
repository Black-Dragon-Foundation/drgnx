//! The Extensions view's catalog lives in `safn`; this module re-exports it, so every `crate::extensions::…` path still
//! holds, and keeps [`methods`] (the four methods and the files they read).

pub use safn::*;

pub mod methods;

pub use methods::Hub;

//! The drgnx editor: the UI thread's loop and its frames (`docs/develop/viewer.md`).

pub mod args;
pub mod background;
pub mod chrome;
pub mod displays;
pub mod drag;
pub mod folds;
pub mod fonts;
pub mod frame;
pub mod inbox;
pub mod index;
pub mod install;
pub mod link;
pub mod models;
pub mod project;
pub mod raster;
pub mod render;
#[cfg(target_os = "linux")]
pub mod run;
#[cfg(not(target_os = "linux"))]
#[path = "run_other.rs"]
pub mod run;
pub mod scene;
pub mod self_check;
pub mod settings;
pub mod trace;
pub mod workbench;
pub mod zoom;

pub use args::Args;
pub use run::run;

//! The drgnx editor: the UI thread's loop and its frames (`docs/develop/viewer.md`).

pub mod agent;
pub mod args;
pub mod background;
pub mod chooser;
pub mod chrome;
pub mod displays;
pub mod drag;
pub mod embedder;
pub mod explorer;
pub mod folds;
pub mod fonts;
pub mod frame;
pub mod inbox;
pub mod index;
pub mod install;
pub mod keys;
pub mod link;
pub mod markup;
pub mod models;
pub mod palette;
pub mod project;
pub mod raster;
pub mod render;
pub mod run;
pub mod scene;
pub mod self_check;
pub mod settings;
pub mod start;
pub mod trace;
pub mod views;
pub mod workbench;
pub mod zoom;

pub use args::Args;
pub use run::run;

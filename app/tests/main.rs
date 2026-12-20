//! The editor's integration tests, one program (`cargo nextest run -p drgnx --test it`; a file's tests are
//! `<file>::<test>`). Each `tests/<name>.rs` is a module below, so the editor links once, not once per file. nextest
//! runs each test in a process of its own; `.config/nextest.toml` puts the `first_frame` and `frame` tests in their
//! groups by their module (docs/develop/testing.md, "One test program per crate").

mod chrome;
mod chrome_overrides;
mod displays;
mod first_frame;
mod folds;
mod fonts;
mod frame;
mod index;
mod kwin;
mod models;
mod no_c_abi;
mod pool_io;
mod project;
mod raster;
mod render;
mod scene;
mod settings;

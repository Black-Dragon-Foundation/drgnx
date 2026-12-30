//! The editor's integration tests, one program (`cargo nextest run -p drgnx --test it`; a file's tests are
//! `<file>::<test>`). Each `tests/<name>.rs` is a module below, so the editor links once, not once per file. nextest
//! runs each test in a process of its own; `.config/nextest.toml` puts the `first_frame` and `frame` tests in their
//! groups by their module (docs/develop/testing.md, "One test program per crate").

mod common;
mod cursor;

mod agent;
mod agents;
mod agents_new;
mod agents_talk;
mod card;
mod chrome;
mod chrome_overrides;
mod clipboard;
mod displays;
mod embedder;
mod explorer;
mod first_frame;
mod folds;
mod fonts;
mod forget;
mod frame;
mod history;
mod index;
mod kept;
mod key_profile;
mod keys;
mod kwin;
mod many;
mod many_lines;
mod marks;
mod markup;
mod memory_rows;
mod menus;
mod models;
mod moved;
mod no_c_abi;
mod packs;
mod palette;
mod pane;
mod pasting;
mod perf;
mod pieces;
mod pointer_edges;
mod pointer_scale;
mod pointer_shape;
mod pool_io;
mod private;
mod project;
mod projects;
mod quick;
mod raster;
mod render;
mod restore;
mod review;
mod scene;
mod settings;
mod single;
mod small;
mod start;
mod strip;
mod thumb;
mod typing;
mod ui_scene_file;
mod window_frame;
mod windows;

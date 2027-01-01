//! vefr (*vefr*, the weave): the editor's text.
//!
//! - [`Buffer`]: a rope on the text tree (a B+ tree with pages of fixed sizes), with char and line dimensions, mapped
//!   huge files, edit stamps (`apply` returns what `skra` records) and anchors that resolve across versions. Positions
//!   are chars.
//! - A pure model: no thread, no store, no I/O except the map's open (through eitri). It runs on the UI thread.
//!
//! Docs: `docs/develop/text.md`.

mod anchor;
mod buffer;
mod find;
mod mapped;
mod original;
mod pattern;
mod platform;
mod rope;
mod stamp;
mod summary;
mod text_tree;

pub use anchor::{ANCHOR_WINDOW, Anchor, Bias, Moved, carries};
pub use buffer::Buffer;
pub use original::Original;
pub use pattern::{Ended, LINE_MOST, Matcher, Query, Wrong};
pub use rope::Rope;
pub use stamp::{Applied, Edit, Stamp, WriterKey};
pub use summary::{Point, TextSummary};
pub use text_tree::reads;

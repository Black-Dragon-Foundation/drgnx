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
mod compact;
mod mapped;
mod original;
mod rope;
mod stamp;
/// Zed's sum tree, vendored (see `THIRD_PARTY.md`); public because `spor`'s merge state uses it.
pub mod sum_tree;
mod summary;
mod text_tree;

pub use anchor::{ANCHOR_WINDOW, Anchor, Bias, Moved};
pub use buffer::Buffer;
pub use original::Original;
pub use rope::Rope;
pub use stamp::{Applied, Edit, Stamp, WriterKey};
pub use summary::{Point, TextSummary};

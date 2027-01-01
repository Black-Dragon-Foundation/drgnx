//! skuggsja (*skuggsjá*, a mirror): the buffer's display layers (`docs/develop/display.md`).
//!
//! A [`DisplayMap`] is the derived state of one `vefr::Buffer` and one `skjal::View`: the buffer's lines, the view's folds
//! hiding some of them, tabs expanded and long lines wrapped. It holds the buffer's `local_version` it was synced to, and
//! [`layout_visible`] refuses a map that is older than its buffer. Only the lines in the window are shaped, through
//! `stafr`'s one line cache. [`highlight`] colours the visible range from a tree-sitter parse made on the pool.
//!
//! The crate defines no fold, wrap or scroll of its own: they are the view's. It draws nothing and emits no primitive;
//! the `view` block of the UI reads [`Visible`].

mod columns;
mod counts;
mod folds;
pub mod highlight;
mod layout;
mod lines;
pub mod minimap;
pub mod remote;
pub mod tabs;
pub mod wrap;

pub use layout::{Highlights, NoHighlights, Visible, Window, coloured, layout_visible};
pub use lines::DOT_CELLS;
pub use lines::{
    DisplayCfg, DisplayLine, DisplayMap, DisplayPoint, EXACT, FoldSummary, LONG_LINE, SLICE_MARGIN,
    shown_lines,
};

//! greidi (*greiði*, help given): the accessibility tree (docs/develop/standards/accessibility.md).
//!
//! One AccessKit tree per window, a graft (a subtree with its own `TreeId`) per pane. Until an assistive technology
//! listens, [`Tree::active`] is false and the documents build no meaning at all. The tree keeps the nodes it was given,
//! so a check (and a test) reads what an assistive technology would. The platform adapter (AT-SPI on zbus 6 and tokio)
//! is the UI plan's Task 7b; until it lands every tree is detached.

pub mod text;
mod tree;

pub use accesskit;
pub use tree::Tree;

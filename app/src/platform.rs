//! What the editor asks of the system (docs/develop/standards/platform.md).

/// Whether the system draws a title bar and a resize band of its own (macOS, `skel`'s `macos/resize.rs`), which take
/// their presses first.
#[doc(hidden)]
pub const DESKTOPS_OWN: bool = cfg!(target_os = "macos");

/// The program of the system that opens an address in the browser.
pub(crate) const OPENER: &str = if cfg!(target_os = "macos") {
    "open"
} else {
    "xdg-open"
};

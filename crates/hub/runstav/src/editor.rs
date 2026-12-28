//! What `drgnx` and the editor it starts say to each other: `drgnx` adds [`ANNOUNCE_FLAG`] to the editor's arguments and
//! returns at the line [`WINDOW_OPEN`] on the editor's stdout, or at the editor's end. Without `--wait` it adds
//! [`DETACH_FLAG`] too, since it then leaves the editor's pipes.

/// The argument that asks the editor to say when its window is open.
pub const ANNOUNCE_FLAG: &str = "--announce-window";

/// The argument that asks the editor, after that line, to point its stdout and stderr at `/dev/null`.
pub const DETACH_FLAG: &str = "--detach-output";

/// The line the editor then writes on stdout, once: when its first frame is committed, or when its window starts hidden
/// (suspended), which gets a frame only once it shows.
pub const WINDOW_OPEN: &str = "drgnx: window open";

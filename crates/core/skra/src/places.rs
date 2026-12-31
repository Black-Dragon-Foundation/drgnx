//! The remembered places: which windows were open, their tabs, and the user's place in each view, for the next start.
//!
//! One folder has one log, and the editor that has the lock `lock` in it is its one writer. The log has names of files,
//! ids and numbers, and never the text of a file, a search or a message (docs/develop/restore.md).
//!
//! - [`Whole`] is all that is remembered, and [`Change`] is one change of it ([`Whole::apply`]).
//! - [`PlacesLog`] is the files: a group of changes is one frame, so it is whole or not there. A torn end is cut. After a
//!   write that fails, the next one makes a new file with all that is known then.

mod log;
mod record;

pub use log::{Found, PlacesLog, Read};
pub use record::{
    Agent, Agents, Away, Basis, BottomSide, Change, Clipboard, Closed, Ended, Explorer, Frame,
    History, Id, Inside, Kept, Layout, LeftSide, Node, Panel, Path, Piece, Place, RANGES_MOST,
    Review, RightSide, Shape, Shows, Side, Size, Spot, Step, Tab, TabNo, VALUES_MOST, Value, What,
    Whole, Window, WindowNo, WorkView,
};

/// The number of the format that this program writes. It reads the one before it too.
pub const FORMAT: u64 = 3;
/// So many projects are remembered.
pub const PROJECTS_AWAY: usize = 50;
/// The most projects whose places are kept, whatever the owner sets.
pub const PROJECTS_MOST: usize = 200;
/// The most windows of one project, the same.
pub const WINDOWS_MOST: usize = 32;
/// So many windows of one project.
pub const WINDOWS_AWAY: usize = 8;

//! What `drgnx` and the editor it starts say to each other: `drgnx` adds [`ANNOUNCE_FLAG`] to the editor's arguments and
//! returns at the line [`WINDOW_OPEN`] on the editor's stdout, or at the editor's end. Without `--wait` it adds
//! [`DETACH_FLAG`] too, since it then leaves the editor's pipes. One editor runs for each profile: a second start gives what
//! it was asked to open to the first ([`Call`]).

use serde::{Deserialize, Serialize};

/// The argument that asks the editor to say when its window is open.
pub const ANNOUNCE_FLAG: &str = "--announce-window";

/// The argument that asks the editor, after that line, to point its stdout and stderr at `/dev/null`.
pub const DETACH_FLAG: &str = "--detach-output";

/// The line the editor then writes on stdout, once: when its first frame is committed, or when its window starts hidden
/// (suspended), which gets a frame only once it shows. A second start writes it when the editor that runs took its path.
pub const WINDOW_OPEN: &str = "drgnx: window open";

/// The argument of a program that waits for the user (`EDITOR="drgnx --wait"`): a second start ends when the tab of its
/// file closes.
pub const WAIT_FLAG: &str = "--wait";

/// The number of the form of a [`Call`]. The editor that runs answers [`REFUSED`] to a number that it does not know.
pub const CALL: u32 = 1;

/// The editor took the call: what it names opens there.
pub const TAKEN: &str = "taken";

/// The tab that a waiting call opened is closed.
pub const CLOSED: &str = "closed";

/// The editor does not know this form of a call: it is of another version.
pub const REFUSED: &str = "no";

/// What a second start asks of the editor that runs: one line of JSON on its socket ([`crate::paths::editor_socket`]). The
/// answers are lines too.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Call {
    pub call: u32,
    /// What to open, canonical, as path text (`crate::path_text`); none: the window only comes to the front.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The path is a folder: it is the window's project then.
    #[serde(default)]
    pub folder: bool,
    /// The desktop's word that the caller may bring a window to the front (`XDG_ACTIVATION_TOKEN`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// The caller stays until the tab closes ([`CLOSED`]).
    #[serde(default)]
    pub wait: bool,
}

impl Call {
    /// The call in LINE; none when it is no call, or one of a form that this version does not know.
    pub fn parse(line: &str) -> Option<Call> {
        let form: serde_json::Value = serde_json::from_str(line).ok()?;
        if form["call"].as_u64() != Some(u64::from(CALL)) {
            return None;
        }
        serde_json::from_value(form).ok()
    }
}

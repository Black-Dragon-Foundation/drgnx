//! Build-output folders a stage's preset declares (docs/develop/forseti.md, "Outputs"; `vordr::preset` reads them from
//! the preset files). Pure: the hub resolves a stage's outputs into [`OutputDecl`]s in the job's [`crate::Derived`];
//! `sleipnir` mounts a folder for each one (a fixed folder per job today, a pooled one from Task 27) at the path
//! [`inside_of`] names. Nothing here names a tool: the variable, the flag and the path are the preset's.

use serde::{Deserialize, Serialize};

/// Where an output whose tool is pointed at it by an env var or a flag appears inside the container: `/outputs/NAME`.
pub const OUTPUTS_INSIDE: &str = "/outputs";

/// How a borrowed output folder reaches the tool.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Point {
    /// An environment variable holding the folder's path ([`inside_of`]).
    Env(String),
    /// Argv items appended to the command, `{dir}` replaced by the folder's path.
    Flag(Vec<String>),
    /// A bind mount at the output's `path` under the source.
    Mount,
}

/// When a folder may be reused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reuse {
    Always,
    /// Only with the same hash of these files (the hash joins the folder's partition).
    Lock(Vec<String>),
}

/// How a folder is trimmed: files under `dirs` unread for `unread_days` go; over the cap, the `drop_order` entries go
/// in order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrimDecl {
    pub unread_days: u32,
    pub dirs: Vec<String>,
    pub drop_order: Vec<String>,
}

/// One build-output folder of a stage.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputDecl {
    /// A plain word: the output's name in `{out:NAME}`, in the register and in `jobs why`.
    pub name: String,
    /// Its path under the source (the mountpoint of a `Point::Mount`).
    pub path: String,
    pub point: Point,
    /// The tool trusts file mtimes: the manifest sync applies (Task 27).
    pub mtime: bool,
    pub reuse: Reuse,
    pub trim: TrimDecl,
}

/// Where the output appears inside the container: its `path` under `/work` for a mount, else `/outputs/NAME`. The same
/// path for every job, so package ids, fingerprints and compiler-cache keys are equal across worktrees.
pub fn inside_of(o: &OutputDecl) -> String {
    match o.point {
        Point::Mount => format!("/work/{}", o.path.trim_start_matches("./")),
        Point::Env(_) | Point::Flag(_) => format!("{OUTPUTS_INSIDE}/{}", o.name),
    }
}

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

/// What a stage keeps of its pooled output folder (`outputs-mode`): the folder it built in (`keep`, the default), or nothing
/// (`scratch`): the stage reads the newest folder of its `outputs-share` as a disposable view, and the view is dropped at
/// the job's end, whatever the verdict. A scratch stage owns no folder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutputsMode {
    #[default]
    Keep,
    Scratch,
}

impl OutputsMode {
    /// The word of the pack key, or none for a word that names no mode.
    pub fn from_word(word: &str) -> Option<OutputsMode> {
        match word {
            "keep" => Some(OutputsMode::Keep),
            "scratch" => Some(OutputsMode::Scratch),
            _ => None,
        }
    }
}

/// When a folder may be reused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reuse {
    Always,
    /// Only with the same hash of these files (the hash joins the folder's partition).
    Lock(Vec<String>),
}

/// How a folder's units are removed: the units a passing job did not use go by `prune`. No size cap and no age of a file
/// decides (a folder is removed whole by the disk plan, or not at all): an access time says nothing the build's own
/// record of what it used does not say better.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrimDecl {
    /// What the job's tool used, for the removal of what it did not ([`PruneDecl`]); none: nothing is removed at its end.
    #[serde(default)]
    pub prune: Option<PruneDecl>,
}

/// The removal of unused units from a folder when a job that built in it passes (the job's own end, never an age, a size
/// or an access time). The job writes the keys of every unit it used, fresh ones included, one a line, to `used` (a path
/// under the folder); the runner removes, under each of `dirs`, every entry whose name holds a match of `key` that is not
/// among them, and counts the bytes. An entry with no match stays. A job that failed, or wrote no list, removes nothing,
/// and the list is deleted at every borrow, so no job reads an older one. The runner knows no tool's name: the preset names
/// the file, the pattern and the folders.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PruneDecl {
    /// The file the job writes, relative to the folder.
    pub used: String,
    /// A regular expression: the part of an entry's name that names its unit (the text it matches is the line in `used`).
    pub key: String,
    /// The folders, relative to the folder, whose entries are unit files or unit folders.
    pub dirs: Vec<String>,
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

/// How the job sees one pooled output folder: the one decider of the mount (docs/develop/forseti.md, "Outputs"). A
/// stage never gets the folder at another place by another rule (a stage that writes its tree, or not).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contract {
    /// Where the folder is mounted: the tool's default path, `/work/<cwd>/<path>`, so a script that ignores the preset's
    /// variable still writes into the folder.
    pub inside: String,
    /// The variables that name the same path for a tool that reads one (an `Env` point), set for every job.
    pub env: Vec<(String, String)>,
}

/// The [`Contract`] of output O for a stage run in CWD (a folder under the source; empty: its root).
pub fn contract(cwd: &std::path::Path, o: &OutputDecl) -> Contract {
    let mut at = std::path::PathBuf::from("/work");
    for p in [cwd, std::path::Path::new(&o.path)] {
        for c in p.components() {
            if let std::path::Component::Normal(n) = c {
                at.push(n);
            }
        }
    }
    let inside = at.display().to_string();
    let env = match &o.point {
        Point::Env(v) => vec![(v.clone(), inside.clone())],
        Point::Flag(_) | Point::Mount => vec![],
    };
    Contract { inside, env }
}

/// `(path, git blob id)` of the lock files that OUTPUTS reuse by ([`Reuse::Lock`]), read from LISTING (the frozen tree's
/// `(path, git blob id)` of every file), sorted by path and without repeats. A lock file the tree lacks is left out, as
/// the key's hash counts it absent. The hub puts them into the job's `derived.lock_blobs`.
pub fn lock_blobs(outputs: &[OutputDecl], listing: &[(String, String)]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = outputs
        .iter()
        .filter_map(|o| match &o.reuse {
            Reuse::Lock(files) => Some(files),
            Reuse::Always => None,
        })
        .flatten()
        .filter_map(|f| {
            listing
                .iter()
                .find(|(p, _)| p == f)
                .map(|(p, b)| (p.clone(), b.clone()))
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Where the output appears inside the container: its `path` under `/work` for a mount, else `/outputs/NAME`. The same
/// path for every job, so package ids, fingerprints and compiler-cache keys are equal across worktrees.
pub fn inside_of(o: &OutputDecl) -> String {
    match o.point {
        Point::Mount => format!("/work/{}", o.path.trim_start_matches("./")),
        Point::Env(_) | Point::Flag(_) => format!("{OUTPUTS_INSIDE}/{}", o.name),
    }
}

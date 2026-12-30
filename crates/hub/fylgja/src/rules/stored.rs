//! A rule as the store keeps it, and the checkout that it is bound to (docs/develop/coordination.md, "Rules of a
//! project"). The store holds it as the data of a grant of the project; only the user writes it.

use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::rule::Rule;

/// A checkout by what a clone cannot copy: its true path and the identity of its `.git` (device and inode).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Checkout {
    pub path: PathBuf,
    pub dev: u64,
    pub ino: u64,
}

/// What a session can change with no question, weakest first: the reach that the user saw at the yes. A session with no
/// sandbox has none, and no rule answers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reach {
    /// The project is read-only to it: it writes only a folder of its own.
    Reads,
    /// It writes its own copy of the project.
    Writes,
}

/// A file that says what a command does, and its hash at the yes; no hash: it was not there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Behind {
    /// From the top of the work tree.
    pub path: String,
    pub hash: Option<String>,
}

/// A rule of a project and the checkout where the user said yes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stored {
    pub rule: Rule,
    pub reach: Reach,
    pub behind: Vec<Behind>,
    pub checkout: Checkout,
    /// When the user said yes, in seconds since the epoch.
    pub at: f64,
}

impl Stored {
    /// DATA read as a rule; none for a form that this version does not know, which is no rule.
    pub fn parse(data: &serde_json::Value) -> Option<Stored> {
        serde_json::from_value(data.clone()).ok()
    }
}

/// The top of the work tree that FOLDER is in, by its true name: the nearest folder that holds a `.git`.
pub fn top_of(b: &saman::Blocking, folder: &Path) -> Option<PathBuf> {
    let folder = eitri::fs::canonicalize(b, folder).ok()?;
    // `top_of` looks above a file, so a name in the folder stands for one
    norn::deny::top_of(b, &folder.join("x")).map(Path::to_path_buf)
}

/// The main checkout of the linked worktree at TOP: only when its `.git` file names a folder of the main checkout's
/// `.git/worktrees` and that folder names the `.git` file back.
fn main_of(b: &saman::Blocking, top: &Path) -> Option<PathBuf> {
    let dot_git = top.join(".git");
    let text = eitri::fs::read_to_string(b, &dot_git).ok()?;
    let named = text.strip_prefix("gitdir:")?.trim();
    let admin = eitri::fs::canonicalize(b, top.join(named)).ok()?;
    let worktrees = admin.parent()?;
    let common = worktrees.parent()?;
    if worktrees.file_name()? != "worktrees" || common.file_name()? != ".git" {
        return None;
    }
    let back = eitri::fs::read_to_string(b, admin.join("gitdir")).ok()?;
    let back = eitri::fs::canonicalize(b, admin.join(back.trim())).ok()?;
    (back == eitri::fs::canonicalize(b, &dot_git).ok()?)
        .then(|| common.parent().map(Path::to_path_buf))?
}

/// The checkout that the work tree at TOP counts as: a linked worktree counts as its main checkout; all else, a
/// submodule and a worktree that does not point back too, counts as itself.
pub fn checkout(b: &saman::Blocking, top: &Path) -> Option<Checkout> {
    let path = main_of(b, top).unwrap_or_else(|| top.to_path_buf());
    let meta = eitri::fs::metadata(b, path.join(".git")).ok()?;
    Some(Checkout {
        path,
        dev: meta.dev(),
        ino: meta.ino(),
    })
}

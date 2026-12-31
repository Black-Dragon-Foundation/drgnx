//! The Explorer's listing over the wire (`explorer/list`; docs/develop/hub.md, "The Explorer's listing"): one folder's
//! entries as plain values, a window of them, with git marks when asked. The editor keeps the models; the hub keeps
//! only the folders it watches for a connection, and says on the change bus (the store `explorer`) when one changed.

use super::{Method, invalid, method};
use crate::types::{AbsPath, PathText};
use crate::wire::Error;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The most names `exclude` takes.
pub const EXCLUDE_MAX: usize = 256;
/// The most entries one answer holds, and the window it holds when the call does not say.
pub const LIMIT_MAX: u32 = 20_000;
pub const LIMIT_DEFAULT: u32 = 5_000;

/// `explorer/list`: the entries of folder DIR from OFFSET on, at most LIMIT, folders first and then names in natural,
/// case-insensitive order (`file2` before `file10`); the names EXCLUDE says are left out (default: the version-control
/// folders, `.DS_Store`, `__pycache__` and `.#…` locks; exact names or globs with `*` and `?`). TOTAL is how many
/// entries the folder has, so a window knows what is past it. With REPO, an entry carries the git mark of its path in
/// that repository (a folder: the strongest mark of what is inside it), and HEAD is the branch it is on. With WATCH true the hub also publishes one
/// change of the bus store `explorer` (`Delta::Folders`, which names DIR) each time DIR changes (a name made, removed
/// or renamed in it); with WATCH false or left out, an earlier watch of DIR by this connection ends. The watches of a
/// connection end with it. WATCH false asks for that end alone: the folder is not read and the answer has no entries,
/// so its TOTAL of 0 does not say that the folder is empty. DIR, each entry's name and the folders of the bus change
/// keep every byte of a name ([`crate::path_text`]).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListParams {
    pub dir: PathText,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<AbsPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch: Option<bool>,
}

/// What git says about a path (the strongest first by rank, as in the Explorer's marks).
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Mark {
    Ignored,
    Untracked,
    Added,
    Renamed,
    Modified,
    Deleted,
    Conflict,
}

/// One entry of a folder.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListEntry {
    /// As [`crate::path_text`] writes it.
    pub name: String,
    /// A folder, or a link to one.
    pub folder: bool,
    /// The git mark, when the call named a repository and git has something to say of this path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<Mark>,
}

/// Where a repository stands: its branch, and how many commits that is ahead of and behind the one it follows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Head {
    /// None: a commit is checked out, and no branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The start of the commit that is checked out with no branch; none on a branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    pub ahead: u32,
    pub behind: u32,
}

/// `explorer/list`'s answer: the window of entries, and how many the folder holds in all.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListAnswer {
    /// At most [`LIMIT_MAX`], the largest window a call may ask for.
    #[schemars(length(max = 20_000))]
    pub entries: Vec<ListEntry>,
    pub total: u32,
    /// Of the repository that holds the folder, when the call named one: none in a folder of no repository, and none
    /// until the hub has read git (the bus store `explorer` says when it has, and when it changes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<Head>,
}

fn check_list(p: &ListParams) -> Result<(), Error> {
    if p.limit.is_some_and(|n| !(1..=LIMIT_MAX).contains(&n)) {
        return Err(invalid("limit", "1 to 20000"));
    }
    if p.exclude.as_ref().is_some_and(|e| e.len() > EXCLUDE_MAX) {
        return Err(invalid("exclude", "at most 256 names"));
    }
    Ok(())
}

pub(crate) fn methods() -> Vec<Method> {
    vec![method!(
        "explorer/list", ExplorerList(ListParams) -> ListAnswer,
        size: Small,
        classes: [User], writes: false, program: Free,
        doc: "list a folder for the Explorer: a window of its entries (folders first, natural order, the excluded names left out) with the total and, with a repository, each entry's git mark and the branch; with watch the hub publishes a change of the bus store explorer when the folder changes",
        check: check_list,
    )]
}

#[cfg(test)]
mod tests {
    use crate::registry::find;
    use serde_json::json;

    /// test-pattern: the registry's decode, which runs the method's check.
    #[test]
    fn the_listing_takes_a_window_and_a_bounded_exclude() {
        let decode = |p: serde_json::Value| (find("explorer/list").unwrap().decode)(&p).map(|_| ());
        assert!(decode(json!({"dir": "/r"})).is_ok());
        assert!(decode(json!({"dir": "/r", "offset": 5, "limit": 20000, "watch": true})).is_ok());
        assert!(decode(json!({"dir": "/r", "limit": 0})).is_err());
        assert!(decode(json!({"dir": "/r", "limit": 20001})).is_err());
        let many: Vec<String> = (0..257).map(|i| format!("n{i}")).collect();
        assert!(decode(json!({"dir": "/r", "exclude": many})).is_err());
        assert!(
            decode(json!({"dir": "r"})).is_err(),
            "a folder is an absolute path"
        );
        assert!(decode(json!({"dir": "/r", "other": 1})).is_err());
        assert!(
            decode(json!({"dir": "/r\u{0}E9/d\u{0}FF"})).is_ok(),
            "a folder whose name is not UTF-8"
        );
        assert!(decode(json!({"dir": "/r/\u{0}2F"})).is_err());
        assert!(decode(json!({"dir": "/r/\u{0}"})).is_err());
    }
}

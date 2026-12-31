//! The language packs' methods (`docs/develop/packs.md`): which packs are there, a pack from a folder or a git
//! repository, the user's yes, the removal, and the languages of a project whose pack is not installed. Every method is the
//! user's: no agent and no extension installs or removes a pack. A pack's change of state is a `bus/change` of the store
//! `packs` (docs/develop/bus.md).
//!
//! A call that starts work answers when that work ends (the packs' store says how far it is). The work goes on when the
//! caller goes away.

use super::{Empty, method};
use crate::registry::Method;
use crate::types::{AbsPath, null_as_empty};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Where a pack is.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum PackSource {
    Folder {
        path: AbsPath,
    },
    /// A public `https` address. Without `commit`, the repository's head as it is now.
    Git {
        address: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
    },
}

/// `packs/add`'s params.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddParams {
    pub source: PackSource,
}

/// `packs/install`'s params: a shipped pack by name, or the yes to a pack that waits for it, with the tree that was shown.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InstallParams {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<String>,
}

/// `packs/remove`'s params.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoveParams {
    pub name: String,
}

/// `packs/missing`'s params: a folder of the project that is asked about.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MissingParams {
    pub project: AbsPath,
}

/// Where a pack stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum PackState {
    Absent,
    /// Its source is here and the user was asked.
    Asked,
    Working,
    Installed,
    /// The last operation failed; what was installed before it still is.
    Failed,
    /// A shipped pack that the user removed.
    Removed,
}

/// What a pack's source was read to be: the user's yes names `tree`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct PackOffer {
    pub tree: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// What a yes lets happen, a line each.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub rights: Vec<String>,
}

/// One pack.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PackRow {
    pub name: String,
    /// Whether this drgnx ships it.
    pub shipped: bool,
    pub state: PackState,
    /// `fetch`, `build` or `release`, while it is `working`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    /// The version that is installed, whatever is under way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// While it is `asked`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offer: Option<PackOffer>,
    /// Why it is `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// `packs/list`'s answer: the shipped packs and the installed ones of others, by name.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct PackList {
    pub packs: Vec<PackRow>,
}

/// `packs/missing`'s answer: the shipped packs that the project's files need and that are not installed.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct MissingPacks {
    pub packs: Vec<String>,
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "packs/list", PacksList(Empty) -> PackList,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "every language pack and where it stands",
        ),
        method!(
            "packs/add", PacksAdd(AddParams) -> PackRow,
            size: Small,
            classes: [User], writes: true, program: Asks,
            doc: "bring a pack's source from a folder or a public https git repository and read it; nothing is built until packs/install says yes to the tree that the answer shows",
        ),
        method!(
            "packs/install", PacksInstall(InstallParams) -> PackRow,
            size: Small,
            classes: [User], writes: true, program: Asks,
            doc: "build and install a shipped pack, or say yes to the tree of a pack that packs/add read",
        ),
        method!(
            "packs/remove", PacksRemove(RemoveParams) -> PackRow,
            size: Small,
            classes: [User], writes: true, program: Asks,
            doc: "remove a pack; its files are text again with no restart",
        ),
        method!(
            "packs/missing", PacksMissing(MissingParams) -> MissingPacks,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the shipped packs that the files of this project need and that are not installed",
        ),
    ]
}

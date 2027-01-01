//! The extensions of the signed list (`docs/develop/packs.md`, "The signed list"): what there is, what a project
//! misses, and install, update, remove and stop. The hub is the only writer of what is installed. Nothing is fetched
//! before the user's yes, and no agent installs, updates or removes one. A change of a state is a `bus/change` of the
//! store `packs` (docs/develop/bus.md).
//!
//! A call that starts work answers at once with the rows in `working`; the bus says how far the work is.

use super::{Empty, method};
use crate::registry::Method;
use crate::types::{AbsPath, null_as_empty};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Where an extension is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ShelfState {
    Absent,
    Working,
    Installed,
    /// The last operation failed; what was installed before it still is.
    Failed,
    /// Installed, and its parser is not built: nothing failed. `extensions/install` builds it.
    Unbuilt,
    /// The list withdrew the installed version: its library is not opened again.
    Withdrawn,
}

/// What the list is that the rows come from.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListFacts {
    pub number: u64,
    /// The day that the list was made.
    pub date: String,
    /// It came with this drgnx, not from the network.
    pub from_release: bool,
}

/// One extension.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct ShelfRow {
    pub id: String,
    pub name: String,
    /// In our signed list.
    pub ours: bool,
    pub state: ShelfState,
    /// `fetch`, `check`, `build` or `server`, while it is `working`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    /// The version that is installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// A newer version of the list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<String>,
    /// The version that the list has, installed or not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listed: Option<String>,
    /// What it gives, as the kinds of its parts ([`Part::kind`]): of the installed one, else of the list. Empty: not
    /// known.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<String>,
    /// The file endings that it opens, without the dot: of the installed one, else of the list. The Extensions view
    /// finds an extension by them.
    #[serde(
        default,
        deserialize_with = "null_as_empty",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub endings: Vec<String>,
    /// What a download brings, in bytes.
    pub size: u64,
    /// It cannot be installed here yet: the list has ready parsers, none for this computer, and none is on its disk.
    pub needs_compiler: bool,
    /// It is installed, and its parser is not on this computer: no colours and no definitions until an install.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub parser_missing: bool,
    /// Of an installed one that is not ours and has a parser of its own: how that parser runs on this computer, or why
    /// it does not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Why it is `failed` or `withdrawn`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The address that it came from, of an extension that is not ours.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// Whether the newer version reaches more than the installed one. Absent: its files are not on this computer
    /// yet. The hub compares again before each update.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asks_more: Option<bool>,
    /// While it is `working`: the bytes on the disk of `size`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub got: Option<u64>,
    /// The download brings a newer text of this language, and the one that is held stays (the user changed it, or its
    /// parser is not there yet).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub newer: bool,
}

/// An extension of another person that our list only announces. drgnx checked nothing of it: it is added by its
/// address (`extensions/inspect`, then `extensions/add`), never installed by its id.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct ShelfOther {
    pub id: String,
    pub name: String,
    /// One line of its author.
    pub summary: String,
    pub address: String,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub kinds: Vec<String>,
}

/// One line of what an extension reaches.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Reach {
    /// `program`, `settings`, `reads`, `download`, `project-code`, `debugger`, `parser`, `helper`, `in-program` or
    /// `files`.
    pub kind: String,
    /// The server, adapter or grammar.
    pub name: String,
    pub value: String,
}

/// One part of an extension.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Part {
    /// `colours`, `definitions`, `server`, `formatter` or `debugger`.
    pub kind: String,
    pub name: String,
}

/// What the user reads before a yes.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Card {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub summary: String,
    pub version: String,
    #[serde(default)]
    pub license: String,
    /// The address and the commit that were read.
    pub address: String,
    pub commit: String,
    /// The yes is for this hash of the files.
    pub hash: String,
    pub size: u64,
    /// In our signed list.
    pub ours: bool,
    /// The installed version, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed: Option<String>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub parts: Vec<Part>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub reach: Vec<Reach>,
    /// The lines of `reach` that the installed version has not; empty for a first install.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub added: Vec<Reach>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub endings: Vec<String>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub names: Vec<String>,
    /// Endings of our signed list: it does not get them unless the user gives them.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub taken: Vec<String>,
    /// Why it cannot be installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
}

/// `extensions/inspect`'s params: an extension by its id, or an address that the user gave. Reading starts only
/// after a press of the user.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShelfInspect {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// An `https` address of a git repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// None: the newest one; the card says which it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// A copy of the repositories on this computer, in place of the network.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<AbsPath>,
}

/// `extensions/add`'s params: the user's yes for an extension that is not in our list.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct ShelfAdd {
    pub address: String,
    pub commit: String,
    /// The hash of the card.
    pub hash: String,
    /// Endings of the card's `taken` that the user gives it.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub endings: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<AbsPath>,
}

/// `extensions/update`'s params.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShelfUpdate {
    pub id: String,
    /// The hash of the newer version's card: needed when it reaches more, and for an extension that is not ours.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<AbsPath>,
}

/// One version of an extension.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShelfVersion {
    pub version: String,
    pub commit: String,
    pub in_use: bool,
    /// It is on the disk.
    pub kept: bool,
}

/// `extensions/page`'s answer: what the page of one extension shows, from the disk.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct ShelfPage {
    pub row: ShelfRow,
    /// Of the installed version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<Card>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub versions: Vec<ShelfVersion>,
    /// Its agent program has a folder with something in it, its sign-in and its files: a removal asks first.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keeps: bool,
}

/// `extensions/shelf`'s answer: every extension of the list and every installed one, by id.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Shelf {
    /// None: this drgnx has no list (a build with no release folder).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list: Option<ListFacts>,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub rows: Vec<ShelfRow>,
    /// A newer list was taken, and it is not on this computer any more: `extensions/refresh` gets it again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub gone: bool,
    /// The announced ones that are not installed.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub other: Vec<ShelfOther>,
}

/// `extensions/missing`'s params: a folder of the project that is asked about.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectParams {
    pub project: AbsPath,
}

/// A language server that the install of a language can get too.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServerAsk {
    pub id: String,
    pub name: String,
    pub size: u64,
}

/// A language of the project that is not installed.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct MissingLanguage {
    pub id: String,
    pub name: String,
    /// How many files of the project are its, and the size of its download.
    pub files: u32,
    pub size: u64,
    pub needs_compiler: bool,
    #[serde(default, deserialize_with = "null_as_empty")]
    pub servers: Vec<ServerAsk>,
    /// Other extensions of the list that it uses (PHP uses HTML): each is offered as a row of its own, ticked, and
    /// the user can leave it out. Installed ones are not named.
    #[serde(default, deserialize_with = "null_as_empty")]
    pub uses: Vec<String>,
}

/// `extensions/missing`'s answer: the one question of a project. The editor leaves out what `packs.do-not-ask` names.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Missing {
    #[serde(default, deserialize_with = "null_as_empty")]
    pub languages: Vec<MissingLanguage>,
}

/// `extensions/install`'s params: the user's yes.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct ShelfInstall {
    pub ids: Vec<String>,
    /// The language servers that the user ticked (their ids).
    #[serde(default, deserialize_with = "null_as_empty")]
    pub servers: Vec<String>,
    /// A copy of our repository on this computer, in place of the network ("Install from a folder"). The signature
    /// check is the same.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<AbsPath>,
}

/// One extension by its id.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShelfId {
    pub id: String,
}

/// `extensions/remove`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShelfRemove {
    pub id: String,
    /// The user's yes to what goes away with it: the folder of its agent program. Without it the hub refuses while
    /// that folder holds something.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub confirmed: bool,
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "extensions/shelf", ExtensionsShelf(Empty) -> Shelf,
            size: Small,
            classes: [User, Agent], writes: false, program: Free,
            doc: "every extension of the signed list and every installed one, with its state; reads the disk, never the network",
        ),
        method!(
            "extensions/refresh", ExtensionsRefresh(Empty) -> Shelf,
            size: Small,
            classes: [User], writes: true, program: Asks,
            doc: "get the newest signed list from the network and take it if its signature and its number are good",
        ),
        method!(
            "extensions/missing", ExtensionsMissing(ProjectParams) -> Missing,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the languages of this project that are not installed, with their files and sizes: the one question of a project",
        ),
        method!(
            "extensions/install", ExtensionsInstall(ShelfInstall) -> Shelf,
            size: Small,
            classes: [User], writes: true, program: Never at "the extensions view",
            doc: "the user's yes: fetch, check and install these extensions and the ticked servers; answers at once",
        ),
        method!(
            "extensions/update", ExtensionsUpdate(ShelfUpdate) -> Shelf,
            size: Small,
            classes: [User], writes: true, program: Never at "the extensions view",
            doc: "install the newer version, after the yes for its card when it reaches more; the old one runs until the new one is in place",
        ),
        method!(
            "extensions/inspect", ExtensionsInspect(ShelfInspect) -> Card,
            size: Small,
            classes: [User], writes: false, program: Never at "the extensions view",
            doc: "read an extension at one commit and say what it is and what it reaches; nothing is installed or run",
        ),
        method!(
            "extensions/add", ExtensionsAdd(ShelfAdd) -> Shelf,
            size: Small,
            classes: [User], writes: true, program: Never at "the extensions view",
            doc: "the user's yes for an extension that is not in our list: install the files of the card",
        ),
        method!(
            "extensions/page", ExtensionsPage(ShelfId) -> ShelfPage,
            size: Small,
            classes: [User, Agent], writes: false, program: Free,
            doc: "one extension's row, the card of the installed version and its versions; reads the disk, never the network",
        ),
        method!(
            "extensions/back", ExtensionsBack(ShelfId) -> Shelf,
            size: Small,
            classes: [User], writes: true, program: Never at "the extensions view",
            doc: "go back to the version before the installed one, unless the list withdrew it",
        ),
        method!(
            "extensions/remove", ExtensionsRemove(ShelfRemove) -> Shelf,
            size: Small,
            classes: [User], writes: true, program: Never at "the extensions view",
            doc: "remove an extension; its files are text again with no restart",
        ),
        method!(
            "extensions/stop", ExtensionsStop(Empty) -> Shelf,
            size: Small,
            classes: [User], writes: true, program: Asks,
            doc: "stop the downloads under way; what is ready stays",
        ),
    ]
}

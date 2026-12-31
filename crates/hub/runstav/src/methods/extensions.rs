//! The Extensions view's methods (docs/develop/hub.md, "Extensions"): search and read the catalog of packages, the
//! lock and the modules as one list of rows.  None writes; the install itself is `drgnx sync`
//! run as a job, never a method.
//!
//! `extensions/search` and `extensions/details` are open to agents (a catalog is public data); `extensions/rows` and
//! `extensions/modules` are the editor's: the module table is the editor's own state, and no agent may set it.

use super::{Empty, invalid, method};
use crate::registry::Method;
use crate::types::Cursor;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The most rows one `extensions/search` answers.
pub const LIMIT_MAX: u32 = 500;
/// The rows it answers when `limit` is not given.
pub const LIMIT_DEFAULT: u32 = 200;
/// The longest query, in characters.
pub const QUERY_MAX: usize = 200;

/// What a row is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Package,
    Plugin,
    Module,
    /// A language pack (`pack:NAME`): a language's grammar, mode, server, formatter and debug adapter in one.
    Pack,
}

/// Where a row stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    /// In an archive, not installed.
    Available,
    Installed,
    /// Installed, and the update plan takes a newer version. Kept for the extensions system.
    Update,
    /// Installed only because another installed package needs it. Kept for the extensions system.
    Dependency,
    /// A newer version exists that the update plan does not take (a pin or a dependant's bound). Kept for the
    /// extensions system.
    Held,
    /// Named by a module and not installed.
    Missing,
    On,
    Off,
    /// A module waiting for a package.
    NeedsPackage,
    /// A module the editor reported failed.  A failed job is the editor's overlay, never a hub state.
    Failed,
    /// A plugin installed and never approved.
    Unapproved,
    /// A plugin whose files are not the ones the user approved.
    Changed,
    /// A plugin the user switched off in the hub.
    Disabled,
    /// A plugin whose manifest does not read.
    Broken,
    BuiltIn,
}

/// How far the user can trust where a row comes from (the trust words of the details page).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Signed {
    /// The package's signature was checked. Kept for the extensions system.
    Signed,
    /// From an archive that signs, with no verified lock entry: the sync checks its signature before it installs.
    SigningArchive,
    UnsignedArchive,
    /// A directory archive.
    Local,
    /// A package from a repository. Kept for the extensions system.
    GitCommit,
    HashApproved,
    None,
}

/// Why a package is wanted or installed.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[schemars(transform = crate::cap::lists_256)]
pub enum Why {
    /// A module names it.
    Module(String),
    /// The user asked for it (`wanted = true` in the lock's row of a pack).
    You,
    /// The user's package list names it. Kept for the extensions system.
    PackagesEld,
    /// A `use-package :ensure` recorded it. Kept for the extensions system.
    Ensure,
    /// Installed packages that require it. Kept for the extensions system.
    NeededBy(Vec<String>),
    /// Installed with no hash: by hand or seeded. Kept for the extensions system.
    ByHand,
}

/// One line of the list.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Row {
    /// `pkg:NAME`, `module:NAME`, `plugin:NAME`.
    pub id: String,
    pub kind: Kind,
    pub name: String,
    pub summary: String,
    pub state: State,
    /// The archive (`gnu`, `melpa`, …), `git` or `module`.
    pub source: String,
    pub signed: Signed,
    /// What is installed (a module has none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The version the update would install, when one is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downloads: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub why: Vec<Why>,
    /// What a language pack gives (`grammar`, `mode`, `server`, `format`, `search`, `debug`): the layer chips.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layers: Vec<String>,
}

/// What a search keeps; every field off or absent keeps everything.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct Filters {
    #[serde(default)]
    pub installed: bool,
    #[serde(default)]
    pub updates: bool,
    /// Modules that are on.
    #[serde(default)]
    pub enabled: bool,
    /// Modules that are off.
    #[serde(default)]
    pub disabled: bool,
    /// The packages drgnx itself provides and activates (the modules' `:packages`, rows `bundled:NAME`).
    #[serde(default)]
    pub bundled: bool,
    #[serde(default)]
    pub plugins: bool,
    /// Language packs (`@packs`).
    #[serde(default)]
    pub packs: bool,
    /// Packages from an archive that does not sign.
    #[serde(default)]
    pub unsigned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<Kind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyword: Option<String>,
    /// Only these rows (`@failed`, `@restart`, `@this-project` and `@recommended` arrive this way: the editor knows
    /// them).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ids: Option<Vec<String>>,
    /// Only the rows of the Recommended set this connection sent with `extensions/recommended`, at this version (the
    /// set stays in the hub, so an ask carries no ids); a version the hub does not hold is an error at
    /// `filters/recommended`, and the editor sends its set again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended: Option<u64>,
}

/// How the rows are ordered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Sort {
    /// The query's rank, then installed first, then downloads, then name (the default).
    Relevance,
    Name,
    Downloads,
    /// Newest version first (an archive's version strings carry the date).
    Updated,
    Installed,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct SearchParams {
    /// Words; a row matches when every word is a prefix of a word of its name, or inside its name, keywords or
    /// summary.  Empty keeps all rows.
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub filters: Filters,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<Sort>,
    /// 1 to 500; default 200.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `next` of the page before; the same `query`, `filters` and `sort` must come with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchResult {
    pub rows: Vec<Row>,
    /// Every row that matched, before `limit`.
    pub total: u32,
    /// The `cursor` of the next page; missing at the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
    /// How many rows follow this page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct DetailsParams {
    pub id: String,
}

/// A requirement.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Requirement {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct DetailsResult {
    pub row: Row,
    pub requires: Vec<Requirement>,
    /// Installed packages that require it. Kept for the extensions system (empty now: no package is installed
    /// through the lock).
    pub required_by: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maintainer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub keywords: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revdesc: Option<String>,
    /// The readme the refresh job cached, as text (at most 256 KiB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readme: Option<String>,
    /// What the hub could not read, in its own words (a catalog or lock it refused and kept the last good one of).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct RowsParams {
    pub ids: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RowsResult {
    /// In the ids' order; an unknown id is left out.
    pub rows: Vec<Row>,
}

/// A module's state as the editor knows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ModuleState {
    On,
    Off,
    NeedsPackage,
    Failed,
}

/// One module of the editor's table.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ModuleEntry {
    pub name: String,
    #[serde(default)]
    pub doc: String,
    /// The packages it names.
    #[serde(default)]
    pub packages: Vec<String>,
    #[serde(default)]
    pub flags: Vec<String>,
    /// `[name, summary]` pairs: a package's one-line description as the editor knows it (`package-desc-summary`).
    #[serde(default)]
    pub summaries: Vec<Vec<String>>,
    pub state: ModuleState,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ModulesParams {
    pub modules: Vec<ModuleEntry>,
}

/// The most ids one Recommended set holds.
pub const RECOMMENDED_MAX: usize = 20_000;

/// The editor's Recommended set: the ids, and the version a search names it by (`Filters::recommended`).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RecommendedParams {
    pub ids: Vec<String>,
    pub version: u64,
}

/// The most rows one section of `extensions/list` holds (the list's pages, all loaded).
pub const LIST_LIMIT_MAX: u32 = 20_000;
/// The most sections one `extensions/list` names.
pub const SECTIONS_MAX: usize = 8;
/// The most generations one `extensions/list` carries.
pub const GENERATIONS_MAX: usize = 256;

/// One section of the list: a search, its header's title.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ListSection {
    /// The section's name (`installed`, `updates`, `search`, …): its header row is `section:NAME`.
    pub name: String,
    pub title: String,
    /// Its search; `limit` may be up to 20000 here (every page the list loaded).
    pub search: SearchParams,
    /// Leave out the rows whose state is `update` (Installed: they wait in Updates).
    #[serde(default)]
    pub minus_updates: bool,
    /// Show the header and its count only (a section the user has not opened).
    #[serde(default)]
    pub collapsed: bool,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ListParams {
    pub view: String,
    /// In order; a row an earlier section holds is not shown again, and a section left with none has no header.
    pub sections: Vec<ListSection>,
    /// One line per row (no summary line).
    #[serde(default)]
    pub dense: bool,
    /// Each kind's glyph (`package`, `plugin`, `module`).
    #[serde(default)]
    pub glyphs: Vec<Glyph>,
    /// The ids that wait for a restart (the editor knows them).
    #[serde(default)]
    pub restart: Vec<String>,
    /// The package generations, newest first (the editor reads them from disk): a Generations section ends the list.
    #[serde(default)]
    pub generations: Vec<Generation>,
}

/// One package generation as the Generations section shows it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct Generation {
    pub n: u32,
    #[serde(default)]
    pub time: String,
    #[serde(default)]
    pub note: Option<String>,
    /// What differs from the generation before it ("magit 4.1 → 4.2", "+name", "-name").
    #[serde(default)]
    pub differs: Vec<String>,
    /// A running session still uses it.
    #[serde(default)]
    pub in_use: bool,
    /// The packages the next start uses.
    #[serde(default)]
    pub current: bool,
    /// Its size on disk, as the editor writes it ("2.1M").
    #[serde(default)]
    pub size: Option<String>,
    /// A note the newest generation carries (this file system copies the packages twice per change).
    #[serde(default)]
    pub copies: Option<String>,
}

/// A kind's glyph in a graphical and in a terminal class.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct Glyph {
    /// `package`, `plugin` or `module`.
    pub kind: String,
    pub gui: String,
    pub tty: String,
}

/// What one section matched and how many of its rows the list holds.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListTotal {
    pub name: String,
    pub total: u32,
    pub loaded: u32,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListResult {
    pub sections: Vec<ListTotal>,
}

pub(crate) fn methods() -> Vec<Method> {
    vec![
        method!(
            "extensions/search", ExtensionsSearch(SearchParams) -> SearchResult,
            size: Paged { default: LIMIT_DEFAULT, max: LIMIT_MAX },
            classes: [User, Agent], writes: false, program: Free,
            doc: "rows of the extensions catalog (packages, modules) matching words, filters and an order, a page at a time (limit, cursor; next and remaining in the answer); reads the refresh job's catalog, the lock and the modules, never the network",
            check: |p| {
                if p.query.chars().count() > QUERY_MAX {
                    return Err(invalid("query", "the query is too long"));
                }
                if p.limit.is_some_and(|l| l == 0 || l > LIMIT_MAX) {
                    return Err(invalid("limit", "limit is 1 to 500"));
                }
                Ok(())
            },
        ),
        method!(
            "extensions/details", ExtensionsDetails(DetailsParams) -> DetailsResult,
            size: Small,
            classes: [User, Agent], writes: false, program: Free,
            doc: "one row with its requirements, who needs it, where it comes from and its cached readme",
        ),
        method!(
            "extensions/modules", ExtensionsModules(ModulesParams) -> Empty,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the editor's module table (name, doc, packages, flags, state), held in memory so the list can show modules; replaces the last table",
        ),
        method!(
            "extensions/recommended", ExtensionsRecommended(RecommendedParams) -> Empty,
            size: Small,
            classes: [User], writes: false, program: Free,
            doc: "the editor's Recommended set (ids) at a version, held in memory for this connection and replaced by each call; a search names it by its version (`filters.recommended`) instead of sending the ids",
            check: |p| {
                if p.ids.len() > RECOMMENDED_MAX {
                    return Err(invalid("ids", "at most 20000 ids"));
                }
                Ok(())
            },
        ),
    ]
}

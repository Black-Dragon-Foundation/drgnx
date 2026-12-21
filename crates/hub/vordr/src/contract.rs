//! The install contract (update design, rule 1: "a release builds the next release"): the stage that builds an install
//! uses only the pack features that the previous release's runner and hub know. [`schema`] is what this reader knows (its
//! format, the keys of each table, the row parsers, the built-in presets, the placeholders); `ratatoskr jobs pack schema`
//! prints it. A project keeps the previous release's schema as a file, and [`install_contract`] names each feature that
//! the install stage, or a stage, artifact, toolchain or cache it reaches, uses and that file does not hold. Pure: it
//! reads text, never a file.

use serde::{Deserialize, Serialize};

/// What one release's pack reader knows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackSchema {
    /// The newest format (`jobs = N`) it reads.
    pub version: i64,
    /// The keys of the pack's top level.
    pub top: Vec<String>,
    /// The keys of a `[[stage]]` (and of `[defaults]`).
    pub stage: Vec<String>,
    /// The keys of an `[[artifact]]`.
    pub artifact: Vec<String>,
    /// The keys of a `[toolchains.NAME]`.
    pub toolchain: Vec<String>,
    /// The keys of a `[caches.NAME]`.
    pub cache: Vec<String>,
    /// The row parsers (`parser = "NAME"` or `"NAME:…"`).
    pub parsers: Vec<String>,
    /// The built-in presets (`preset = "NAME"`).
    pub presets: Vec<String>,
    /// The placeholder words (`{NAME}`, `{NAME:…}`).
    pub placeholders: Vec<String>,
}

/// What this reader knows.
pub fn schema() -> PackSchema {
    PackSchema::default()
}

/// The features that the stage STAGE of the pack TEXT, and everything it reaches (the stages it needs, the artifacts it
/// uses and theirs, their toolchains and caches, `[defaults]`), use and that PRIOR does not know: one text for each, empty
/// when the stage keeps to PRIOR.
pub fn install_contract(_text: &str, _stage: &str, _prior: &PackSchema) -> Vec<String> {
    vec!["not built".into()]
}

#[cfg(test)]
mod tests;

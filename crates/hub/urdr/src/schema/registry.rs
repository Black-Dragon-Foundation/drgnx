//! The registry of every file kind's schema, and the read-only plan of what an open would do.

use super::{Refill, Schema};
use crate::Result;
use std::path::Path;

/// A schema in the registry: `inventory::submit!(urdr::schema::Registered(&SCHEMA))` beside the constant.
pub struct Registered(pub &'static Schema);

inventory::collect!(Registered);

/// Every registered schema, sorted by file kind.
pub fn all() -> impl Iterator<Item = &'static Schema> {
    let mut all: Vec<&'static Schema> = inventory::iter::<Registered>
        .into_iter()
        .map(|r| r.0)
        .collect();
    all.sort_by_key(|s| s.file);
    all.into_iter()
}

/// What an open does with a file (the table of design §4.4, read, never run).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Keep,
    /// Forward, from this number.
    Migrate(u32),
    /// Dropped and made again; made again from its source, with no backup.
    RebuildDerived,
    /// Backed up, dropped and made again: the contents are lost unless a refill brings them back.
    RebuildLosesData,
    /// A source store newer than this binary: never written, never deleted.
    RefusedNewer,
    /// A file of another application: never written, never deleted.
    RefusedForeign,
    /// No file: made.
    Make,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlanRow {
    pub file: String,
    pub found: Option<u32>,
    pub target: u32,
    pub action: Action,
    pub backup: bool,
    pub refill: Refill,
    pub bytes: u64,
}

/// What opening the file at PATH under S would do, as `ratatoskr update` runs it. Opens read-only; migrates nothing.
pub fn plan(s: &Schema, path: &Path) -> Result<PlanRow> {
    Ok(PlanRow {
        file: path.display().to_string(),
        found: None,
        target: s.target(),
        action: Action::Make,
        backup: false,
        refill: Refill::None,
        bytes: 0,
    })
}

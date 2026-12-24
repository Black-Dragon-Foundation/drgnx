//! `change rename`: one definition and every use of it, as changes of the overlay.

use std::collections::BTreeMap;

use hefill::apply::Change;
use hefill::ledger::Sent;
use hrafn::chunk::ParserSet;
use hrafn::resolve::{DefRef, ResolveView, Site};
use serde_json::Value;

use super::replace::Place;

/// One rename: the place of the definition, the new name, and what the agent says of the ambiguous uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rename {
    pub def: Place,
    pub to: String,
    /// Ambiguous uses that are uses.
    pub include: Vec<Place>,
    /// Ambiguous uses that are not.
    pub skip: Vec<Place>,
}

/// The definition that the rename is about, and its uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub def: DefRef,
    /// The line and column (from 1) of the name in the definition.
    pub line: u32,
    pub col: u32,
    pub sites: Vec<Site>,
}

/// What a rename did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Renamed {
    pub from: String,
    pub to: String,
    /// The changes of each file.
    pub files: BTreeMap<String, usize>,
}

impl Renamed {
    /// The answer that the agent reads: counts and paths, no text.
    pub fn text(&self) -> String {
        String::new()
    }
}

/// The rename that ARGS ask for: `def`, `to`, and `include` and `skip`.
pub fn from_args(_args: &Value) -> villa::Result<Rename> {
    Err(villa::Error::invalid("rename"))
}

/// The definition that RENAME names in VIEW, and its uses; SEEN is what the session was sent by its reads.
pub(super) fn find(
    _b: &saman::Blocking,
    _set: &ParserSet,
    _view: &impl ResolveView,
    _rename: &Rename,
    _seen: &[Sent],
) -> villa::Result<Found> {
    Err(villa::Error::invalid("rename"))
}

/// The changes that make RENAME over TEXTS, the files of the sites of FOUND.
pub(super) fn plan(
    _texts: &BTreeMap<String, String>,
    _found: &Found,
    _rename: &Rename,
) -> villa::Result<(Vec<Change>, Renamed)> {
    Ok((Vec::new(), Renamed::default()))
}

#[cfg(test)]
mod tests;

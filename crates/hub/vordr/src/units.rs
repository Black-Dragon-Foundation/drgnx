//! Unit readers: a tool's own listing of its units (packages, workspaces, modules) as [`Unit`]s. Each reader is a named
//! plugin of a preset's `[units]` (`reader = NAME`); the `lines` reader is the general one, so a tool that can print
//! `NAME DIR DEP…` needs no reader of its own. Pure: they read text.

pub mod cargo_metadata;
pub mod lines;
pub mod npm_workspaces;

/// The readers a preset's `[units]` may name: one per plugin file above.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reader {
    Lines,
    CargoMetadata,
    NpmWorkspaces,
}

impl Reader {
    /// The names a preset file spells, in the order of the variants.
    pub const NAMES: [&str; 3] = ["lines", "cargo-metadata", "npm-workspaces"];

    pub fn parse(s: &str) -> Option<Reader> {
        match s {
            "lines" => Some(Reader::Lines),
            "cargo-metadata" => Some(Reader::CargoMetadata),
            "npm-workspaces" => Some(Reader::NpmWorkspaces),
            _ => None,
        }
    }
}

/// A unit of a project: its name, its directory (relative to the project root) and the names of the units it depends on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unit {
    pub name: String,
    pub dir: String,
    pub deps: Vec<String>,
}

//! Unit readers: a tool's listing of its units (packages, workspaces, modules) as [`Unit`]s. The runner reads one
//! general format, `lines` (`NAME DIR DEP…`, one unit a line); a tool whose own listing is another shape gets a command
//! in its preset that prints `lines` (`[units] command`), so no reader names a tool. Pure: they read text.

pub mod lines;

/// The readers a preset's `[units]` may name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reader {
    Lines,
}

impl Reader {
    /// The names a preset file spells, in the order of the variants.
    pub const NAMES: [&str; 1] = ["lines"];

    pub fn parse(s: &str) -> Option<Reader> {
        match s {
            "lines" => Some(Reader::Lines),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Reader::Lines => "lines",
        }
    }

    /// Why the reader S is refused: the removed tool-named readers say what replaces them.
    pub fn refusal(s: &str) -> String {
        if matches!(s, "cargo-metadata" | "npm-workspaces") {
            format!(
                "the unit reader `{s}` is gone: the preset's `[units] command` prints one unit a line, `NAME DIR DEP…`, and \
                 `reader = \"lines\"` reads it"
            )
        } else {
            format!("`reader` is one of {}", Self::NAMES.join(", "))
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

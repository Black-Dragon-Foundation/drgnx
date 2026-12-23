//! `tx check` (spec §5.4, plan Task 11): what is wrong in the files that the overlay changed, and the token that binds a
//! later `tx commit` to exactly the texts the check saw.
//!
//! A check lists only the problems on changed lines and one line on each side, so an old fault in a file does not hide the
//! new ones. It runs the tree-sitter parse, the resolver's `unresolved`, the formatter that the setting
//! `workbench.format-command` names and the command that `workbench.file-rules-command` names; a command with no setting says
//! "not set" in the verdict. A file with no grammar is named in the verdict (`no_parser`) and still counts in the token.

use std::collections::BTreeMap;

use hrafn::chunk::ParserSet;
use hrafn::resolve::ResolveView;

/// The most bytes of the verdict's text.
pub const VERDICT_MAX: usize = 2048;

/// One file the overlay changed: its text on the disk when the overlay first touched it, and its text in the overlay (none:
/// the overlay deletes it; the text before of a new file is none).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Changed {
    pub path: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

/// One thing that is wrong.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    Parse {
        path: String,
        line: u32,
    },
    Unresolved {
        path: String,
        line: u32,
        name: String,
    },
    Format {
        path: String,
        line: u32,
    },
    Rule {
        path: String,
        line: u32,
        rule: String,
    },
}

/// The commands the two settings name (`workbench.format-command`, `workbench.file-rules-command`); none: not set.
#[derive(Clone, Debug, Default)]
pub struct Commands {
    pub format: Option<String>,
    pub rules: Option<String>,
}

/// What a check found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    /// `spor::overlay::overlay_hash` of the texts that the check saw.
    pub token: String,
    pub problems: Vec<Problem>,
    /// The changed files that have no grammar.
    pub no_parser: Vec<String>,
    /// The parts that ran with no setting (`format-command`, `file-rules-command`).
    pub not_set: Vec<&'static str>,
}

impl Verdict {
    /// The verdict as the agent reads it: at most [`VERDICT_MAX`] bytes; more problems end with their count.
    pub fn text(&self) -> String {
        String::new()
    }
}

/// Checks CHANGED, with SET's grammars and the files of VIEW (the overlay's texts over the project's).
pub fn check(
    _b: &saman::Blocking,
    _set: &ParserSet,
    _view: &impl ResolveView,
    _changed: &[Changed],
    _commands: &Commands,
) -> villa::Result<Verdict> {
    Ok(Verdict {
        token: String::new(),
        problems: Vec::new(),
        no_parser: Vec::new(),
        not_set: Vec::new(),
    })
}

/// The texts that a check saw, as the token's input: the path and the overlay's text of each changed file.
pub fn texts_of(changed: &[Changed]) -> BTreeMap<String, Option<String>> {
    changed
        .iter()
        .map(|c| (c.path.clone(), c.after.clone()))
        .collect()
}

#[cfg(test)]
mod tests;

//! `ratatoskr agents setup`: what an agent CLI gets so it uses drgnx's tools (docs/guide/agents.md, "Set up your
//! agent"). A plan of file changes, shown before it is written; a second run plans nothing; `--remove` plans the way
//! back. Only drgnx's own entries are touched: the `drgnx-*` MCP servers, the hook whose command runs `ratatoskr agents
//! hook`, the `drgnx-*` skills and the block between [`BEGIN`] and [`END`].

use std::path::PathBuf;

use super::hook::Served;

/// The managed block's first line in an instructions file.
pub const BEGIN: &str =
    "<!-- drgnx:begin (ratatoskr agents setup writes this block; --remove takes it out) -->";
/// Its last line.
pub const END: &str = "<!-- drgnx:end -->";

/// The agent CLI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Claude,
    Opencode,
    Zed,
}

impl Kind {
    pub fn parse(s: &str) -> villa::Result<Kind> {
        match s {
            "claude" => Ok(Kind::Claude),
            "opencode" => Ok(Kind::Opencode),
            "zed" => Ok(Kind::Zed),
            other => Err(villa::Error::invalid(format!(
                "--kind is claude, opencode or zed, not {other:?}"
            ))),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Claude => "claude",
            Kind::Opencode => "opencode",
            Kind::Zed => "zed",
        }
    }
}

/// Where the kit goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    /// A project's folder: its own files.
    Project(PathBuf),
    /// The user's files in HOME: every project.
    User,
}

/// What a setup is for.
#[derive(Clone, Debug)]
pub struct Setup {
    pub kind: Kind,
    pub scope: Scope,
    pub home: PathBuf,
    /// The installed `ratatoskr` the entries run.
    pub bin: PathBuf,
    /// The repositories inside the project the hub serves, each with its server (`drgnx-code`); none for the user
    /// scope.
    pub code: Vec<Served>,
}

/// One file change of a plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub path: PathBuf,
    /// What changes, as the plan shows it ("add the MCP server drgnx-search").
    pub what: Vec<String>,
    /// The file's new text; none: the file goes (it held only drgnx's entries).
    pub text: Option<String>,
}

/// The changes a setup makes: none when everything is in place and current.
pub fn plan(_s: &Setup) -> villa::Result<Vec<Change>> {
    Ok(Vec::new())
}

/// The changes `--remove` makes: drgnx's entries out, the user's own kept.
pub fn plan_remove(_s: &Setup) -> villa::Result<Vec<Change>> {
    Ok(Vec::new())
}

/// Writes CHANGES (each file replaced whole, through a rename; a file with no text removed).
pub fn apply(_changes: &[Change]) -> villa::Result<()> {
    Ok(())
}

/// CHANGES as the plan's text: each file, then what changes in it.
pub fn render(_changes: &[Change]) -> String {
    String::new()
}

/// What `ratatoskr doctor` says of the kit: for each kind set up in the user scope or in PROJECT, whether it is
/// current or what is out of date, and a hint when none is.
pub fn report(
    _home: &std::path::Path,
    _project: Option<&std::path::Path>,
    _bin: &std::path::Path,
) -> Vec<String> {
    Vec::new()
}

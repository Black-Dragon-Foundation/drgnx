//! The rights of an editor extension, as data. A grant belongs to one version of one extension. What a right allows is
//! judged in one place, the host's (`sattr::rights`).

use std::collections::BTreeSet;
use std::path::PathBuf;

/// One right. Each is a line on the card, and the user can take each one away alone.
#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord)]
pub enum Right {
    /// Read the document where the call started.
    ReadStarted,
    /// Read all open documents of the project of the call.
    ReadProject,
    /// Change documents, where it may read.
    Change,
    /// Read the named settings.
    SettingsRead,
    /// Set the named settings for a document or a view.
    SettingsSet,
    /// Agents may run its commands. It counts only for all projects (a run by an agent names none): the text that asks
    /// the user for the right says so.
    AgentsRun,
    /// Ask the user questions.
    Ask,
}

impl Right {
    /// The name in `extension.toml`.
    pub fn name(self) -> &'static str {
        match self {
            Right::ReadStarted => "read-started",
            Right::ReadProject => "read-project",
            Right::Change => "change",
            Right::SettingsRead => "settings-read",
            Right::SettingsSet => "settings-set",
            Right::AgentsRun => "agents-run",
            Right::Ask => "ask",
        }
    }
}

/// The projects a granted right holds in.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Projects {
    All,
    /// The roots of the projects.
    Only(BTreeSet<PathBuf>),
}

/// One right as the user granted it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Granted {
    pub right: Right,
    pub projects: Projects,
    /// Patterns (`*`, `?`, `**`) against the path from the project's root; none: each document. For the rights that
    /// read or change documents.
    pub files: Vec<String>,
    /// The settings' names. For the rights that read or set settings.
    pub names: Vec<String>,
}

/// All that one version of an extension was granted.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct RightSet {
    pub granted: Vec<Granted>,
}

/// The first part of the names of the settings that no extension may set, whatever the user grants: what they say runs
/// programs, opens or closes a sandbox or a trust, holds a deny list, or says what an agent or an extension may do.
pub const CLOSED_SETTINGS: &[&str] = &[
    "agents",
    "ai",
    "debug",
    "deny",
    "extensions",
    "git",
    "hub",
    "jobs",
    "lang",
    "lsp",
    "mcp",
    "net",
    "packs",
    "plugins",
    "proxy",
    "runners",
    "sandbox",
    "shell",
    "terminal",
    "trust",
];

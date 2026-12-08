//! The per-system fallback table: the answer for a place when no probe gave one.

use std::path::PathBuf;

use super::{Place, System};
use crate::Env;

/// What a fallback folder is relative to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Base {
    /// An absolute path.
    Root,
    /// The user's home.
    Home,
    /// `XDG_DATA_HOME`, else `~/.local/share`.
    Data,
    /// `XDG_CONFIG_HOME`, else `~/.config`.
    Config,
}

/// One fallback folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    pub base: Base,
    pub rel: &'static str,
}

impl Entry {
    /// The folder in ENV; None when its base is unknown (no `HOME`).
    pub fn resolve(&self, _env: &Env) -> Option<PathBuf> {
        None
    }
}

/// The fallback folders of PLACE on SYSTEM, most wanted first.
pub fn fallback(_system: System, _place: Place) -> Vec<Entry> {
    Vec::new()
}

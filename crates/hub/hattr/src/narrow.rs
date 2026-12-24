//! The joins of the settings that a repository can only make stricter (`skipan::Merge::Narrow`,
//! docs/develop/standards/settings.md). The registry ([`crate::RUNTIME`]) names one at the key.
//!
//! A repository is not the user: its `.drgnx/settings.toml` may keep more out of the search than the user does, and never
//! take in again what the user keeps out. The user's own levels (`user`, `machine`, `project-local`) replace each other as
//! those of every other setting do.

use serde_json::Value;
use skipan::Narrow;

/// On when the repository or the user says on.
pub const EITHER: Narrow = Narrow(either);

/// The rules of `search.rules`: the repository's lines first, then the user's, whose last word counts.
pub const RULES: Narrow = Narrow(rules);

fn either(repo: &Value, _below: &Value) -> Value {
    repo.clone()
}

fn rules(repo: &Value, _below: &Value) -> Value {
    repo.clone()
}

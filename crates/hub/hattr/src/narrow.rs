//! The joins of the settings that a repository can only make stricter (`skipan::Merge::Narrow`,
//! docs/develop/standards/settings.md). The registry ([`crate::RUNTIME`]) names one at the key.
//!
//! A repository is not the user: its `.drgnx/settings.toml` may keep more out of the search than the user does, and never
//! take in again what the user keeps out. The user's own levels (`user`, `machine`, `project-local`) replace each other as
//! those of every other setting do.

use serde_json::{Value, json};
use skipan::Narrow;

/// On when the repository or the user says on.
pub const EITHER: Narrow = Narrow(either);

/// The rules of `search.rules`: the repository's lines first, then the user's, whose last word counts.
pub const RULES: Narrow = Narrow(rules);

fn either(repo: &Value, below: &Value) -> Value {
    json!([repo, below].contains(&&Value::Bool(true)))
}

fn rules(repo: &Value, below: &Value) -> Value {
    let lines = |of: &Value, list: &str| of[list].as_array().cloned().unwrap_or_default();
    let joined = |list: &str| [lines(repo, list), lines(below, list)].concat();
    // a list of what is searched leaves out all else, so a line that the repository adds to the user's would show more
    let own = lines(below, "include");
    let include = if own.iter().any(names_files) {
        own
    } else {
        joined("include")
    };
    json!({
        "include": include,
        "ignore": joined("ignore"),
        "no-embed": joined("no-embed"),
    })
}

/// Whether LINE of a list names files, and does not only take some out of it or say nothing.
fn names_files(line: &Value) -> bool {
    let line = line.as_str().unwrap_or_default().trim();
    !line.is_empty() && !line.starts_with(['!', '#'])
}

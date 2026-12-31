//! What a command of an agent is, and what may answer its question (docs/develop/coordination.md, "Rules of a
//! project"): the one strict reader ([`read`]), the list of the commands that always ask ([`always_asks`]), the table
//! of the plain flags, the check of a path, and the rules that the user can give ([`Rule`]). No other code searches
//! the text of a command.

mod asks;
mod path;
mod read;
mod rule;
mod stored;
mod table;
#[cfg(test)]
mod tests;

pub use asks::always_asks;
pub use path::{Place, starts_programs};
pub use read::{PLAIN_VARIABLES, Part, Reading, Word, read};
pub use rule::{Form, Judged, NoRule, Rule, judge};
pub use stored::{Behind, Checkout, Reach, Stored, checkout, top_of};
pub use table::Kind;

use table::Looked;

/// What a command is to the matrix, weakest first: the strictest part of a command decides.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Row {
    Read,
    Run,
    Commit,
    Push { main: bool },
}

/// Whether COMMAND only reads: each of its parts is a read of the table with plain flags, and git only when GIT_OK
/// (the session's folder is one the user trusted, [`crate::trust`]): git runs what the repository's own settings name.
pub fn is_plain_read(command: &str, git_ok: bool) -> bool {
    read(command).is_some_and(|reading| {
        reading.cd.is_none()
            && !reading.parts.is_empty()
            && reading.parts.iter().all(|part| {
                matches!(table::look(&part.texts()), Looked::Is(call)
                    if !call.entry.runs && (git_ok || !call.entry.git))
            })
    })
}

/// Programs that run a text that the reader does not read.
const RUNS_TEXT: [&str; 22] = [
    "sh", "bash", "zsh", "dash", "fish", "ksh", "nu", "pwsh", "eval", "xargs", "parallel", "env",
    "python", "python3", "node", "perl", "ruby", "deno", "su", "sudo", "ssh", "flock",
];

/// Git's options in front of the subcommand whose value is the next word.
const GIT_VALUES: [&str; 6] = [
    "-C",
    "-c",
    "--git-dir",
    "--work-tree",
    "--namespace",
    "--config-env",
];

/// Git's subcommand in WORDS, which are what follows `git`.
fn subcommand(words: &[String]) -> Option<&str> {
    let mut words = words.iter().map(String::as_str);
    loop {
        let word = words.next()?;
        if GIT_VALUES.contains(&word) {
            words.next();
        } else if !word.starts_with('-') {
            return Some(word);
        }
    }
}

/// The row of a text that is not read: the strictest one that it can hold.
fn held(text: &str, main: bool) -> Row {
    let plain: String = text
        .chars()
        .filter(|c| !matches!(c, '\'' | '"' | '\\'))
        .collect();
    let words: Vec<&str> = plain
        .split(|c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | ')' | '`'))
        .collect();
    let git = words.iter().any(|w| w.contains("git"));
    if git && words.contains(&"push") {
        Row::Push { main }
    } else if git && words.contains(&"commit") {
        Row::Commit
    } else {
        Row::Run
    }
}

/// The row of COMMAND: each spelling of a push and of a commit is one, and a read is only what [`is_plain_read`] says.
pub fn row(command: &str, git_ok: bool) -> Row {
    let main = command.contains("main") || command.contains("master");
    let Some(reading) = read(command) else {
        return held(command, main);
    };
    let strictest = reading
        .parts
        .iter()
        .map(|part| {
            let words = part.texts();
            let name = |w: &str| w.rsplit('/').next().unwrap_or(w).to_owned();
            if RUNS_TEXT.contains(&name(part.program()).as_str()) {
                return held(&words.join(" "), main);
            }
            words
                .iter()
                .enumerate()
                .filter(|(_, w)| name(w) == "git")
                .filter_map(|(at, _)| match subcommand(&words[at + 1..]) {
                    Some("push") => Some(Row::Push { main }),
                    Some("commit") => Some(Row::Commit),
                    _ => None,
                })
                .max()
                .unwrap_or(Row::Run)
        })
        .max();
    match strictest {
        Some(row) if row > Row::Run => row,
        _ if is_plain_read(command, git_ok) => Row::Read,
        _ => Row::Run,
    }
}

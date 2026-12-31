//! What the first argument of `drgnx` asks for: a command of this program, its usage or version, or the editor.
//! `COMMANDS` holds every first word that `cli::parse` takes; any other first word is a path for the editor.
//!
//! test-pattern: example (each row of the table of the arguments, and the list against `cli::parse` and `USAGE`)

use std::ffi::OsStr;

/// Where the program goes, from its first argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// A command word: `cli::parse` reads the line.
    Command,
    /// `--help`, `-h`: the usage.
    Help,
    /// `--version`: the version.
    Version,
    /// No argument, a path or another option: the editor, with the same arguments.
    Editor,
}

/// Every first word that `cli::parse` takes.
pub const COMMANDS: &[&str] = &[
    "serve",
    "ensure",
    "stop",
    "status",
    "doctor",
    "eval",
    "restart",
    "debug",
    "version",
    "update",
    "transcripts",
    "methods",
    "sandbox-inner",
    "relay",
    "browser-host",
    "sandbox",
    "mcp-bridge",
    "graph",
    "outside",
    "change",
    "tx",
    "agents",
    "setups",
    "settings",
    "trust",
    "card",
    "message",
    "task",
    "plan",
    "records",
    "queue",
    "lane",
    "flake",
    "decision",
    "memory",
    "browser",
    "job",
    "jobs",
    "machines",
    "runner",
    "packs",
    "servers",
    "plugins",
    "services",
    "search",
    "embed",
    #[cfg(feature = "test-hooks")]
    "debug-mock",
    #[cfg(feature = "test-hooks")]
    "debug-lsp-mock",
    "embed-worker",
    "hrafn-parse",
    "agy-guard",
    "private-view",
    "service",
    "recording",
    "store",
];

/// The route of the first argument FIRST.
pub fn route(first: Option<&OsStr>) -> Route {
    match first.and_then(OsStr::to_str) {
        Some("--help" | "-h") => Route::Help,
        Some("--version") => Route::Version,
        Some(word) if COMMANDS.contains(&word) => Route::Command,
        _ => Route::Editor,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli;

    fn of(first: &str) -> Route {
        route(Some(OsStr::new(first)))
    }

    #[test]
    fn a_command_word_a_path_and_an_option_go_to_their_program() {
        assert_eq!(of("jobs"), Route::Command);
        assert_eq!(of("update"), Route::Command);
        assert_eq!(of("--help"), Route::Help);
        assert_eq!(of("-h"), Route::Help);
        assert_eq!(of("--version"), Route::Version);
        assert_eq!(route(None), Route::Editor);
        assert_eq!(of("src/main.rs"), Route::Editor);
        assert_eq!(of("--profile"), Route::Editor);
        assert_eq!(of("./search"), Route::Editor);
        assert_eq!(of("serach"), Route::Editor);
    }

    #[test]
    fn every_command_that_parse_takes_is_in_the_list() {
        assert!(!COMMANDS.is_empty());
        for word in COMMANDS {
            if let Err(e) = cli::parse([std::ffi::OsString::from(word)]) {
                assert!(!e.to_string().contains("unknown command"), "{word}: {e}");
            }
        }
        let mut seen = 0;
        for line in cli::USAGE.lines() {
            let line = line.trim_start();
            let line = line.strip_prefix("usage: ").unwrap_or(line);
            let Some(rest) = line.strip_prefix("drgnx ") else {
                continue;
            };
            let word = rest.split_whitespace().next().unwrap_or_default();
            if word.starts_with('[') {
                continue;
            }
            assert!(COMMANDS.contains(&word), "USAGE names {word:?}");
            seen += 1;
        }
        assert!(seen > 40, "{seen} lines of USAGE name a command");
    }
}

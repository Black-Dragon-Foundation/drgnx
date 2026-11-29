//! The terminal's yes or no, for a command the user typed (never a daemon path: those use [`crate::Ask`], which answers
//! the default). The one place a command line asks "sure? [y/N]" (docs/develop/standards/prompts.md).

use std::io::{BufRead, Write};

/// What a destructive command does before it acts.
#[derive(Debug, PartialEq, Eq)]
pub enum Confirm {
    Go,
    Ask,
    Refuse,
}

/// `--yes` goes ahead; a terminal asks; anything else (a script, a pipe) refuses, because the act cannot be undone.
pub fn confirm(yes: bool, terminal: bool) -> Confirm {
    match (yes, terminal) {
        (true, _) => Confirm::Go,
        (false, true) => Confirm::Ask,
        (false, false) => Confirm::Refuse,
    }
}

/// Ask QUESTION on OUT and read one line from INPUT: only `y` or `yes` (any case) goes ahead. A line that cannot be
/// read or written is a no.
pub fn ask(question: &str, input: &mut impl BufRead, out: &mut impl Write) -> bool {
    if write!(out, "{question} [y/N] ").is_err() || out.flush().is_err() {
        return false;
    }
    let mut line = String::new();
    if input.read_line(&mut line).is_err() {
        return false;
    }
    matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yes_goes_a_terminal_asks_a_pipe_refuses() {
        assert_eq!(confirm(true, false), Confirm::Go);
        assert_eq!(confirm(true, true), Confirm::Go);
        assert_eq!(confirm(false, true), Confirm::Ask);
        assert_eq!(confirm(false, false), Confirm::Refuse);
    }

    #[test]
    fn only_y_or_yes_is_a_yes() {
        for (typed, want) in [
            ("y\n", true),
            ("YES\n", true),
            (" yes \n", true),
            ("n\n", false),
            ("\n", false),
            ("yep\n", false),
            ("", false),
        ] {
            let mut said = Vec::new();
            assert_eq!(
                ask("sure?", &mut typed.as_bytes(), &mut said),
                want,
                "{typed:?}"
            );
            assert!(String::from_utf8(said).unwrap().contains("sure? [y/N]"));
        }
    }
}

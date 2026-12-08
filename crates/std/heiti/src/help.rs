//! `--help` and `help WORDS`.

use crate::{Cmd, Table};

/// The synopsis of CMD: `ratatoskr jobs allow PROJECT [--tier full|reduced]`.
pub fn synopsis(_program: &str, _cmd: &Cmd) -> String {
    String::new()
}

/// The help text for WORDS (a command, a group, or nothing for the whole program).
pub fn help(_t: &Table, _words: &[&str]) -> villa::Result<String> {
    Ok(String::new())
}

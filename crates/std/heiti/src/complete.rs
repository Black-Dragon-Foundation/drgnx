//! Completion scripts for zsh, bash and fish, from the table.

use crate::Table;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    Zsh,
    Bash,
    Fish,
}

/// The completion script of T for SHELL.
pub fn script(_t: &Table, _shell: Shell) -> String {
    String::new()
}

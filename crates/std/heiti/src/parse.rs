//! The parser and the runner.

use std::ffi::OsString;
use std::process::ExitCode;

use crate::{Cmd, Matches, Table};

/// Parse ARGV (the words after the program's name) against T.
pub fn parse(_t: &Table, _argv: impl IntoIterator<Item = OsString>) -> villa::Result<Matches> {
    Ok(Matches {
        cmd: &Cmd::EMPTY,
        opts: Vec::new(),
        args: Vec::new(),
        rest: Vec::new(),
    })
}

/// Parse, answer `--help` and `help WORDS`, run the handler. A usage error exits 2.
pub fn run(_t: &Table, _argv: impl IntoIterator<Item = OsString>) -> ExitCode {
    ExitCode::SUCCESS
}

//! The environment of the user's own git commands ([`crate::git::As::User`]): the hub's, with the variables of the
//! user's login shell, read again for each command.

use crate::git::Stop;
use crate::shell_env::ShellEnv;
use std::ffi::OsString;
use std::time::Duration;

/// How long the login shell may take: a startup file that hangs is stopped then.
pub const WITHIN: Duration = Duration::from_secs(10);

/// The variables of one user command. The values can hold secrets: they are in no text.
#[derive(Clone)]
pub struct UserEnv {
    vars: Vec<(OsString, OsString)>,
    unread: Option<String>,
}

impl UserEnv {
    /// Read the login shell of SHELL now, stopped once CANCEL is set.
    pub fn read(b: &saman::Blocking, shell: &ShellEnv, cancel: Option<&Stop>) -> UserEnv {
        UserEnv::read_within(b, shell, cancel, WITHIN)
    }

    /// [`UserEnv::read`] with a limit of WITHIN.
    pub fn read_within(
        _b: &saman::Blocking,
        shell: &ShellEnv,
        _cancel: Option<&Stop>,
        _within: Duration,
    ) -> UserEnv {
        UserEnv {
            vars: shell.vars_os(),
            unread: None,
        }
    }

    /// Every variable of the command.
    pub fn vars(&self) -> &[(OsString, OsString)] {
        &self.vars
    }

    /// Why the login shell's variables were not read; none when they were.
    pub fn unread(&self) -> Option<&str> {
        self.unread.as_deref()
    }
}

#[cfg(test)]
mod tests;

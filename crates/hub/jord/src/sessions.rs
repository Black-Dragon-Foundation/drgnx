//! The login sessions of the machine, as its platform's event source ([`crate::linux::logind`] on Linux) last told
//! them. What they mean for a runner (whether a person works here) is the caller's.

/// One login session of the machine, as logind says it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Session {
    pub id: String,
    /// The seat the session sits at (`seat0`); none: no seat.
    pub seat: Option<String>,
    /// The terminal (`tty2`, `pts/3`); none: no terminal.
    pub tty: Option<String>,
    pub active: bool,
    /// The desktop says the person is idle (`IdleHint`).
    pub idle: bool,
    /// The screen is locked (`LockedHint`).
    pub locked: bool,
}

/// Every session of the machine now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    pub sessions: Vec<Session>,
}

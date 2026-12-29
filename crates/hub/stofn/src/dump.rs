//! The hub's dump of its own state (`ratatoskr debug stacks`): what the hub that writes it and the command that asks for it
//! share.

/// The signal that asks for a dump.
pub const SIGNAL: libc::c_int = libc::SIGUSR2;

/// The prefix and suffix of a dump's file name.
pub const PREFIX: &str = "stacks-";
pub const SUFFIX: &str = ".txt";

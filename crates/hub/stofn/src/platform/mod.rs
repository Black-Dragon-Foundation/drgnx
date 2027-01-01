//! What stofn asks of the operating system (`docs/develop/standards/platform.md`): the process behind a socket and what
//! a process is ([`peer`]), the running executable ([`exe`]), and the debug ports' locks and listeners.

pub mod exe;
pub mod peer;
pub(crate) mod ports;

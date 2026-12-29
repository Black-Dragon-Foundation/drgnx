//! Hefill, the agent workbench's core (docs/guide/workbench.md, docs/develop/hub.md, "The agent workbench").
//!
//! The crate holds what the workbench knows of an agent, with no hub front: its core files import nothing from
//! `ratatoskr`, so the hub calls them and they never call back.
//!
//! - [`session`]: the agent session. One agent process is one session, named by its bridge identity
//!   (`ext:KIND:PID-HASH`). It joins the agent CLI's hook sessions to that bridge by the agent's process, and it ends when
//!   the agent process ends.

//! - [`fold`]: what a large read answers instead of every line (pure).
//! - [`handle`]: a handle names a range of a file's text with a hash of its bytes (pure).
//! - [`ledger`]: what to answer for a read, given what the session was sent (pure).
//! - [`read`]: `code op=read`: the answer for a range of a file, given what the session was sent.
//! - [`seen`]: the seen ledger's store: the ranges sent to each agent, one state type, one `transition`.

pub mod apply;
pub mod fold;
pub mod handle;
pub mod ledger;
pub mod read;
pub mod seen;
pub mod session;

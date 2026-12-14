//! Hefill, the agent workbench's core (docs/guide/workbench.md, docs/develop/hub.md, "The agent workbench").
//!
//! The crate holds what the workbench knows of an agent, with no hub front: its core files import nothing from
//! `ratatoskr`, so the hub calls them and they never call back.
//!
//! - [`session`]: the agent session. One agent process is one session, named by its bridge identity
//!   (`ext:KIND:PID-HASH`). It joins the agent CLI's hook sessions to that bridge by the agent's process, and it ends when
//!   the agent process ends.

pub mod session;

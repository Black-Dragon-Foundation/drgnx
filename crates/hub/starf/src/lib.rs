//! Starf, the hub's work facts (`docs/develop/hub.md`, "Crates of the hub"): what each step read, searched, fetched
//! or concluded, and the timeline of every session's steps:
//!
//! - [`timeline`]: the steps classified and written with their anchors and snapshots, `timeline/get`, and what a
//!   revert to a step cannot undo ([`timeline::effects`]);
//! - [`work`]: asks, comments, conclusions, a step's detail, the edit lines, the machines, presence, the files a
//!   shell command reads, specs, subagents, the effects of a change on the tasks, and the shell tracer's opens.
//!
//! Its code takes a [`host::Host`]: stjorn's host and starf's own parts of the hub.  `ratatoskr::Front` implements it.

// the hub's paths the moved files use
use eykt::clock;
use leidangr::runners;
use stjorn::{graph, hook_points, runner};
use stofn::{fsio, proc, soft};
use vitni::coord;

mod dispatch {
    pub use stofn::caller::Caller;
}
mod settings {
    pub use hattr::*;
    pub use kall::editors as agents;
}
mod agents {
    pub mod session {
        pub use stofn::errors::{internal, invalid_at as invalid};
    }
}

pub mod host;
pub mod timeline;
pub mod work;

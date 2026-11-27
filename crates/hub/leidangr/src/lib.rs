//! Leidangr, the hub's jobs and runners (`docs/develop/hub.md`, "Crates of the hub"):
//!
//! - [`exec`]: the execution layer: a job's unit or process group, its log, result and wake, its sandbox, its
//!   container and network, the progress guard, and the job's queue entry;
//! - [`runners`]: the queue over every machine, the runners' link, sync, keys, returned changes, records and clouds.
//!
//! The `exec/*` and `runners/*` method handlers stay in `ratatoskr` (they read the front); it reaches this crate as
//! `crate::exec` and `crate::runners`.  What a job reaches above this crate comes in through [`exec::Hooks`]: the
//! host-port cards ([`exec::Cards`]) and the edit histories a runner's changes are recorded in
//! ([`exec::ReturnedHistory`]).

// the hub's paths the moved files use
use dromi as sandbox;
use eykt::clock;
use stofn::{fsio, proc, shell_env, soft};
#[cfg(test)]
use vitni::runtime_db;

mod agents {
    pub use dromi::launch;
    pub use las as lock;
    pub mod session {
        pub use stofn::errors::invalid_at as invalid;
    }
}
mod browser {
    pub use kanna::nevers;
}
mod coord {
    pub use vitni::coord::Writer;
}
mod settings {
    #[cfg(test)]
    pub use hattr::*;
    pub use kall::editors as agents;
}
#[cfg(test)]
mod idle {
    pub use stofn::exe::pin_exe_for_test;
}

pub mod exec;
pub mod runners;

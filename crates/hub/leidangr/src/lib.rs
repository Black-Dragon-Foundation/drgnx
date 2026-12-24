//! Leidangr, the hub's jobs and runners (`docs/develop/hub.md`, "Crates of the hub"):
//!
//! - [`exec`]: the execution layer: a job's unit or process group, its log, result and wake, its sandbox, its
//!   container and network, the progress guard, and the job's queue entry;
//! - [`runners`]: the queue over every machine, the runners' link, sync, keys, returned changes and clouds;
//! - [`jobs_db`]: the schema of `jobs.db`, the runners' own store, and its opener.
//!
//! The `exec/*`, `runners/*` and `jobs/*` method handlers are here too ([`exec::methods`], [`runners::methods`],
//! [`runners::jobs`]); they reach the hub only through [`host::Host`], which `holl` implements.  What a job reaches above
//! this crate comes in through [`exec::Hooks`]: the
//! host-port cards ([`exec::Cards`]) and the edit histories a runner's changes are recorded in
//! ([`exec::ReturnedHistory`]).

// the hub's paths the moved files use
use dromi as sandbox;
use eykt::clock;
use stofn::{proc, shell_env};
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
pub mod host;
pub mod jobs_db;
pub mod runners;

/// F, a blocking step of a test (a store's open, a repository's commits), on a thread of its own, which gives it its
/// token; the calling thread waits for it. An async test calls it inside its own `block_on`, as it calls the queue's
/// hand-fed methods: the wait blocks the test's thread, never a runtime the hub shares. The test's runtime, when it has
/// one, is the step thread's too, so a step that starts tasks (a runner's open) starts them there.
#[cfg(test)]
pub(crate) fn blocking<T: Send + 'static>(
    b2: &saman::Blocking,
    f: impl FnOnce(&saman::Blocking) -> T + Send + 'static,
) -> T {
    let pool = saman::Handle::current().ok();
    // the step reads the clock its caller reads (a test's virtual one): `spawn_thread` carries it
    saman::join(
        b2,
        saman::spawn_thread("leidangr-test-step", move |b| {
            let _in = pool.as_ref().map(saman::Handle::enter);
            f(b)
        })
        .expect("the step's thread"),
    )
    .expect("the step ended")
}

/// What an async caller asks of the disk: each runs on the blocking pool, never on an async worker.
pub(crate) mod disk {
    use std::io;
    use std::path::{Path, PathBuf};

    async fn on_pool<T: Send + 'static>(
        f: impl FnOnce(&saman::Blocking) -> io::Result<T> + Send + 'static,
    ) -> io::Result<T> {
        crate::clock::blocking(f).await.map_err(io::Error::other)?
    }

    /// DIR and its parents made.
    pub(crate) async fn make_dirs(dir: &Path) -> io::Result<()> {
        let dir = dir.to_path_buf();
        on_pool(move |b| eitri::fs::create_dir_all(b, dir)).await
    }

    /// DIR and everything under it removed.
    pub(crate) async fn remove_tree(dir: &Path) -> io::Result<()> {
        let dir = dir.to_path_buf();
        on_pool(move |b| eitri::fs::remove_dir_all(b, dir)).await
    }

    /// The bytes of the file PATH.
    pub(crate) async fn read(path: PathBuf) -> io::Result<Vec<u8>> {
        on_pool(move |b| eitri::fs::read(b, path)).await
    }

    /// The entries of the folder DIR, as their paths and whether each is a folder.
    pub(crate) async fn folders(dir: &Path) -> io::Result<Vec<(PathBuf, String, bool)>> {
        let dir = dir.to_path_buf();
        on_pool(move |b| {
            Ok(eitri::fs::read_dir(b, dir)?
                .flatten()
                .map(|e| {
                    (
                        e.path(),
                        e.file_name().to_string_lossy().into_owned(),
                        e.file_type().is_ok_and(|t| t.is_dir()),
                    )
                })
                .collect())
        })
        .await
    }
}

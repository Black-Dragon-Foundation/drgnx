//! Where the running binary is, and which file the hub's restart-when-idle watch looks at (the watch itself, which
//! reads the hub's sessions, is `ratatoskr::idle`).  `supervise` starts the hub at the watched path.

use std::path::{Path, PathBuf};

pub use stofn::exe::{resolve_exe, start_exe};

/// The path whose file the idle watch compares. EXE is the running binary as resolved at start
/// (`versions/<id>/bin/ratatoskr`); when the install's stable path STABLE (`bin/ratatoskr`, a link through `current`)
/// leads to it, the watch takes STABLE, so a swap of `current` is a changed file (design §6.3). Any other binary (a
/// development build) is watched at its own path.
pub fn watch_path(b: &saman::Blocking, exe: &Path, stable: &Path) -> PathBuf {
    match eitri::fs::canonicalize(b, stable) {
        Ok(real) if real == exe => stable.to_path_buf(),
        _ => exe.to_path_buf(),
    }
}

/// The install's stable path in the data folder DATA: `bin/ratatoskr`, the link through `current`.
pub fn stable_path(data: &Path) -> PathBuf {
    data.join("bin").join("ratatoskr")
}

/// What the idle watch of the hub that runs EXE (resolved at start) looks at, with its data folder DATA.
pub fn watch_target(b: &saman::Blocking, exe: &Path, data: &Path) -> PathBuf {
    watch_path(b, exe, &stable_path(data))
}

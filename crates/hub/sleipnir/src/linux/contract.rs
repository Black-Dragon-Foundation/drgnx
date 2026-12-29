//! The runner contract of this host, whole: the host layer's ([`jord::linux::probe::contract`]) with what only a runner
//! knows, its pool's probe of the runner folder, its recorder's key facts and the per-unit view of its bundle.

use std::path::Path;

use hofr::{Facts, Missing};
use jord::linux::probe::{self, Probe};

#[cfg(test)]
mod tests;

/// Runs the contract on this host with PODMAN: its facts, or every item it lacks with the fix for each.
pub fn contract(b: &saman::Blocking, probe: &Probe, podman: &Path) -> Result<Facts, Vec<Missing>> {
    let share = crate::sync::share::probe(b, &probe.folder).facts;
    let mut facts = probe::contract(b, probe, podman, share, crate::helper::facts::host(b))?;
    // whether this host makes a per-unit view: the `drgnx-view` of the bundle (next to this program) runs `--probe`
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
    {
        (facts.view, facts.view_digest) = crate::view::host_probe(b, &dir);
    }
    Ok(facts)
}

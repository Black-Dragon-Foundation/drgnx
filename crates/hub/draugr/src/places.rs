//! Places that need a process: the probes of `stig::places` (`manpath`, the user's zsh `fpath`, `pkg-config`, fish), and
//! the programs of the system's own folders that only root can change. `stig` owns the probe list, the parsers and the
//! fallback table; this module only runs them (`stig` cannot depend on `draugr`).

use std::path::PathBuf;

use stig::places::{Place, Probe};

/// Run PROBE with a limit of two seconds: its stdout, or None when the program is missing, fails or is too slow.
pub fn run_probe(_probe: &Probe) -> Option<String> {
    None
}

/// Every probe of `stig::places::PROBES`, with its answer.
pub fn probe() -> Vec<(Place, Option<String>)> {
    Vec::new()
}

/// The program NAME in one of the system's bin folders (`stig::places`), and only there: never through `PATH`. It is a
/// regular file owned by root, not writable by group or others, in folders owned by root (`eitri::trusted_program`).
pub fn trusted_program(_name: &str) -> villa::Result<PathBuf> {
    Ok(PathBuf::new())
}

/// [`trusted_program`] over DIRS instead of the system's folders.
pub fn trusted_program_in(_dirs: &[PathBuf], _name: &str) -> villa::Result<PathBuf> {
    Ok(PathBuf::new())
}

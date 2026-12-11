//! Places that need a process: the probes of `stig::places` (`manpath`, the user's zsh `fpath`, `pkg-config`, fish), and
//! the programs of the system's own folders that only root can change. `stig` owns the probe list, the parsers and the
//! fallback table; this module only runs them (`stig` cannot depend on `draugr`).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use stig::places::{PROBES, Place, Places, Probe, system};
use stig::{Env, HOME_VAR, Xdg};

use crate::run::run;
use crate::spawn::Spec;

/// How long a probe may run.
const PROBE_LIMIT: Duration = Duration::from_secs(2);

/// The variables a probe sees: what a shell and `manpath` need to find the user's own setup.
const PROBE_ENV: &[&str] = &[
    "PATH",
    HOME_VAR,
    "ZDOTDIR",
    "MANPATH",
    "LANG",
    "TERM",
    Xdg::Data.var(),
    Xdg::Config.var(),
    Xdg::Cache.var(),
    Xdg::State.var(),
];

/// PROGRAM as a file: itself when it has a folder, else the first folder of `PATH` that holds it.
fn find_program(b: &saman::Blocking, program: &str) -> Option<PathBuf> {
    if program.contains('/') {
        return Some(PathBuf::from(program));
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| eitri::fs::is_file(b, candidate))
}

/// Run PROBE with a limit of two seconds: its stdout, or None when the program is missing, fails or is too slow.
pub fn run_probe(b: &saman::Blocking, probe: &Probe) -> Option<String> {
    let program = find_program(b, probe.program)?;
    let spec = Spec {
        program,
        args: probe.args.iter().map(OsString::from).collect(),
        env: crate::env::build(PROBE_ENV, &[], &[]),
        cwd: None,
        stdin_null: true,
        pass_fds: vec![],
        new_session: false,
    };
    let out = run(b, spec, PROBE_LIMIT).ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8(out.stdout).ok()
}

/// Every probe of `stig::places::PROBES`, with its answer.
pub fn probe(b: &saman::Blocking) -> Vec<(Place, Option<String>)> {
    PROBES.iter().map(|p| (p.place, run_probe(b, p))).collect()
}

/// The program NAME in one of the system's bin folders (`stig::places`), and only there: never through `PATH`. It is a
/// regular file owned by root, not writable by group or others, in folders owned by root (`eitri::trusted_program`).
pub fn trusted_program(b: &saman::Blocking, name: &str) -> villa::Result<PathBuf> {
    let places = Places::resolve(&[], system(b), &Env::process());
    trusted_program_in(b, places.get(Place::SystemBin), name)
}

/// [`trusted_program`] over DIRS instead of the system's folders.
pub fn trusted_program_in(
    b: &saman::Blocking,
    dirs: &[PathBuf],
    name: &str,
) -> villa::Result<PathBuf> {
    let one_word = Path::new(name).file_name().is_some_and(|n| n == name);
    if name.is_empty() || !one_word {
        return Err(villa::Error::invalid(format!(
            "`{name}` is not a program name: it holds a folder."
        )));
    }
    for dir in dirs {
        let found = dir.join(name);
        // a system bin folder may be a link (`/bin`, `/run/current-system`): its real name is checked
        let Ok(real) = eitri::fs::canonicalize(b, &found) else {
            continue;
        };
        if eitri::trusted_program(b, &[real.as_path()]).is_ok() {
            return Ok(found);
        }
    }
    let read: Vec<String> = dirs.iter().map(|d| d.display().to_string()).collect();
    Err(villa::Error::not_found(format!(
        "No trusted program `{name}` is in the system's folders ({}).",
        read.join(", ")
    )))
}

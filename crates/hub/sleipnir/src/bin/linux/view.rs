//! `drgnx-view`: what the runner puts in front of each test process of an output-keyed stage (`docs/develop/sleipnir.md`,
//! "The view"). The runner mounts it at `/run/drgnx/view` and names it as the stage's target runner, so each test
//! binary starts as `drgnx-view EXE ARGS…`:
//!
//! ```text
//! drgnx-view EXE ARGS…   check EXE against the table, enter the view of its unit, then become EXE
//! drgnx-view --probe     exit 0 when this process can make the namespaces of a view, 1 when it cannot
//! ```
//!
//! The table is the folder `/run/drgnx/view.d` (`DRGNX_VIEW_TABLE` names another, for a test). Every failure is one line on
//! stderr that starts with `drgnx view:` and exit code 1. The code is `sleipnir::view`; the static build (musl) starts in
//! any image.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use jord::viewtable::{FAILURES_DIR, SEEN_DIR, TABLE_DIR};
use sleipnir::view::{
    self,
    sys::{Real, Sys},
};

pub fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let sys = Real;
    if args.first().is_some_and(|a| a == "--probe") {
        return if view::probe(&sys) {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    let Some((exe, rest)) = args.split_first() else {
        sys.note("drgnx view: usage: drgnx-view EXE ARGS… | --probe");
        return ExitCode::from(64);
    };
    let table =
        stig::var_os("DRGNX_VIEW_TABLE").map_or_else(|| PathBuf::from(TABLE_DIR), PathBuf::from);
    let seen =
        stig::var_os("DRGNX_VIEW_SEEN").map_or_else(|| PathBuf::from(SEEN_DIR), PathBuf::from);
    let refusal = view::run(
        &sys,
        Path::new(&table),
        Path::new(&seen),
        Path::new(exe),
        rest,
    );
    sys.note(&refusal.to_string());
    // a view that could not be made, or a program that is not the hashed one, is also a record, for the runner to hand
    // to the hub (the line above is for people)
    let failed = match &refusal {
        view::Refusal::Step { unit, step, err } => Some((unit, step.clone(), err.to_string())),
        view::Refusal::Changed { unit, path } => Some((
            unit,
            "program".to_string(),
            format!("{} is not the program that was hashed", path.display()),
        )),
        _ => None,
    };
    if let Some((unit, step, error)) = failed {
        let dir = stig::var_os("DRGNX_VIEW_FAILURES")
            .map_or_else(|| PathBuf::from(FAILURES_DIR), PathBuf::from);
        let record = jord::viewtable::ViewFailure {
            unit: unit.clone(),
            step,
            error,
        };
        view::record_failure(&sys, &dir, &record);
    }
    ExitCode::FAILURE
}

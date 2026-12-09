//! `ratatoskr ensure`: with no hub running, the editor starts one, once, off the UI thread and without a prompt (it is an
//! automatic path). The first frame never waits for it: [`Hub::open`](crate::Hub::open) returns at once, and the link
//! dials again by its backoff while the hub starts.

use draugr::spawn::Spec;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::time::Duration;
use stig::Xdg;

/// The longest `ensure` runs (it starts the hub and returns): after this the child is killed.
const DEADLINE: Duration = Duration::from_secs(60);

/// The names the child takes from the editor's environment: where the folders are, nothing else.
const ALLOW: [&str; 5] = ["PATH", "USER", "LANG", "TMPDIR", "MISE_DATA_DIR"];

/// The home and the XDG folders, by stig's own names.
const FOLDERS: [Xdg; 5] = [Xdg::Runtime, Xdg::Config, Xdg::Data, Xdg::State, Xdg::Cache];

/// `BIN ensure`, run to its end on this thread (call it from a blocking task). A failure is logged, never raised: the
/// link goes on dialling, and its state says why there is no hub.
pub(crate) fn run(b: &saman::Blocking, bin: PathBuf) {
    let mut allow: Vec<&str> = ALLOW.to_vec();
    allow.push(stig::HOME_VAR);
    allow.extend(FOLDERS.iter().map(|x| x.var()));
    let spec = Spec {
        program: bin.clone(),
        args: vec![OsString::from("ensure")],
        // the hub it starts is of this editor's profile (`--profile` is no variable of this process)
        env: draugr::env::build(
            &allow,
            &["DRGNX_"],
            &[("DRGNX_PROFILE", OsStr::new(stig::profile().name()))],
        ),
        cwd: None,
        stdin_null: true,
        pass_fds: Vec::new(),
        new_session: false,
    };
    match draugr::run::run(b, spec, DEADLINE) {
        Ok(out) if out.status.success() => {}
        Ok(out) => tracing::warn!(
            bin = %bin.display(),
            status = %out.status,
            stderr = %out.stderr_text(),
            "`ratatoskr ensure` did not start a hub"
        ),
        Err(e) => tracing::warn!(bin = %bin.display(), "`ratatoskr ensure` did not run: {e}"),
    }
}

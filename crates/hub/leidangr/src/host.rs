//! What the jobs' method handlers read of the hub they run in (`docs/develop/hub.md`, "Crates of the hub"): [`Host`],
//! which extends [`Reader`].
//!
//! Each row asks for one answer, never for a store: no database connection, no settings object, no editor table. A row
//! answers `Err` when the hub does not answer (in the jobs service the hub is at the end of a link), and no handler takes
//! an `Err` for a yes. The hub decides: the permissions matrix, who the caller is, which worktree it has, whether the
//! keys can be protected.

use crate::exec::Runner;
use crate::exec::feed::Delivery;
use hattr::host::{Boxed, Reader};
use runstav::wire::Error;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The settings a handler may ask by name. The jobs service's settings view holds exactly these.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum HandlerSetting {
    /// `jobs.sizing`
    Sizing,
    /// `runners.heavy`
    Heavy,
    /// `runners.image`
    Image,
    /// `runners.job-keys`
    JobKeys,
    /// `runners.jobs-overlay`
    JobsOverlay,
    /// `runners.mac-toolchains`
    MacToolchains,
    /// `runners.mac-tools`
    MacTools,
    /// `runners.origin-key`
    OriginKey,
    /// `runners.project-visibility`
    ProjectVisibility,
    /// `runners.send`
    Send,
    /// `runners.shared-overlay`
    SharedOverlay,
    /// `runners.weight`
    Weight,
}

impl HandlerSetting {
    /// The setting's key.
    pub fn key(self) -> &'static str {
        match self {
            HandlerSetting::Sizing => "jobs.sizing",
            HandlerSetting::Heavy => "runners.heavy",
            HandlerSetting::Image => "runners.image",
            HandlerSetting::JobKeys => "runners.job-keys",
            HandlerSetting::JobsOverlay => "runners.jobs-overlay",
            HandlerSetting::MacToolchains => "runners.mac-toolchains",
            HandlerSetting::MacTools => "runners.mac-tools",
            HandlerSetting::OriginKey => "runners.origin-key",
            HandlerSetting::ProjectVisibility => "runners.project-visibility",
            HandlerSetting::Send => "runners.send",
            HandlerSetting::SharedOverlay => "runners.shared-overlay",
            HandlerSetting::Weight => "runners.weight",
        }
    }
}

/// What an action is judged on: the command line and the paths it works in (both empty for a control).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Facts {
    pub command: Option<String>,
    pub paths: Vec<PathBuf>,
    /// The hash of the whole request: the user's yes on its card holds for this question only. Empty: none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub question: String,
    /// The start that asks: it uses the yes, and gives it back when a later card of the same start refuses it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub start: String,
}

/// The hub's judgement of an action of a call.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Verdict {
    /// Allowed; `who` names the caller for the job's record and the log (`user`, or an agent with its session).
    Allow {
        who: String,
    },
    Never {
        why: String,
    },
    /// The user is asked: the matrix card.
    Ask {
        card: String,
    },
}

/// An event's way to one editor connection; owned, so a feed keeps it after the call that made it ends.
pub trait Tell: Send + Sync {
    /// EVENT with DATA to connection CONN. LOSSY: dropped, and said so, when the connection's queue is full.
    fn tell(&self, conn: u64, event: &str, data: Value, lossy: bool) -> Delivery;
}

/// The answer of a handler whose ask of the hub got none.
pub fn unanswered(e: villa::Error) -> Error {
    Error::new(
        runstav::wire::ErrorCode::Internal,
        format!("the hub does not answer: {}", e.message()),
    )
}

/// The hub as the jobs' handlers see it.
pub trait Host: Reader + 'static {
    /// A call that the hub forwarded and that is still open: the hub finds the caller by it. A handler can neither make
    /// one nor read it, and a row refuses the handle of an ended call.
    type Call: Send + Sync + 'static;

    // this crate's, held by the hub
    fn exec(&self) -> &Runner;

    /// The job keys the hub holds, and their audit.
    fn job_keys(&self) -> &Arc<crate::runners::keys::Keys>;

    /// The runners' registry, once the hub has made it.
    #[cfg(all(unix, not(target_os = "android")))]
    fn registry(&self) -> Option<Arc<crate::runners::registry::Registry>>;

    /// The calendar day of SECS (seconds since the epoch) in this machine's local time, as a number no other day has.
    fn local_day(&self, secs: u64) -> i64;

    /// The worktree of the call's session; none: the hub does not hold the session, or the call is not a session's.
    fn worktree<'a>(&'a self, call: &'a Self::Call) -> Boxed<'a, villa::Result<Option<PathBuf>>>;

    /// May the call's caller do ACTION with FACTS?
    fn judge<'a>(
        &'a self,
        call: &'a Self::Call,
        action: norn::matrix::Action,
        facts: Facts,
    ) -> Boxed<'a, villa::Result<Verdict>>;

    /// Can the hub keep job keys from other processes? The inner `Err` is the refusal.
    fn keys_protected(&self) -> Boxed<'_, villa::Result<Result<(), Error>>>;

    /// The names of the providers' key variables, never a value.
    fn key_env_names(&self) -> Boxed<'_, villa::Result<Vec<String>>>;

    /// Why ARGV is refused as a command that would push; none: it would not.
    fn push_refusal<'a>(&'a self, argv: &'a [String]) -> Boxed<'a, villa::Result<Option<String>>>;

    /// The names of the projects whose tree holds CWD.
    fn project_names<'a>(&'a self, cwd: &'a Path) -> Boxed<'a, villa::Result<Vec<String>>>;

    /// KEY for the first of PROJECTS that sets it, else the global value.
    fn setting<'a>(
        &'a self,
        projects: &'a [String],
        key: HandlerSetting,
    ) -> Boxed<'a, villa::Result<Option<Value>>>;

    /// The project-local `runners.send` at AT.
    fn local_send_mode<'a>(&'a self, at: &'a Path) -> Boxed<'a, villa::Result<Option<Value>>>;

    /// Judges `job.send-mode` for the call, then writes `runners.send` MODE in the first of FOLDERS that takes it and
    /// tells the queue, in one call. The inner `Ok` names who did it; the inner `Err` is the refusal, and then nothing
    /// is written.
    fn set_send_mode<'a>(
        &'a self,
        call: &'a Self::Call,
        folders: Vec<PathBuf>,
        mode: String,
    ) -> Boxed<'a, villa::Result<Result<String, Error>>>;

    /// `jobs.checks-shown`.
    fn checks_shown(&self) -> Boxed<'_, villa::Result<usize>>;

    /// The caps of a container job as the settings have them now.
    fn container_caps(&self) -> Boxed<'_, villa::Result<jord::linux::podman::Caps>>;

    /// The graph's key audit. An `Err` is also a graph that cannot be read.
    fn key_audit(&self) -> Boxed<'_, villa::Result<Vec<runstav::methods::runners::AuditRow>>>;

    /// The events' way to the editor connections.
    fn teller(&self) -> Arc<dyn Tell>;

    /// The runners as they are now: the hub publishes `runners` on the bus and gives them to its machine registry.
    fn runners_changed(
        &self,
        runners: Vec<runstav::methods::runners::Runner>,
    ) -> Boxed<'_, villa::Result<()>>;

    /// The place in the `runners` topic.
    fn runners_cursor(&self) -> Boxed<'_, villa::Result<straumr::Cursor>>;
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    /// The files of DIR and below that call the settings object of [`hattr::host::Base`], and the count of files read.
    fn readers(b: &saman::Blocking, dir: &Path, found: &mut Vec<String>, read: &mut usize) {
        for e in eitri::fs::read_dir(b, dir).unwrap().flatten() {
            let path = e.path();
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                readers(b, &path, found, read);
            } else if path.extension().is_some_and(|x| x == "rs") && !path.ends_with("src/host.rs")
            {
                *read += 1;
                let text = eitri::fs::read_to_string(b, &path).unwrap();
                if text.contains("Base::settings") || text.contains(".settings()") {
                    found.push(path.display().to_string());
                }
            }
        }
    }

    /// [D] In the jobs service the settings are a view of the hub's, and a handler asks one named value of the port
    /// ([`super::Host::setting`]): no code of this crate reads the settings object. This file is the one place that may.
    #[test]
    fn no_handler_reads_the_hubs_settings() {
        saman::entry(|b| {
            let (mut found, mut read) = (Vec::new(), 0);
            readers(
                b,
                &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
                &mut found,
                &mut read,
            );
            assert!(read > 50, "the source was not read: {read} files");
            assert_eq!(found, Vec::<String>::new());
        })
        .unwrap();
    }
}

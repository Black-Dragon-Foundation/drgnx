//! The binary's modes on a system that is neither Linux nor macOS (Android): every mode that needs a machine says so
//! and exits, and a job is refused, never run unconfined.

use std::path::Path;
use std::process::ExitCode;

#[cfg(feature = "runner")]
pub fn setup_io(_b: &saman::Blocking, _root: &str) -> ExitCode {
    annall::eline!("sleipnir setup io: only on Linux");
    ExitCode::from(1)
}

/// A runner serves only where it can run jobs: Linux with a systemd user manager, or a Mac.
#[cfg(feature = "runner")]
pub fn serve(_b: &saman::Blocking, _args: &[&str], _usage: &str) -> ExitCode {
    annall::eline!(
        "sleipnir serve: runners serve only on Linux with a systemd user manager, or on a Mac"
    );
    ExitCode::from(2)
}

#[cfg(feature = "runner")]
pub fn watchdog(_b: &saman::Blocking, _args: &[&str], _usage: &str) -> ExitCode {
    annall::eline!("sleipnir watchdog: only in drgnx's Linux cloud images");
    ExitCode::from(2)
}

#[cfg(feature = "runner")]
pub fn bench(_b: &saman::Blocking, _root: &str, _image: &str) -> ExitCode {
    annall::eline!("sleipnir bench: runners run only on Linux with a systemd user manager");
    ExitCode::from(2)
}

#[cfg(feature = "runner")]
pub fn tools(_b: &saman::Blocking, _root: &str, _pins: &[&str]) -> ExitCode {
    annall::eline!("sleipnir tools: a Mac runner's step");
    ExitCode::from(2)
}

/// Jobs run under a systemd user manager and cgroup v2, or on a Mac under Seatbelt: anywhere else every job is
/// refused, never run unconfined.
pub fn job_exec(_b: &saman::Blocking, _dir: &Path) -> ExitCode {
    annall::eline!(
        "sleipnir job-exec: jobs run only on Linux with a systemd user manager, or on a Mac"
    );
    ExitCode::from(2)
}

pub fn job_helper(_b: &saman::Blocking, _args: &[&str], _usage: &str) -> ExitCode {
    annall::eline!("sleipnir job-helper: jobs run only on Linux with a systemd user manager");
    ExitCode::from(2)
}

/// no job spec reader here: the reason goes to stderr only
#[cfg(feature = "sync")]
pub fn job_setup_failed(_b: &saman::Blocking, dir: &Path, why: &str) -> ExitCode {
    annall::eline!("sleipnir job-exec: {}: {why}", dir.display());
    ExitCode::from(2)
}

/// Whether the binary was started under another name that is a shim of its own: none here.
pub fn as_shim(_b: &saman::Blocking, _args: &[String]) -> Option<ExitCode> {
    None
}

/// No watch of the host's network here: the host reports its network at each probe only.
pub struct NetWatch;

impl NetWatch {
    /// Nothing runs, so nothing ends.
    pub fn stop(self, _b: &saman::Blocking) {}
}

/// This system announces no change of its network to a runner: no watch starts.
pub fn watch_net(
    _name: &str,
    _changed: impl Fn(&saman::Blocking, Vec<crate::proto::net::NetFact>) + Send + 'static,
) -> Option<NetWatch> {
    None
}

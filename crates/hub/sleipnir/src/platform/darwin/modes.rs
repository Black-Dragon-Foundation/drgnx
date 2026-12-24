//! The binary's modes on a Mac: a runner in a standard account of its own, jobs under Seatbelt, each attempt in a
//! session of its own. No cgroups, no job helper, no cloud watchdog.

use std::path::Path;
use std::process::ExitCode;

#[cfg(feature = "runner")]
pub fn setup_io(_b: &saman::Blocking, _root: &str) -> ExitCode {
    annall::eline!("sleipnir setup io: only on Linux");
    ExitCode::from(1)
}

/// `sleipnir serve`: the hub's control channel on stdin and stdout.
#[cfg(feature = "runner")]
pub fn serve(b: &saman::Blocking, args: &[&str], usage: &str) -> ExitCode {
    match crate::serve::Config::parse(b, args) {
        Ok(cfg) => {
            // its own log, `<root>/log/serve-<day>.jsonl`: its stderr is the hub's ssh pipe, which nobody keeps
            let _log = match crate::serve::start_log(b, &cfg.root) {
                Ok(g) => g,
                Err(e) => {
                    annall::eline!("sleipnir serve: the log: {e}");
                    return ExitCode::from(2);
                }
            };
            let code = crate::serve::run(b, cfg, std::io::stdin(), annall::raw_out());
            // the log's worker writes what is queued before the process ends
            annall::ended(b, code.clamp(0, 255) as u8)
        }
        Err(e) => {
            annall::eline!("sleipnir serve: {e}\n{usage}");
            ExitCode::from(2)
        }
    }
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

/// A Mac's toolchains: each pin installed into ROOT by the user's `mise` and recorded; the outcomes and the features the
/// root now offers, as JSON on stdout. Run by the hub at `runner add` and `runner check`, outside any job sandbox.
#[cfg(feature = "runner")]
pub fn tools(b: &saman::Blocking, root: &str, pins: &[&str]) -> ExitCode {
    use crate::darwin::tools;
    let root = Path::new(root);
    if !root.is_absolute() {
        annall::eline!("sleipnir tools: --root must be absolute");
        return ExitCode::from(2);
    }
    let Some(mise) = tools::find_mise(b) else {
        annall::eline!("sleipnir tools: no mise: run `brew install mise` in your own account");
        return ExitCode::from(2);
    };
    let pins: Vec<String> = pins.iter().map(|p| p.to_string()).collect();
    // a step of its own process: no runtime owns this thread
    let outcomes = tools::install(b, &mise, root, crate::darwin::sandbox::PATH, &pins);
    let features = tools::features(&tools::installed(b, root));
    annall::oline!(
        "{}",
        serde_json::json!({ "outcomes": outcomes, "features": features })
    );
    ExitCode::SUCCESS
}

/// A Mac's job-exec: the command under `sandbox-exec` (`darwin::jobexec`; anything else is refused), and a networked
/// job's proxy (`darwin::proxy`) for its life; a proxy that can't start fails the job's setup.
pub fn job_exec(b: &saman::Blocking, dir: &Path) -> ExitCode {
    match crate::linux::jobexec::JobExec::read(b, dir) {
        Ok(spec) => {
            let wants = spec
                .helper
                .as_ref()
                .and_then(|h| Some((h.proxy_fd?, h.proxy_v6_fd, h.proxy_port?)))
                .filter(|_| crate::darwin::jobexec::refusal(&spec).is_none());
            #[cfg(feature = "runner")]
            let proxy = wants
                .map(|(fd, v6, port)| crate::darwin::proxy::take(b, fd, v6, port, dir))
                .transpose();
            #[cfg(not(feature = "runner"))]
            let proxy: Result<Option<()>, String> = match wants {
                Some(_) => Err("this build has no proxy".into()),
                None => Ok(None),
            };
            let setup = proxy
                .as_ref()
                .err()
                .map(|e| format!("the job's proxy: {e}"));
            // job-exec's own process: no runtime owns this thread, so it has the main thread's token
            crate::darwin::jobexec::run_with(b, dir, &spec, setup);
            drop(proxy);
            ExitCode::SUCCESS
        }
        Err(e) => {
            annall::eline!("sleipnir job-exec: {}: {e}", dir.display());
            ExitCode::from(2)
        }
    }
}

/// A Mac has no job helper: its keys are refused, and a networked job's proxy is job-exec's own.
pub fn job_helper(_b: &saman::Blocking, _args: &[&str], _usage: &str) -> ExitCode {
    annall::eline!("sleipnir job-helper: jobs run only on Linux with a systemd user manager");
    ExitCode::from(2)
}

/// An attempt that must not run (WHY: its slot can't be held at its inputs): `infra: setup`, WHY in its log.
#[cfg(feature = "sync")]
pub fn job_setup_failed(b: &saman::Blocking, dir: &Path, why: &str) -> ExitCode {
    crate::linux::jobexec::setup_failed(b, dir, why)
}

/// Whether the binary was started as `brew`: a Mac job's brew shim (`darwin::brew`), which runs and gives the exit code.
pub fn as_shim(b: &saman::Blocking, args: &[String]) -> Option<ExitCode> {
    #[cfg(feature = "runner")]
    if std::env::args_os()
        .next()
        .is_some_and(|a| Path::new(&a).file_name() == Some(std::ffi::OsStr::new("brew")))
    {
        return Some(ExitCode::from(
            crate::darwin::brew::run(b, args).clamp(0, 255) as u8,
        ));
    }
    #[cfg(not(feature = "runner"))]
    let _unused = (b, args);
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

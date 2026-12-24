//! The binary's modes on Linux: a runner serves under a systemd user manager and runs jobs in cgroup v2 slices.

use std::path::Path;
use std::process::ExitCode;

/// `sleipnir setup io`: turns io.cost on for the runner folder's disk, so IO weights act (needs root).
#[cfg(feature = "runner")]
pub fn setup_io(b: &saman::Blocking, root: &str) -> ExitCode {
    match jord::linux::io::setup_system(b, Path::new(root)) {
        Ok(said) => {
            annall::oline!("{said}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            annall::eline!("sleipnir setup io: {e} (run it as root)");
            ExitCode::from(1)
        }
    }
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

/// `sleipnir watchdog`: a cloud machine's own end (drgnx's Linux cloud images).
#[cfg(feature = "runner")]
pub fn watchdog(b: &saman::Blocking, args: &[&str], usage: &str) -> ExitCode {
    match crate::watchdog::Args::parse(args) {
        Ok(a) => ExitCode::from(crate::watchdog::run(b, a).clamp(0, 255) as u8),
        Err(e) => {
            annall::eline!("sleipnir watchdog: {e}\n{usage}");
            ExitCode::from(2)
        }
    }
}

/// `sleipnir bench`: the result as JSON on stdout; the caps the workload ran under on stderr.
#[cfg(feature = "runner")]
pub fn bench(b: &saman::Blocking, root: &str, image: &str) -> ExitCode {
    let root = Path::new(root);
    if !root.is_absolute() {
        annall::eline!("sleipnir bench: --root must be absolute");
        return ExitCode::from(2);
    }
    match crate::bench::run(b, root, image) {
        Ok((result, t)) => {
            annall::eline!(
                "sleipnir bench: cpu {:.2} s, io {:.2} s, inside memory.max={} cpu.max={}",
                t.cpu_s,
                t.io_s,
                t.memory_max,
                t.cpu_max
            );
            match serde_json::to_string(&result) {
                Ok(json) => {
                    annall::oline!("{json}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    annall::eline!("sleipnir bench: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        Err(e) => {
            annall::eline!("sleipnir bench: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `sleipnir tools` is a Mac runner's step.
#[cfg(feature = "runner")]
pub fn tools(_b: &saman::Blocking, _root: &str, _pins: &[&str]) -> ExitCode {
    annall::eline!("sleipnir tools: a Mac runner's step");
    ExitCode::from(2)
}

/// `sleipnir job-exec`: the job's command in its slice (`linux::jobexec`).
pub fn job_exec(b: &saman::Blocking, dir: &Path) -> ExitCode {
    match crate::linux::jobexec::JobExec::read(b, dir) {
        Ok(spec) => {
            crate::linux::jobexec::run(b, dir, &spec);
            ExitCode::SUCCESS
        }
        Err(e) => {
            annall::eline!("sleipnir job-exec: {}: {e}", dir.display());
            ExitCode::from(2)
        }
    }
}

/// `sleipnir job-helper`: the attempt's keys, proxy and disk watch, until stdin ends.
pub fn job_helper(b: &saman::Blocking, args: &[&str], usage: &str) -> ExitCode {
    match crate::helper::Args::parse(args) {
        Ok(a) => ExitCode::from(crate::helper::run(b, &a).clamp(0, 255) as u8),
        Err(e) => {
            annall::eline!("sleipnir job-helper: {e}\n{usage}");
            ExitCode::from(2)
        }
    }
}

/// An attempt that must not run (WHY: its slot can't be held at its inputs): `infra: setup`, WHY in its log.
#[cfg(feature = "sync")]
pub fn job_setup_failed(b: &saman::Blocking, dir: &Path, why: &str) -> ExitCode {
    crate::linux::jobexec::setup_failed(b, dir, why)
}

/// Whether the binary was started under another name that is a shim of its own: none on Linux.
pub fn as_shim(_b: &saman::Blocking, _args: &[String]) -> Option<ExitCode> {
    None
}

/// The kernel's announcements of a change of the host's network (a netlink route socket), as a running watch.
pub type NetWatch = jord::linux::netwatch::NetWatch;

/// Starts the watch of the host's network: CHANGED gets the interfaces' facts, read again, on the watch's own thread at
/// each change the kernel announces. None when the watch cannot start (the host then reports its network at each probe).
pub fn watch_net(
    name: &str,
    changed: impl Fn(&saman::Blocking, Vec<hofr::net::NetFact>) + Send + 'static,
) -> Option<NetWatch> {
    NetWatch::start(name, move |b| {
        changed(b, jord::linux::netfacts::read(b, Path::new("/sys")));
    })
}

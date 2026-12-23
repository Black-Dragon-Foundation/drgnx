//! `sleipnir`: the runner binary. Its modes:
//!
//! ```text
//! sleipnir serve --root DIR --prefix P --hub-id H
//!                [--watchdog DIR] [--allow-own-account] [--allow-admin]
//!                                             the hub's control channel, on stdin and stdout
//! sleipnir job-exec <attempt folder>          runs the folder's job.json, writes its result.json
//! sleipnir job-helper --dir D [--hub-allow F] the attempt's keys, proxy and disk watch, until stdin ends
//! sleipnir files-fetch --src D --out D --pin GLOB... --host H... [--reached F] [--refused F]
//!                      [--list-file F] [--store DIR] [-- COMMAND...]
//!                                             a `files` fetch: the lists the pins name (or the list file), downloaded
//!                                             through its own proxy, the store first; then COMMAND in its place
//! sleipnir bench --root DIR --image DIGEST    this runner's speed, as JSON on stdout
//! sleipnir tools --root DIR PIN...            a Mac: the project's toolchains (`rust@1.95`) into DIR by `mise`
//! sleipnir git-receive --root ROOT REPO       the hub's `git push --receive-pack`: receive-pack on a mirror, hardened
//! sleipnir credential-helper SOCKET OP        git's credential helper for an origin fetch: the token from SOCKET
//! sleipnir watchdog --provider aws|gcp --idle S --lifetime S --unattended S --root DIR --dir DIR
//!                                             a cloud machine's own end: power-off (AWS), idle and notices to serve
//! ```

use std::process::ExitCode;

const USAGE: &str = "usage: sleipnir serve --root DIR --prefix P --hub-id H \
                     [--watchdog DIR] [--allow-own-account] [--allow-admin] [--name N] [--light]\n       \
                     sleipnir job-exec <attempt folder>\n       \
                     sleipnir watchdog --provider aws|gcp --idle S --lifetime S --unattended S --root DIR --dir DIR\n       \
                     sleipnir job-helper --dir D [--hub-allow FILE]\n       \
                     sleipnir files-fetch --src D --out D --pin GLOB... --host H... [--reached F] [--refused F] \
                     [--list-file F] [--store DIR] [-- COMMAND...]\n       \
                     sleipnir bench --root DIR --image DIGEST\n       \
                     sleipnir tools --root DIR PIN...\n       \
                     sleipnir setup io --root DIR\n       \
                     sleipnir git-receive --root ROOT REPO\n       \
                     sleipnir credential-helper SOCKET OP";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match saman::entry(|b| run(b, args)) {
        Ok(code) => code,
        Err(e) => {
            annall::eline!("sleipnir: {e}");
            ExitCode::from(1)
        }
    }
}

/// One mode of the binary, on the main thread's token.
fn run(b: &saman::Blocking, args: Vec<String>) -> ExitCode {
    // started as `brew`: a Mac job's brew shim (darwin::brew)
    #[cfg(all(feature = "runner", target_os = "macos"))]
    if std::env::args_os()
        .next()
        .is_some_and(|a| std::path::Path::new(&a).file_name() == Some(std::ffi::OsStr::new("brew")))
    {
        return ExitCode::from(sleipnir::darwin::brew::run(&args).clamp(0, 255) as u8);
    }
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["job-exec", dir] => {
            let dir = std::path::Path::new(dir);
            // the slot the job reads stays at its inputs until job-exec ends (sync::slot::Locks)
            #[cfg(feature = "sync")]
            let _slot = match sleipnir::sync::slot::hold_for_job(b, dir) {
                Ok(held) => held,
                Err(why) => return job_setup_failed(b, dir, &why.to_string()),
            };
            // the output folders the pool lent it stay held while it runs, whatever happens to `serve`
            #[cfg(feature = "sync")]
            let _pool = match sleipnir::sync::outputs::hold_for_job(b, dir) {
                Ok(held) => held,
                Err(why) => return job_setup_failed(b, dir, &why.to_string()),
            };
            job_exec(b, dir)
        }
        ["job-helper", ref rest @ ..] => job_helper(b, rest),
        ["files-fetch", ref rest @ ..] => files_fetch(b, rest),
        ["serve", ref rest @ ..] => serve(b, rest),
        ["watchdog", ref rest @ ..] => watchdog(b, rest),
        ["bench", "--root", root, "--image", image] => bench(b, root, image),
        ["tools", "--root", root, ref pins @ ..] => tools(b, root, pins),
        ["setup", "io", "--root", root] => setup_io(b, root),
        #[cfg(feature = "sync")]
        ["git-receive", "--root", root, repo] => sync::git_receive(b, root, repo),
        #[cfg(feature = "sync")]
        ["credential-helper", sock, op] => sync::credential_helper(b, sock, op),
        #[cfg(all(feature = "sync", feature = "test-hooks"))]
        [
            "sync-bundle",
            "--root",
            root,
            "--repo",
            repo,
            "--sha256",
            sha,
            "--size",
            size,
        ] => sync::bundle(b, root, repo, sha, size),
        #[cfg(all(feature = "sync", feature = "test-hooks"))]
        ["sync-fetch", "--root", root, "--repo", repo, "--url", url] => {
            sync::fetch(b, root, repo, url)
        }
        _ => {
            annall::eline!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// `sleipnir files-fetch --src D --out D --pin GLOB... --host HOST:PORT... [--reached F] [--refused F]`: a `files` fetch
/// job (a fetch with no steps): the lists the pins name in `src`, downloaded through a proxy of the job's own.
#[cfg(feature = "runner")]
fn files_fetch(b: &saman::Blocking, args: &[&str]) -> ExitCode {
    let (mut src, mut out, mut reached, mut refused) = (None, None, None, None);
    let (mut list_file, mut store) = (None, None);
    let (mut pins, mut hosts) = (vec![], vec![]);
    // what follows `--` runs in this process's place when the download ended well (the fetch's offline steps)
    let (args, then) = match args.iter().position(|a| *a == "--") {
        Some(i) => (&args[..i], &args[i + 1..]),
        None => (args, &args[..0]),
    };
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let Some(value) = it.next() else {
            annall::eline!("sleipnir files-fetch: {flag} needs a value\n{USAGE}");
            return ExitCode::from(2);
        };
        match *flag {
            "--src" => src = Some(std::path::PathBuf::from(value)),
            "--out" => out = Some(std::path::PathBuf::from(value)),
            "--reached" => reached = Some(std::path::PathBuf::from(value)),
            "--refused" => refused = Some(std::path::PathBuf::from(value)),
            "--list-file" => list_file = Some(std::path::PathBuf::from(value)),
            "--store" => store = Some(std::path::PathBuf::from(value)),
            "--pin" => pins.push(value.to_string()),
            "--host" => hosts.push(value.to_string()),
            other => {
                annall::eline!("sleipnir files-fetch: unknown flag {other}\n{USAGE}");
                return ExitCode::from(2);
            }
        }
    }
    let (Some(src), Some(out)) = (src, out) else {
        annall::eline!("sleipnir files-fetch: --src and --out are needed\n{USAGE}");
        return ExitCode::from(2);
    };
    // the list the hub made, kept in a file of the attempt: it is the job's list and no pin is read
    let list = match list_file
        .as_deref()
        .map(|p| eitri::read_string(b, p, 64 << 20))
    {
        Some(Ok(text)) => Some(text),
        Some(Err(e)) => {
            annall::eline!("sleipnir files-fetch: the list file: {e}");
            return ExitCode::from(1);
        }
        None => None,
    };
    let job = sleipnir::artifact::files::Job {
        src: &src,
        pins: &pins,
        list: list.as_deref(),
        store: store.as_deref(),
        out: &out,
        hosts: &hosts,
        reached: reached.as_deref(),
        refused: refused.as_deref(),
        pinned: vec![],
    };
    match sleipnir::artifact::files::run_job(b, &job) {
        Ok(r) => {
            for (name, size) in r.files {
                annall::oline!("sleipnir files-fetch: {name} ({size} bytes)");
            }
            if let Some((program, rest)) = then.split_first() {
                // the proxy of the download is gone; the steps run with no network, as this process's own command
                let e = draugr::exec(&draugr::Spec {
                    program: (*program).into(),
                    args: rest.iter().map(|a| std::ffi::OsString::from(*a)).collect(),
                    // this process's own environment, as stig reads it (the one reader): the job's, unchanged
                    env: stig::Env::process()
                        .vars
                        .into_iter()
                        .map(|(k, v)| (k.into(), v.into()))
                        .collect(),
                    cwd: None,
                    stdin_null: false,
                    pass_fds: vec![],
                    new_session: false,
                });
                annall::eline!("sleipnir files-fetch: {program}: {e}");
                return ExitCode::from(1);
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            annall::eline!("sleipnir files-fetch: {e}");
            ExitCode::from(1)
        }
    }
}

#[cfg(not(feature = "runner"))]
fn files_fetch(_b: &saman::Blocking, _args: &[&str]) -> ExitCode {
    annall::eline!("sleipnir files-fetch: built without the runner feature");
    ExitCode::from(2)
}

/// `sleipnir setup io`: turns io.cost on for the runner folder's disk, so IO weights act (needs root).
#[cfg(all(feature = "runner", target_os = "linux"))]
fn setup_io(b: &saman::Blocking, root: &str) -> ExitCode {
    match sleipnir::linux::io::setup_system(b, std::path::Path::new(root)) {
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

#[cfg(not(all(feature = "runner", target_os = "linux")))]
fn setup_io(_b: &saman::Blocking, _root: &str) -> ExitCode {
    annall::eline!("sleipnir setup io: only on Linux");
    ExitCode::from(1)
}

#[cfg(all(feature = "runner", any(target_os = "linux", target_os = "macos")))]
fn serve(b: &saman::Blocking, args: &[&str]) -> ExitCode {
    match sleipnir::serve::Config::parse(b, args) {
        Ok(cfg) => {
            // its own log, `<root>/log/serve-<day>.jsonl`: its stderr is the hub's ssh pipe, which nobody keeps
            let _log = match sleipnir::serve::start_log(b, &cfg.root) {
                Ok(g) => g,
                Err(e) => {
                    annall::eline!("sleipnir serve: the log: {e}");
                    return ExitCode::from(2);
                }
            };
            let code = sleipnir::serve::run(b, cfg, std::io::stdin(), annall::raw_out());
            // the log's worker writes what is queued before the process ends
            annall::ended(b, code.clamp(0, 255) as u8)
        }
        Err(e) => {
            annall::eline!("sleipnir serve: {e}\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// A runner serves only where it can run jobs: Linux with a systemd user manager, or a Mac, built with the `runner`
/// feature.
#[cfg(not(all(feature = "runner", any(target_os = "linux", target_os = "macos"))))]
fn serve(_b: &saman::Blocking, _args: &[&str]) -> ExitCode {
    annall::eline!(
        "sleipnir serve: runners serve only on Linux with a systemd user manager, or on a Mac"
    );
    ExitCode::from(2)
}

#[cfg(all(feature = "runner", target_os = "linux"))]
fn watchdog(b: &saman::Blocking, args: &[&str]) -> ExitCode {
    match sleipnir::watchdog::Args::parse(args) {
        Ok(a) => ExitCode::from(sleipnir::watchdog::run(b, a).clamp(0, 255) as u8),
        Err(e) => {
            annall::eline!("sleipnir watchdog: {e}\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// A watchdog runs only in drgnx's Linux images, built with the `runner` feature; anywhere else it refuses.
#[cfg(not(all(feature = "runner", target_os = "linux")))]
fn watchdog(_b: &saman::Blocking, _args: &[&str]) -> ExitCode {
    annall::eline!("sleipnir watchdog: only in drgnx's Linux cloud images");
    ExitCode::from(2)
}

/// The result as JSON on stdout; the caps the workload ran under on stderr.
#[cfg(all(feature = "runner", target_os = "linux"))]
fn bench(b: &saman::Blocking, root: &str, image: &str) -> ExitCode {
    let root = std::path::Path::new(root);
    if !root.is_absolute() {
        annall::eline!("sleipnir bench: --root must be absolute");
        return ExitCode::from(2);
    }
    match sleipnir::bench::run(b, root, image) {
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

#[cfg(not(all(feature = "runner", target_os = "linux")))]
fn bench(_b: &saman::Blocking, _root: &str, _image: &str) -> ExitCode {
    annall::eline!("sleipnir bench: runners run only on Linux with a systemd user manager");
    ExitCode::from(2)
}

/// A Mac's toolchains: each pin installed into ROOT by the user's `mise` and recorded; the outcomes and the features the
/// root now offers, as JSON on stdout. Run by the hub at `runner add` and `runner check`, outside any job sandbox.
#[cfg(all(feature = "runner", target_os = "macos"))]
fn tools(b: &saman::Blocking, root: &str, pins: &[&str]) -> ExitCode {
    use sleipnir::darwin::tools;
    let root = std::path::Path::new(root);
    if !root.is_absolute() {
        annall::eline!("sleipnir tools: --root must be absolute");
        return ExitCode::from(2);
    }
    let Some(mise) = tools::find_mise() else {
        annall::eline!("sleipnir tools: no mise: run `brew install mise` in your own account");
        return ExitCode::from(2);
    };
    let pins: Vec<String> = pins.iter().map(|p| p.to_string()).collect();
    // a step of its own process: no runtime owns this thread
    let outcomes = match tools::install(b, &mise, root, sleipnir::darwin::sandbox::PATH, &pins) {
        Ok(o) => o,
        Err(e) => {
            annall::eline!("sleipnir tools: {e}");
            return ExitCode::from(2);
        }
    };
    let features = tools::features(&tools::installed(root));
    annall::oline!(
        "{}",
        serde_json::json!({ "outcomes": outcomes, "features": features })
    );
    ExitCode::SUCCESS
}

#[cfg(not(all(feature = "runner", target_os = "macos")))]
fn tools(_b: &saman::Blocking, _root: &str, _pins: &[&str]) -> ExitCode {
    annall::eline!("sleipnir tools: a Mac runner's step");
    ExitCode::from(2)
}

/// An attempt that must not run (WHY: its slot can't be held at its inputs): `infra: setup`, WHY in its log.
#[cfg(all(feature = "sync", any(target_os = "linux", target_os = "macos")))]
fn job_setup_failed(b: &saman::Blocking, dir: &std::path::Path, why: &str) -> ExitCode {
    use forseti::Verdict;
    use forseti::classify::infra;
    use sleipnir::linux::{jobexec::JobExec, result::ResultJson};
    use std::io::Write;
    annall::eline!("sleipnir job-exec: {}: {why}", dir.display());
    let Ok(spec) = JobExec::read(b, dir) else {
        return ExitCode::from(2);
    };
    if let Err(e) = eitri::open_append(b, std::path::Path::new(&spec.log), Some(0o644))
        .map_err(std::io::Error::from)
        .and_then(|mut f| writeln!(f, "sleipnir job-exec: the attempt can't start: {why}"))
    {
        annall::eline!("sleipnir job-exec: {}: {e}", spec.log.display());
    }
    let r = ResultJson {
        verdict: Verdict::Infra(infra::SETUP.into()),
        step: None,
        infra: Some(format!("infra: {}", infra::SETUP)),
        counts: Default::default(),
        rows: vec![],
        failing: vec![],
        machine: spec.machine,
        grant: spec.grant,
        wall_s: 0.0,
        cpu_s: 0.0,
        mem_peak_mib: 0,
        peak_with_cache_mib: 0,
        io_mib: 0,
        written_mib: 0,
        mem_overshoot_mib: None,
        peaks: vec![],
        cache: None,
        recorded: None,
        phases: vec![],
        disturbed: false,
        log: spec.log.display().to_string(),
    };
    match r.write(b, dir) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::from(2),
    }
}

/// no job spec reader here (Android): the reason goes to stderr only
#[cfg(all(feature = "sync", not(any(target_os = "linux", target_os = "macos"))))]
fn job_setup_failed(dir: &std::path::Path, why: &str) -> ExitCode {
    annall::eline!("sleipnir job-exec: {}: {why}", dir.display());
    ExitCode::from(2)
}

#[cfg(target_os = "linux")]
fn job_exec(b: &saman::Blocking, dir: &std::path::Path) -> ExitCode {
    match sleipnir::linux::jobexec::JobExec::read(b, dir) {
        Ok(spec) => {
            sleipnir::linux::jobexec::run(b, dir, &spec);
            ExitCode::SUCCESS
        }
        Err(e) => {
            annall::eline!("sleipnir job-exec: {}: {e}", dir.display());
            ExitCode::from(2)
        }
    }
}

/// A Mac's job-exec: the command under `sandbox-exec` (`darwin::jobexec`; anything else is refused), and a networked
/// job's proxy (`darwin::proxy`) for its life; a proxy that can't start fails the job's setup.
#[cfg(target_os = "macos")]
fn job_exec(b: &saman::Blocking, dir: &std::path::Path) -> ExitCode {
    match sleipnir::linux::jobexec::JobExec::read(dir) {
        Ok(spec) => {
            let wants = spec
                .helper
                .as_ref()
                .and_then(|h| Some((h.proxy_fd?, h.proxy_v6_fd, h.proxy_port?)))
                .filter(|_| sleipnir::darwin::jobexec::refusal(&spec).is_none());
            #[cfg(feature = "runner")]
            let proxy = wants
                .map(|(fd, v6, port)| sleipnir::darwin::proxy::take(fd, v6, port, dir))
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
            sleipnir::darwin::jobexec::run_with(b, dir, &spec, setup);
            drop(proxy);
            ExitCode::SUCCESS
        }
        Err(e) => {
            annall::eline!("sleipnir job-exec: {}: {e}", dir.display());
            ExitCode::from(2)
        }
    }
}

/// Jobs run under a systemd user manager and cgroup v2, or on a Mac under Seatbelt: anywhere else every job is
/// refused, never run unconfined.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn job_exec(_b: &saman::Blocking, _dir: &std::path::Path) -> ExitCode {
    annall::eline!(
        "sleipnir job-exec: jobs run only on Linux with a systemd user manager, or on a Mac"
    );
    ExitCode::from(2)
}

#[cfg(target_os = "linux")]
fn job_helper(b: &saman::Blocking, args: &[&str]) -> ExitCode {
    match sleipnir::helper::Args::parse(args) {
        Ok(a) => ExitCode::from(sleipnir::helper::run(b, &a).clamp(0, 255) as u8),
        Err(e) => {
            annall::eline!("sleipnir job-helper: {e}\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn job_helper(_args: &[&str]) -> ExitCode {
    annall::eline!("sleipnir job-helper: jobs run only on Linux with a systemd user manager");
    ExitCode::from(2)
}

#[cfg(feature = "sync")]
mod sync {
    use std::path::Path;
    use std::process::ExitCode;

    use sleipnir::sync::{cred, mirror};

    pub fn git_receive(b: &saman::Blocking, root: &str, repo: &str) -> ExitCode {
        match mirror::git_receive(b, Path::new(root), repo) {
            // exec only returns on failure; the mirror's writer, kept on exec, goes with it into `git receive-pack`
            Ok((spec, _writer)) => {
                let e = draugr::exec(&spec);
                annall::eline!("sleipnir git-receive: {e}");
                ExitCode::from(2)
            }
            Err(e) => {
                annall::eline!("sleipnir git-receive: {e}");
                ExitCode::from(2)
            }
        }
    }

    pub fn credential_helper(b: &saman::Blocking, sock: &str, op: &str) -> ExitCode {
        match cred::helper(b, Path::new(sock), op) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                annall::eline!("sleipnir credential-helper: {e}");
                ExitCode::from(2)
            }
        }
    }

    /// Test-only: receives one bundle on stdin as the `bundle` frames would carry it, printing `at OFFSET` at the
    /// start and after every chunk, and `done` once it is in the mirror. At EOF before the end the partial file
    /// stays, for the next connection to resume.
    #[cfg(feature = "test-hooks")]
    pub fn bundle(b: &saman::Blocking, root: &str, repo: &str, sha: &str, size: &str) -> ExitCode {
        use sleipnir::sync::bundle::{BundleRef, CHUNK, Receiver};
        use std::io::Read;
        let run = || -> Result<bool, Box<dyn std::error::Error>> {
            let want = BundleRef {
                sha256: sleipnir::sync::unhex32(sha).ok_or("--sha256: 64 hex digits")?,
                size: size.parse()?,
            };
            let mut r = Receiver::open(b, Path::new(root), repo, want)?;
            annall::oline!("at {}", r.offset());
            let mut buf = vec![0; CHUNK];
            let mut input = std::io::stdin().lock();
            while r.offset() < want.size {
                let n = input.read(&mut buf)?;
                if n == 0 {
                    return Ok(false);
                }
                r.append(&buf[..n])?;
                annall::oline!("at {}", r.offset());
            }
            r.finish(b)?;
            annall::oline!("done");
            Ok(true)
        };
        match run() {
            Ok(_) => ExitCode::SUCCESS,
            Err(e) => {
                annall::eline!("sleipnir sync-bundle: {e}");
                ExitCode::from(2)
            }
        }
    }

    /// Test-only: fetches the origin URL into the mirror REPO under ROOT with the deploy key read from stdin, as the
    /// `origin-fetch` frame's key would come; exit 0 when the fetch went through.
    #[cfg(feature = "test-hooks")]
    pub fn fetch(b: &saman::Blocking, root: &str, repo: &str, url: &str) -> ExitCode {
        use secrecy::SecretString;
        use sleipnir::sync::cred::OriginCred;
        use std::io::Read;
        let mut key = String::new();
        if let Err(e) = std::io::stdin().read_to_string(&mut key) {
            annall::eline!("sleipnir sync-fetch: stdin: {e}");
            return ExitCode::from(2);
        }
        let key = OriginCred::SshKey(SecretString::from(key));
        let r = mirror::Mirror::writer(b, Path::new(root), repo).and_then(|w| {
            mirror::Mirror::ensure_with(b, &w, Path::new(root), repo)
                .and_then(|m| m.fetch_origin(b, &w, url, Some(key)))
        });
        match r {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                annall::eline!("sleipnir sync-fetch: {e}");
                ExitCode::from(1)
            }
        }
    }
}

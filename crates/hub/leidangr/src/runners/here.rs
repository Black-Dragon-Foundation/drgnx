//! This machine as a runner: `sleipnir serve` as a child process of the hub, behind the same session and frames as any
//! runner (`docs/develop/hub.md`, "Runners: the queue"). A pack job (a check stage, an artifact build, a canary) placed
//! here runs through it: units, rows, artifacts and the end are the runner path's, with no second implementation.
//!
//! - The hub's bundle (`sleipnir`, `drgnx-key`, the relay) is installed under `<root>/bin/<version>/`, so `bundle` and
//!   `job-exec` resolve as they do on a runner. The installed `sleipnir` is the process that runs.
//! - `serve` is a process of its own (`sleipnir serve` with the flags of [`Config::to_args`]); its stdin and stdout are the
//!   control channel of a [`Session`]. The hub holds no runner thread and no GPU-probe library. The bulk channels stay
//!   idle: the tree is already here.
//! - Its scheduler is `drgnx-hub-runner`, apart from the in-place jobs' (`runners::local`), so the two never share a
//!   reservation file. Both admit by the light runner's rules ([`forseti::Limits::light_runner`]); the hub's live
//!   switches reach this one as `rules` frames.
//! - The process runs under [`saman::supervise`] as a permanent child: after an end it is started again on a new
//!   session after the supervisor's backoff (1 s, 2 s, 4 s), and past 3 restarts in 60 s it stays down, with a WARN and
//!   a notice. Attempts keep running in their units and come back through its `hello-ok`.
//! - A test that gives a double of the OS ([`Spec::platform`]) runs `serve` on a thread of the test's process instead,
//!   started again after [`Redial::delay`].

use super::link::Session;
use super::queue::{LOCAL, Queue, RemoteRunner};
use super::transport::{Channel, Channels, Redial};
use forseti::{Accept, Os, Profile, RunnerTrust};
use sleipnir::serve::platform::Platform;
use sleipnir::serve::{self, Config};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

/// How `serve` gets its platform: the machine's own (none), or a double of the OS (tests).
pub type Platforms = Arc<dyn Fn(&Config) -> villa::Result<Box<dyn Platform>> + Send + Sync>;

/// The scheduler of the in-process runner's reservations.
pub const SCHEDULER: &str = "drgnx-hub-runner";

/// What the in-process runner needs.
pub struct Spec {
    /// `<state>/hub/runner`: its folder (jobs, slots, caches, the installed bundle).
    pub root: PathBuf,
    /// The hub's built bundles (`<bundles>/<arch>/sleipnir`); none: no process to run (only a test with a `platform`).
    pub bundles: Option<PathBuf>,
    /// A double of the OS for a test: `serve` then runs on a thread of this process on it. None: `serve` is a process
    /// of the machine's own.
    pub platform: Option<Platforms>,
}

/// The hub's bundle copied to `<root>/bin/<version>/`, each file whole before it takes its name; the installed
/// `sleipnir`. None when the spec names no bundles.
fn install(spec: &Spec) -> villa::Result<Option<PathBuf>> {
    let Some(bundles) = &spec.bundles else {
        return Ok(None);
    };
    let arch = std::env::consts::ARCH;
    let from = bundles.join(arch);
    let sleipnir = std::fs::read(from.join("sleipnir")).map_err(|e| {
        villa::Error::unavailable(format!(
            "no runner bundle for {arch} in {}: build it with `bin/drgnx build runner-bundle --arch {arch}` ({e})",
            bundles.display()
        ))
    })?;
    let dir = spec
        .root
        .join("bin")
        .join(super::registry::bundle_version(&sleipnir));
    std::fs::create_dir_all(&dir)
        .map_err(|e| villa::Error::io(format!("{}: {e}", dir.display())).with_source(e))?;
    let px = format!("drgnx-px-{arch}-linux-musl");
    for file in ["sleipnir", "drgnx-key", px.as_str()] {
        let to = dir.join(file);
        if to.exists() {
            continue;
        }
        let bytes = if file == "sleipnir" {
            sleipnir.clone()
        } else {
            match std::fs::read(from.join(file)) {
                Ok(b) => b,
                Err(_) => continue,
            }
        };
        put(&to, &bytes)?;
    }
    Ok(Some(dir.join("sleipnir")))
}

/// BYTES at TO, executable, whole or not at all.
fn put(to: &Path, bytes: &[u8]) -> villa::Result<()> {
    let part = to.with_extension("part");
    hlaup::write(&part, bytes)
        .map_err(|e| villa::Error::io(format!("{}: {e}", part.display())).with_source(e))?;
    eitri::rename_file(&part, to).map_err(|e| villa::Error::io(format!("{}: {e}", to.display())))
}

/// A started `serve`: the hub's channels to it, and the signal that it ended.
pub(crate) struct Link {
    pub channels: Channels,
    pub ended: tokio::sync::oneshot::Receiver<i32>,
}

/// `serve` on CFG in a thread of its own, over a socket pair; the channels the hub's session takes.
pub(crate) fn link(cfg: &Config, platform: &Platforms) -> villa::Result<Link> {
    let (hub, there) = UnixStream::pair().map_err(|e| villa::Error::io(e.to_string()))?;
    hub.set_nonblocking(true)
        .map_err(|e| villa::Error::io(e.to_string()))?;
    let hub = tokio::net::UnixStream::from_std(hub).map_err(|e| villa::Error::io(e.to_string()))?;
    let input = there
        .try_clone()
        .map_err(|e| villa::Error::io(e.to_string()))?;
    let (done, ended) = tokio::sync::oneshot::channel();
    let (cfg, platform) = (cfg.clone(), platform.clone());
    saman::spawn_thread("local-runner", move || {
        let rc = serve::run_on(cfg, input, there, |c| platform(c));
        annall::done(done.send(rc).map_err(|_| "ended"), "the local runner");
    })?;
    let (r, w) = hub.into_split();
    let idle = || Channel::new(Box::new(tokio::io::sink()), Box::new(tokio::io::empty()));
    Ok(Link {
        channels: Channels {
            control: Channel::new(Box::new(w), Box::new(r)),
            bulk_in: idle(),
            bulk_out: idle(),
        },
        ended,
    })
}

/// The variables the runner process gets from the hub: what `systemd-run --user`, podman and the jobs' tools need to find
/// the user's session. Nothing else of the hub's environment reaches it.
const CHILD_ENV: &[&str] = &[
    "PATH",
    stig::HOME_VAR,
    stig::SYSTEM_RUNTIME_VAR,
    "DBUS_SESSION_BUS_ADDRESS",
    "LANG",
    "LC_ALL",
    "TMPDIR",
];

/// A started `sleipnir serve` process and the channels the hub's session takes.
struct Proc {
    child: draugr::Child,
    channels: Channels,
}

/// `sleipnir serve` on CFG as a process of its own (`cfg.exe`, with the flags [`Config::to_args`] gives): its stdin and
/// stdout are the control channel, its stderr is kept as a tail. The bulk channels stay idle: the tree is already here.
/// The spawn itself waits for nothing, so it runs to its end at once: the runner is registered at the hub's start, before
/// the queue's restore, with a session that already has its process.
fn spawn_child(cfg: &Config) -> villa::Result<Proc> {
    let exe = cfg
        .exe
        .clone()
        .ok_or_else(|| villa::Error::unavailable("the local runner has no installed sleipnir"))?;
    let mut args: Vec<std::ffi::OsString> = vec!["serve".into()];
    args.extend(cfg.to_args().into_iter().map(Into::into));
    let spec = draugr::Spec {
        program: exe,
        args,
        env: draugr::env::build(CHILD_ENV, &[], &[]),
        cwd: Some(cfg.root.clone()),
        stdin_null: false,
        pass_fds: Vec::new(),
        new_session: false,
    };
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    let mut spawning = std::pin::pin!(draugr::spawn(spec));
    let std::task::Poll::Ready(started) = spawning.as_mut().poll(&mut cx) else {
        return Err(villa::Error::internal("draugr::spawn waited for something"));
    };
    let mut child =
        started.map_err(|e| villa::Error::io(format!("sleipnir serve did not start: {e}")))?;
    let (Some(stdin), Some(stdout)) = (child.take_stdin(), child.take_stdout()) else {
        return Err(villa::Error::internal("sleipnir serve has no pipes"));
    };
    let idle = || Channel::new(Box::new(tokio::io::sink()), Box::new(tokio::io::empty()));
    Ok(Proc {
        child,
        channels: Channels {
            control: Channel::new(Box::new(stdin), Box::new(stdout)),
            bulk_in: idle(),
            bulk_out: idle(),
        },
    })
}

/// The in-process runner started for QUEUE: installed, linked and registered as the runner [`LOCAL`]. A supervisor
/// starts it again when `serve` ends. Runs inside a tokio runtime.
///
/// A runner of this machine is a process (`sleipnir serve`, under [`saman::supervise`], permanent): the hub holds no
/// runner thread and no GPU-probe library. The thread link stays for the tests that give a double of the OS
/// ([`Spec::platform`]).
pub fn start(queue: &Arc<Queue>, spec: Spec) -> villa::Result<()> {
    // the runner's folder exists whatever the spec says of bundles: its probe reads the disk it stands on
    std::fs::create_dir_all(&spec.root)
        .map_err(|e| villa::Error::io(format!("{}: {e}", spec.root.display())).with_source(e))?;
    let exe = install(&spec)?;
    let cfg = Config {
        root: spec.root,
        prefix: LOCAL.into(),
        hub_id: queue.hub_id().into(),
        profile: Profile::Workstation,
        name: LOCAL.into(),
        watchdog: None,
        allow: Default::default(),
        reserve_mib: None,
        io_pct: None,
        island: None,
        features: vec![],
        exe,
        scheduler: Some(SCHEDULER.into()),
        light: true,
    };
    let weak = Arc::downgrade(queue);
    let runner = RemoteRunner {
        name: LOCAL.into(),
        trust: RunnerTrust::Mine,
        accept: Accept::All,
        os: Os::Linux,
        arch: std::env::consts::ARCH.into(),
        grace_s: 600,
        image: None,
    };
    // a registration made at the hub's start, before the owner takes any other message (it holds them all until the
    // queue is restored): a setup message, which the owner runs at once
    if let Some(platform) = spec.platform {
        let first = link(&cfg, &platform)?;
        let session = Session::start(LOCAL, first.channels, queue.route(), queue.link_events());
        queue.register_runner(runner, session);
        crate::clock::spawn(
            "runners:local-runner",
            supervise(weak, cfg, platform, first.ended),
        );
        return Ok(());
    }
    let first = spawn_child(&cfg)?;
    let session = Session::start(LOCAL, first.channels, queue.route(), queue.link_events());
    queue.register_runner(runner, session);
    let mut first = Some(first.child);
    let child =
        saman::supervise::Supervised::new("local-runner", saman::supervise::Policy::Permanent);
    let beat = child.beat().clone();
    crate::clock::spawn("runners:local-runner", async move {
        child
            .run(move || run_child(weak.clone(), cfg.clone(), first.take()))
            .await;
        // the runner is down for good (or the queue is gone): its beat stays, saying `down`, for the hub's end
        let _beat = beat;
        std::future::pending::<()>().await;
    });
    Ok(())
}

/// One run of the runner process under the supervisor: the process FIRST started at the hub's start, or a new one on
/// a new session of the queue's runner [`LOCAL`]. Ends with the process; the queue's end is the loop's (`stop`).
async fn run_child(
    queue: Weak<Queue>,
    cfg: Config,
    first: Option<draugr::Child>,
) -> villa::Result<saman::supervise::Ended> {
    let gone = saman::supervise::Ended {
        normal: true,
        stop: true,
    };
    let mut child = match first {
        Some(c) => c,
        None => {
            let Some(q) = queue.upgrade() else {
                return Ok(gone);
            };
            let next = spawn_child(&cfg)?;
            let session = Session::start(LOCAL, next.channels, q.route(), q.link_events());
            annall::done(q.set_session(LOCAL, session).await, "the local runner");
            next.child
        }
    };
    let status = child.wait().await;
    tracing::warn!(
        "runners: the local runner's serve ended ({status:?}): {}",
        child.stderr_tail()
    );
    if queue.upgrade().is_none() {
        return Ok(gone);
    }
    Ok(saman::supervise::Ended {
        normal: matches!(status, Ok(Some(s)) if s.success()),
        stop: false,
    })
}

/// Starts `serve` again after each end of it, [`Redial::delay`] later (longer after each end that came soon after the
/// last start), for as long as the queue lives.
async fn supervise(
    queue: Weak<Queue>,
    cfg: Config,
    platform: Platforms,
    mut ended: tokio::sync::oneshot::Receiver<i32>,
) {
    let mut lost = 0u32;
    let mut started = crate::clock::wall_secs();
    loop {
        let rc = (&mut ended).await;
        tracing::warn!("runners: the local runner's serve ended ({rc:?})");
        // a serve that ran for longer than the longest wait starts over on the shortest
        if crate::clock::wall_secs() - started > Redial::delay(u32::MAX).as_secs_f64() {
            lost = 0;
        }
        loop {
            // the backoff before dialling again: a schedule by its nature, longer after each end that came soon
            stund::Schedule::every(
                "the local runner's serve ended: dial again",
                Redial::delay(lost),
            )
            .next()
            .await;
            lost = lost.saturating_add(1);
            let Some(q) = queue.upgrade() else {
                return;
            };
            match link(&cfg, &platform) {
                Ok(next) => {
                    let session = Session::start(LOCAL, next.channels, q.route(), q.link_events());
                    annall::done(q.set_session(LOCAL, session).await, "the local runner");
                    ended = next.ended;
                    started = crate::clock::wall_secs();
                    break;
                }
                Err(e) => tracing::warn!("runners: the local runner is not started again: {e}"),
            }
        }
    }
}

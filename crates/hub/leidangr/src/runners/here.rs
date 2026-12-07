//! This machine as a runner: sleipnir `serve` in the hub's own process, behind the same session and frames as any
//! runner (`docs/develop/hub.md`, "Runners: the queue"). A pack job (a check stage, an artifact build, a canary) placed
//! here runs through it: units, rows, artifacts and the end are the runner path's, with no second implementation.
//!
//! - The hub's bundle (`sleipnir`, `drgnx-key`, the relay) is installed under `<root>/bin/<version>/`, so `bundle` and
//!   `job-exec` resolve as they do on a runner.
//! - `serve` runs on its own thread and talks to the hub over a socket pair; the hub's end is the control channel of
//!   a [`Session`]. The bulk channels stay idle: the tree is already here.
//! - Its scheduler is `drgnx-hub-runner`, apart from the in-place jobs' (`runners::local`), so the two never share a
//!   reservation file. Both admit by the light runner's rules ([`forseti::Limits::light_runner`]); the hub's live
//!   switches reach this one as `rules` frames.
//! - When `serve` ends, the supervisor waits [`Redial::delay`] and starts it again on a new pair; attempts keep running
//!   in their units and come back through its `hello-ok`.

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
    /// The hub's built bundles (`<bundles>/<arch>/sleipnir`); none: it runs the hub's own binary (tests).
    pub bundles: Option<PathBuf>,
    /// The platform `serve` runs on; none: this machine's.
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

/// The in-process runner started for QUEUE: installed, linked and registered as the runner [`LOCAL`]. A supervisor
/// starts it again when `serve` ends. Runs inside a tokio runtime.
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
    let platform: Platforms = spec
        .platform
        .unwrap_or_else(|| Arc::new(serve::platform::native));
    let first = link(&cfg, &platform)?;
    let session = Session::start(LOCAL, first.channels, queue.route(), queue.link_events());
    // a registration made at the hub's start, before the owner takes any message (it holds them all until the queue is
    // restored, and a queue nobody restores holds them for ever): made here, never asked or told. B5 moves it into
    // the queue's own start.
    queue.add_runner_on_owner(
        RemoteRunner {
            name: LOCAL.into(),
            trust: RunnerTrust::Mine,
            accept: Accept::All,
            os: Os::Linux,
            arch: std::env::consts::ARCH.into(),
            grace_s: 600,
            image: None,
        },
        session,
    );
    let weak = Arc::downgrade(queue);
    crate::clock::spawn(
        "runners:local-runner",
        supervise(weak, cfg, platform, first.ended),
    );
    Ok(())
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

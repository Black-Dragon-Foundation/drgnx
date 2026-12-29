//! This machine as a runner: `sleipnir serve` as a child process of the hub, behind the same session and frames as any
//! runner (`docs/develop/hub.md`, "Runners: the queue"). A pack job (a check stage, an artifact build, a canary) placed
//! here runs through it: units, rows, artifacts and the end are the runner path's, with no second implementation.
//!
//! - The hub's bundle (the files of `runners::bundle`: all of them, or none) is installed under `<root>/bin/<version>/`, so `bundle` and
//!   `job-exec` resolve as they do on a runner. The installed `sleipnir` is the process that runs.
//! - `serve` is a process of its own (`sleipnir serve` with the flags of [`Config::to_args`]); its stdin and stdout are the
//!   control channel of a [`Session`]. The hub holds no runner thread and no GPU-probe library. The bulk channels stay
//!   idle: the tree is already here.
//! - It is this machine's one admitter: its controller's `state` frame and its pull decide the jobs it is offered and
//!   the in-place jobs that start here too (`runners::local`, the allocator design's one admission path). It admits by
//!   the light runner's rules; the hub's live switches reach it as `rules` frames.
//! - The process runs under [`saman::supervise`] as a permanent child: after an end it is started again on a new
//!   session after the supervisor's backoff (1 s, 2 s, 4 s), and past 3 restarts in 60 s it stays down, with a WARN and
//!   a notice. Attempts keep running in their units and come back through its `hello-ok`. One that is refused since
//!   another runner has the account is started again only when the user asks.
//! - Test builds only (`test`, the `test-support` feature): a test that gives a double of the OS (`Spec::platform`) runs
//!   `serve` on a thread of the test's process instead (the `double` module). The hub has the one path above.

use super::bundle;
use super::link::Session;
use super::queue::{LOCAL, Queue, RemoteRunner};
use super::transport::{Channel, Channels};
use forseti::{Accept, MachineRole, Os, RunnerTrust};
use sleipnir::serve::Config;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

#[cfg(any(test, feature = "test-support"))]
mod double;
#[cfg(test)]
pub(crate) use double::link;
#[cfg(any(test, feature = "test-support"))]
pub use double::{Platforms, Probe};

/// What the in-process runner needs.
pub struct Spec {
    /// `<state>/hub/runner`: its folder (jobs, slots, caches, the installed bundle).
    pub root: PathBuf,
    /// The hub's built bundles (`<bundles>/<arch>/sleipnir`); none: no process to run (only a test with a `platform`).
    pub bundles: Option<PathBuf>,
    /// A double of the OS for a test: `serve` then runs on a thread of this process on it. None: `serve` is a process
    /// of the machine's own. Test builds only (`test`, the `test-support` feature): the hub has the one path.
    #[cfg(any(test, feature = "test-support"))]
    pub platform: Option<Platforms>,
    /// The probe of the `serve` on a double of the OS: a thread that `serve`'s thread starts. Test builds only.
    #[cfg(any(test, feature = "test-support"))]
    pub probe: Arc<Probe>,
}

/// The hub's bundle copied to `<root>/bin/<version>/`, each file whole before it takes its name; the installed
/// `sleipnir`. None when the spec names no bundles.
fn install(b2: &saman::Blocking, spec: &Spec) -> villa::Result<Option<PathBuf>> {
    let Some(bundles) = &spec.bundles else {
        return Ok(None);
    };
    let arch = std::env::consts::ARCH;
    let from = bundles.join(arch);
    let sleipnir = eitri::fs::read(b2, from.join("sleipnir")).map_err(|e| {
        villa::Error::unavailable(format!(
            "no runner bundle for {arch} in {}: {} ({e})",
            bundles.display(),
            bundle::build_hint(Some(arch))
        ))
    })?;
    // the files of the one list (`runners::bundle`); the folder's name is the version that all of them give
    let loaded =
        bundle::load_blocking(b2, &from, arch, sleipnir).map_err(villa::Error::unavailable)?;
    let dir = spec.root.join("bin").join(bundle::version_of(&loaded));
    eitri::fs::create_dir_all(b2, &dir)
        .map_err(|e| villa::Error::io(format!("{}: {e}", dir.display())).with_source(e))?;
    for (file, bytes) in &loaded {
        let to = dir.join(file);
        if !eitri::fs::present(b2, &to) {
            put(b2, &to, bytes)?;
        }
    }
    Ok(Some(dir.join("sleipnir")))
}

/// BYTES at TO, executable, whole or not at all.
fn put(b: &saman::Blocking, to: &Path, bytes: &[u8]) -> villa::Result<()> {
    let part = to.with_extension("part");
    hlaup::write(b, &part, bytes)
        .map_err(|e| villa::Error::io(format!("{}: {e}", part.display())).with_source(e))?;
    eitri::rename_file(b, &part, to).map_err(|e| villa::Error::io(format!("{}: {e}", to.display())))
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
fn child_spec(cfg: &Config) -> villa::Result<draugr::Spec> {
    let exe = cfg
        .exe
        .clone()
        .ok_or_else(|| villa::Error::unavailable("the local runner has no installed sleipnir"))?;
    let mut args: Vec<std::ffi::OsString> = vec!["serve".into()];
    args.extend(cfg.to_args().into_iter().map(Into::into));
    Ok(draugr::Spec {
        program: exe,
        args,
        env: draugr::env::build(CHILD_ENV, &[], &[]),
        cwd: Some(cfg.root.clone()),
        stdin_null: false,
        pass_fds: Vec::new(),
        new_session: false,
    })
}

/// The runner process started for CFG at the hub's start (a setup message, which cannot await).
fn spawn_child(b: &saman::Blocking, cfg: &Config) -> villa::Result<Proc> {
    let started = draugr::spawn_now(b, child_spec(cfg)?);
    proc_of(started)
}

/// The runner process started again for CFG by the supervisor.
async fn spawn_child_again(cfg: &Config) -> villa::Result<Proc> {
    let started = draugr::spawn(child_spec(cfg)?).await;
    proc_of(started)
}

/// The pipes of the started runner process, as the link's channels.
fn proc_of(started: std::io::Result<draugr::Child>) -> villa::Result<Proc> {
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
/// runner thread and no GPU-probe library.
///
/// The reserve for the user and the role are the machine's, as for any runner: the queue sends them in the `machine`
/// frame before each `hello` (the role is `shared`, the keys the `jobs.sizing` keys of the machine `local`).
pub fn start(b: &saman::Blocking, queue: &Arc<Queue>, spec: Spec) -> villa::Result<()> {
    // the runner's folder exists whatever the spec says of bundles: its probe reads the disk it stands on
    eitri::fs::create_dir_all(b, &spec.root)
        .map_err(|e| villa::Error::io(format!("{}: {e}", spec.root.display())).with_source(e))?;
    let exe = install(b, &spec)?;
    let cfg = local_cfg(spec.root, queue.hub_id(), exe);
    let weak = Arc::downgrade(queue);
    let runner = RemoteRunner {
        name: LOCAL.into(),
        trust: RunnerTrust::Mine,
        accept: Accept::All,
        os: Os::Linux,
        arch: std::env::consts::ARCH.into(),
        grace_s: 600,
        image: None,
        role: MachineRole::Shared,
        // this machine's opt-ins are its own record's (`local_enabled`), given by the registry
        enabled: Default::default(),
    };
    // a registration made at the hub's start, before the owner takes any other message (it holds them all until the
    // queue is restored): a setup message, which the owner runs at once
    #[cfg(any(test, feature = "test-support"))]
    {
        if let Some(platform) = spec.platform {
            return double::start(queue, cfg, platform, spec.probe, runner);
        }
    }
    let first = spawn_child(b, &cfg)?;
    let session = Session::start(
        LOCAL,
        queue.link_of(LOCAL),
        first.channels,
        queue.route(),
        queue.link_events(),
    );
    queue.register_runner(runner, session);
    let mut first = Some(first.child);
    let child = saman::supervise::Supervised::new(
        "local-runner",
        saman::supervise::Policy::on_spawn(saman::supervise::Restart::Permanent),
    );
    let beat = child.beat().clone();
    // the queue keeps the task: its stop ends it ([`Queue::stop`]), and with it the process's pipes
    queue.keep_runner(crate::clock::spawn("runners:local-runner", async move {
        child
            .run(move || run_child(weak.clone(), cfg.clone(), first.take()))
            .await;
        // the runner is down for good (or the queue is gone): its beat stays, saying `down`, for the hub's end
        let _beat = beat;
        std::future::pending::<()>().await;
    }));
    Ok(())
}

/// The reserve for the user (MiB, threads) of the machine [`LOCAL`] in the `jobs.sizing` table SIZING reads now.
#[cfg(any(test, target_os = "linux"))]
pub(super) fn reserve_of(sizing: Option<&super::queue::SizingRead>) -> (Option<u64>, Option<u32>) {
    let user = sizing.map_or(serde_json::Value::Null, |read| read());
    match super::sizing_table::resolve(&user, None, LOCAL) {
        Ok((s, _)) => (s.reserve_mib, s.reserve_threads),
        Err(e) => {
            tracing::warn!("runners: {e}; the local runner keeps no reserve");
            (None, None)
        }
    }
}

/// The `serve` config of this machine's runner, in ROOT, for the hub HUB_ID, from the installed EXE.
fn local_cfg(root: PathBuf, hub_id: &str, exe: Option<PathBuf>) -> Config {
    Config {
        root,
        prefix: LOCAL.into(),
        hub_id: hub_id.into(),
        name: LOCAL.into(),
        watchdog: None,
        allow: Default::default(),
        io_pct: None,
        island: None,
        // this machine is the user's own: its image builds from the tree may reach the network when the hub sends them,
        // which it does only with the project's consent or this machine's grant (placement spec decision 2)
        features: vec!["*:build-net".into()],
        exe,
        light: true,
    }
}

/// One run of the runner process under the supervisor: the process FIRST started at the hub's start, or a new one on
/// a new session of the queue's runner [`LOCAL`]. Ends with the process; the queue's end is the loop's (`stop`).
///
/// A `serve` that was refused since another runner has this account is no crash: the run goes on, and the next process
/// starts when the user asks (`runner resume local`). It does not wait for the other one's end: that one may only start
/// again, and this hub would take its account.
async fn run_child(
    queue: Weak<Queue>,
    cfg: Config,
    mut first: Option<draugr::Child>,
) -> villa::Result<saman::supervise::Ended> {
    let gone = saman::supervise::Ended {
        normal: true,
        stop: true,
    };
    loop {
        let mut child = match first.take() {
            Some(c) => c,
            None => {
                let Some(q) = queue.upgrade().filter(|q| !q.is_stopped()) else {
                    return Ok(gone);
                };
                let next = spawn_child_again(&cfg).await?;
                let session = Session::start(
                    LOCAL,
                    q.link_of(LOCAL),
                    next.channels,
                    q.route(),
                    q.link_events(),
                );
                annall::done(q.set_session(LOCAL, session).await, "the local runner");
                next.child
            }
        };
        let status = child.wait().await;
        tracing::warn!(
            "runners: the local runner's serve ended ({status:?}): {}",
            child.stderr_tail()
        );
        let Some(q) = queue.upgrade().filter(|q| !q.is_stopped()) else {
            return Ok(gone);
        };
        let refused = matches!(
            status,
            Ok(Some(s)) if s.code() == Some(sleipnir::serve::account::TAKEN_RC)
        );
        if !refused {
            return Ok(saman::supervise::Ended {
                normal: matches!(status, Ok(Some(s)) if s.success()),
                stop: false,
            });
        }
        let asked = q.local_asked();
        // the wait may last for the hub's life: it does not keep the queue
        drop(q);
        asked.notified().await;
    }
}

#[cfg(test)]
mod install_tests;

#[cfg(test)]
mod tests {
    use super::super::queue::SizingRead;
    use super::*;

    // [D] (placement spec decision 2): this machine's runner serves with `*:build-net`, so an image build the hub sends
    // it (only with the project's consent or this machine's grant) reaches the network
    #[test]
    fn the_local_runner_serves_with_build_net() {
        let cfg = local_cfg(PathBuf::from("/r"), "hub", None);
        assert!(
            cfg.features.iter().any(|f| f == "*:build-net"),
            "{:?}",
            cfg.features
        );
    }

    // [D] (the runner of 2026-12-18 had no `drgnx-njosn`): the install puts every file of the bundle's list in the folder
    // that its version names, `drgnx-njosn` too, and another `drgnx-njosn` is another folder
    #[test]
    fn the_local_install_has_drgnx_njosn_and_a_folder_for_each_version() {
        saman::entry(|b| {
            let arch = std::env::consts::ARCH;
            let make = |njosn: &[u8]| {
                let dir = tempfile::tempdir().unwrap();
                let from = dir.path().join("bundles").join(arch);
                eitri::fs::create_dir_all(b, &from).unwrap();
                let px = format!("drgnx-px-{arch}-linux-musl");
                for (name, bytes) in [
                    ("sleipnir", &b"s"[..]),
                    ("drgnx-key", b"k"),
                    ("drgnx-njosn", njosn),
                    ("drgnx-view", b"v"),
                    (px.as_str(), b"p"),
                ] {
                    eitri::replace_file(b, &from.join(name), bytes).unwrap();
                }
                let spec = Spec {
                    root: dir.path().join("root"),
                    bundles: Some(dir.path().join("bundles")),
                    platform: None,
                    probe: Default::default(),
                };
                let sleipnir = install(b, &spec).unwrap().unwrap();
                let folder = sleipnir.parent().unwrap().to_path_buf();
                for name in [
                    "sleipnir",
                    "drgnx-key",
                    "drgnx-njosn",
                    "drgnx-view",
                    px.as_str(),
                ] {
                    assert!(eitri::fs::present(b, folder.join(name)), "{name}");
                }
                folder.file_name().unwrap().to_string_lossy().into_owned()
            };
            assert_ne!(
                make(b"one"),
                make(b"two"),
                "the folder is named by every file"
            );
        })
        .unwrap();
    }

    // [D] (audit A8): the install refuses a bundle folder that lacks a file of the list, names the file, and makes no folder
    #[test]
    fn the_local_install_refuses_a_bundle_that_lacks_a_listed_file() {
        saman::entry(|b| {
            let arch = std::env::consts::ARCH;
            let dir = tempfile::tempdir().unwrap();
            let from = dir.path().join("bundles").join(arch);
            eitri::fs::create_dir_all(b, &from).unwrap();
            for name in ["sleipnir", "drgnx-key", "drgnx-njosn", "drgnx-view"] {
                eitri::replace_file(b, &from.join(name), b"x").unwrap();
            }
            let spec = Spec {
                root: dir.path().join("root"),
                bundles: Some(dir.path().join("bundles")),
                platform: None,
                probe: Default::default(),
            };
            let e = install(b, &spec).unwrap_err().to_string();
            assert!(e.contains(&format!("drgnx-px-{arch}-linux-musl")), "{e}");
            assert!(
                !eitri::fs::present(b, dir.path().join("root/bin")),
                "a folder was made"
            );
        })
        .unwrap();
    }

    // the local runner's reserve for the user is the machine `local`'s `jobs.sizing` keys, and a changed value changes
    // what it serves with
    #[test]
    fn the_local_runner_reserve_is_the_setting_of_the_machine_local() {
        let table = |mib: u64| -> SizingRead {
            let v = serde_json::json!({"machine": {"local": {"reserve-mib": mib, "reserve-threads": 2}}});
            Arc::new(move || v.clone())
        };
        assert_eq!(reserve_of(None), (None, None));
        assert_eq!(reserve_of(Some(&table(2048))), (Some(2048), Some(2)));
        assert_eq!(reserve_of(Some(&table(4096))), (Some(4096), Some(2)));
        let other = serde_json::json!({"machine": {"desktop": {"reserve-mib": 2048}}});
        let other: SizingRead = Arc::new(move || other.clone());
        assert_eq!(reserve_of(Some(&other)), (None, None));
    }
}

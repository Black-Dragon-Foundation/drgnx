//! `serve` against a fake [`Platform`]: the protocol loop reaches the machine only through it (the platform split,
//! `docs/develop/sleipnir.md`, "Platforms").

use super::platform::{LaunchReq, Platform};
use super::*;
use crate::linux::reserve::Reservations;
use crate::linux::resize;
use crate::proto::{Facts, Missing};
use crate::sync::guard::{Df, GB, Why};
use crate::sync::register::Register;
use forseti::disk::{DiskItem, ItemKind};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// What the fake platform was asked, in order.
#[derive(Default)]
struct Calls {
    launched: Vec<(String, PathBuf)>,
    killed: Vec<String>,
    /// The jobs the ladder paused and let go on, in order.
    paused: Vec<String>,
    unpaused: Vec<String>,
    cleanups: usize,
    /// The thread each cleanup pass ran on, by name.
    cleanup_threads: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    /// The island set on (its CPUs) or off, in order.
    islands: Vec<Option<String>>,
    /// Each launched attempt's environment.
    envs: Vec<Vec<(String, String)>>,
    /// The runner folder's free bytes the fake's `df` says, of 1000 GB: one reading each, the last for good (none:
    /// 500 GB).
    disk_free: std::collections::VecDeque<u64>,
    /// Its `runner.conf`'s disk cap, GB.
    quota_gb: Option<u64>,
    /// The filesystems the fake's adapters read, the runner folder's first.
    fs: Vec<forseti::disk::FsReading>,
    /// The kind of storage it says it works on.
    storage: super::platform::Storage,
    /// What the fake's units command prints (none: it fails), and each command it was asked to run.
    units: Option<String>,
    listed: Vec<Vec<String>>,
    /// The command each launched attempt ran with, in order.
    commands: Vec<Vec<String>>,
}

struct Fake {
    runtime: PathBuf,
    calls: Rc<RefCell<Calls>>,
    /// The attempts' units the fake says are up.
    up: Up,
    /// The kernel's memory-pressure level, as a Mac's event would set it (none: the PSI ladder).
    pressure: Rc<Cell<Option<Level>>>,
}

impl Platform for Fake {
    fn machine(&self, now: u64, _limits: &Limits) -> io::Result<forseti::MachineState> {
        Ok(forseti::MachineState {
            name: "fake".into(),
            profile: Profile::Dedicated,
            now,
            boot_id: "fake-boot".into(),
            mem_total_mib: 32_768,
            mem_available_mib: 16_384,
            psi: Default::default(),
            disk_free_gb: 500,
            disk_total_gb: 1000,
            disk_unused_gib: 0,
            disk_health: Default::default(),
            on_ac: true,
            last_start: None,
            last_start_small: false,
            running: vec![],
            features: vec![],
            reachable: true,
            others: vec![],
            island: None,
        })
    }
    fn limits(&self, profile: Profile) -> Limits {
        Limits::for_profile(profile, 32_768, 8)
    }
    fn boot_id(&self) -> String {
        "fake-boot".into()
    }
    fn contract(&self) -> Result<Facts, Vec<Missing>> {
        Err(vec![Missing {
            what: "fake item".into(),
            fix: "nothing to do".into(),
        }])
    }
    fn survives_link(&self) -> bool {
        true
    }
    fn job_runner(&self) -> (Option<String>, Vec<String>) {
        (None, vec!["fake-feature".into()])
    }
    fn reservations(&self) -> Reservations {
        Reservations::at(&self.runtime)
    }
    fn start_time(&self, _pid: u32) -> io::Result<u64> {
        Ok(7)
    }
    fn current_mib(&self, _job: &str) -> Option<u64> {
        Some(10)
    }
    fn list_units(&self, _req: &LaunchReq, argv: &[String]) -> villa::Result<String> {
        let mut c = self.calls.borrow_mut();
        c.listed.push(argv.to_vec());
        c.units
            .clone()
            .ok_or_else(|| villa::Error::unavailable("the fake's units command fails"))
    }
    fn launch(&self, req: &LaunchReq) -> villa::Result<(String, u32)> {
        self.calls
            .borrow_mut()
            .commands
            .push(req.meta.spec.command.clone());
        let unit = format!("fake-{}", req.meta.r.job);
        self.calls
            .borrow_mut()
            .launched
            .push((req.meta.r.job.clone(), req.src.to_path_buf()));
        self.calls.borrow_mut().envs.push(req.env.to_vec());
        // what job-exec would leave: its log and its result
        crate::fsio::write(req.dir.join(LOG), b"hello from the fake\n").unwrap();
        ResultJson {
            verdict: Verdict::Pass,
            infra: None,
            counts: Default::default(),
            rows: vec![],
            failing: vec![],
            machine: "fake".into(),
            grant: req.meta.grant,
            wall_s: 0.0,
            cpu_s: 0.0,
            mem_peak_mib: 0,
            io_mib: 0,
            mem_overshoot_mib: None,
            peaks: vec![],
            disturbed: false,
            log: String::new(),
        }
        .write(req.dir)
        .unwrap();
        self.up.borrow_mut().insert(unit.clone());
        Ok((unit, 4242))
    }
    fn active(&self, unit: &str) -> bool {
        self.up.borrow().contains(unit)
    }
    fn kill(&self, id: &str) -> villa::Result<()> {
        self.calls.borrow_mut().killed.push(id.to_string());
        Ok(())
    }
    fn pause(&self, id: &str) -> villa::Result<()> {
        self.calls.borrow_mut().paused.push(id.to_string());
        Ok(())
    }
    fn unpause(&self, id: &str) -> villa::Result<()> {
        self.calls.borrow_mut().unpaused.push(id.to_string());
        Ok(())
    }
    fn grow_candidate(&self, _id: &str, _cap_mib: u64, _max_mib: u64) -> Option<resize::Sized> {
        None
    }
    fn resize(&self, _r: &resize::Resize) -> villa::Result<()> {
        Ok(())
    }
    fn weight_unit(&self, _id: &str) -> Option<String> {
        None
    }
    fn set_weight(&self, _unit: &str, _w: u32) -> villa::Result<()> {
        Ok(())
    }
    fn hand_key(&self, _dir: &Path, _name: &str, _value: &[u8]) -> io::Result<()> {
        Err(io::ErrorKind::NotFound.into())
    }
    fn island_check(&self, _island: &str) -> villa::Result<()> {
        Ok(())
    }
    fn island(&self, on: Option<&str>) -> villa::Result<()> {
        self.calls.borrow_mut().islands.push(on.map(str::to_string));
        Ok(())
    }
    fn cleanup_pass(&self, _root: &Path, _owner: &cleanup::Owner) -> Box<dyn FnOnce() + Send> {
        let mut c = self.calls.borrow_mut();
        c.cleanups += 1;
        let threads = c.cleanup_threads.clone();
        Box::new(move || {
            let name = std::thread::current().name().unwrap_or("").to_string();
            saman::lock(&threads).push(name);
        })
    }
    fn pressure(&self) -> Option<Level> {
        self.pressure.get()
    }
    fn df(&self, _root: &Path) -> io::Result<Df> {
        let mut c = self.calls.borrow_mut();
        let avail = if c.disk_free.len() > 1 {
            c.disk_free.pop_front()
        } else {
            c.disk_free.front().copied()
        };
        Ok(Df {
            total: 1000 * GB,
            avail: avail.unwrap_or(500 * GB),
        })
    }
    fn btrfs_unallocated(&self, _root: &Path) -> Option<u64> {
        Some(3 * GB)
    }
    fn disk_quota_gb(&self) -> Option<u64> {
        self.calls.borrow().quota_gb
    }
    fn fs_readings(&self, _roots: &[PathBuf]) -> Vec<forseti::disk::FsReading> {
        self.calls.borrow().fs.clone()
    }
    fn storage(&self) -> super::platform::Storage {
        self.calls.borrow().storage
    }
}

/// What `serve` wrote, shared with the test.
#[derive(Clone, Default)]
struct Out(Rc<RefCell<Vec<u8>>>);

impl Write for Out {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Out {
    /// The frames written since the last call.
    fn take(&self) -> Vec<Frame> {
        let bytes = std::mem::take(&mut *self.0.borrow_mut());
        let mut r = FrameReader::new(&bytes[..]);
        let mut v = vec![];
        while let Some(f) = r.read().unwrap() {
            v.push(f);
        }
        v
    }
}

/// The units the fake says are up, shared with the test.
type Up = Rc<RefCell<BTreeSet<String>>>;

fn serve(d: &Path) -> (Serve<Out>, Out, Rc<RefCell<Calls>>, Up) {
    serve_with(d, Profile::Dedicated, Rc::default())
}

/// [`serve`] as PROFILE, with the fake's memory-pressure level shared with the test.
fn serve_with(
    d: &Path,
    profile: Profile,
    pressure: Rc<Cell<Option<Level>>>,
) -> (Serve<Out>, Out, Rc<RefCell<Calls>>, Up) {
    serve_reserving(d, profile, pressure, None)
}

/// [`serve_with`], with `--reserve-mib`.
fn serve_reserving(
    d: &Path,
    profile: Profile,
    pressure: Rc<Cell<Option<Level>>>,
    reserve_mib: Option<u64>,
) -> (Serve<Out>, Out, Rc<RefCell<Calls>>, Up) {
    serve_full(d, profile, pressure, reserve_mib, None)
}

/// A dedicated [`serve`] with `--island ISLAND`.
fn serve_island(d: &Path, island: &str) -> (Serve<Out>, Out, Rc<RefCell<Calls>>, Up) {
    serve_full(d, Profile::Dedicated, Rc::default(), None, Some(island))
}

/// [`serve_reserving`], with `--island`.
fn serve_full(
    d: &Path,
    profile: Profile,
    pressure: Rc<Cell<Option<Level>>>,
    reserve_mib: Option<u64>,
    island: Option<&str>,
) -> (Serve<Out>, Out, Rc<RefCell<Calls>>, Up) {
    serve_up(
        d,
        profile,
        pressure,
        reserve_mib,
        island,
        Rc::new(RefCell::new(BTreeSet::new())),
    )
}

/// [`serve_full`] over the attempt units UP says are running: a `serve` started again beside what an earlier one left.
fn serve_up(
    d: &Path,
    profile: Profile,
    pressure: Rc<Cell<Option<Level>>>,
    reserve_mib: Option<u64>,
    island: Option<&str>,
    up: Up,
) -> (Serve<Out>, Out, Rc<RefCell<Calls>>, Up) {
    try_serve_up(d, profile, pressure, reserve_mib, island, up).unwrap()
}

/// A started `serve`, its output, the fake platform's calls and the fake's state.
type Started = (Serve<Out>, Out, Rc<RefCell<Calls>>, Up);

/// [`serve_up`], as the `Result` of starting.
fn try_serve_up(
    d: &Path,
    profile: Profile,
    pressure: Rc<Cell<Option<Level>>>,
    reserve_mib: Option<u64>,
    island: Option<&str>,
    up: Up,
) -> villa::Result<Started> {
    try_serve_as(d, profile, pressure, reserve_mib, island, up, |_| {})
}

/// [`try_serve_up`], with TWEAK applied to the config before it starts (a light runner, its binary, its scheduler).
fn try_serve_as(
    d: &Path,
    profile: Profile,
    pressure: Rc<Cell<Option<Level>>>,
    reserve_mib: Option<u64>,
    island: Option<&str>,
    up: Up,
    tweak: impl FnOnce(&mut Config),
) -> villa::Result<Started> {
    let calls = Rc::new(RefCell::new(Calls::default()));
    let runtime = d.join("run");
    fs::create_dir_all(&runtime).unwrap();
    let fake = Fake {
        runtime,
        calls: calls.clone(),
        up: up.clone(),
        pressure,
    };
    let mut cfg = Config {
        root: d.join("root"),
        prefix: "t".into(),
        hub_id: "hubA".into(),
        profile,
        name: "fake".into(),
        watchdog: None,
        allow: Default::default(),
        reserve_mib,
        io_pct: None,
        island: island.map(str::to_string),
        features: vec![],
        exe: None,
        scheduler: None,
        light: false,
    };
    tweak(&mut cfg);
    let out = Out::default();
    let s = Serve::with_platform(cfg, out.clone(), Box::new(fake))?;
    Ok((s, out, calls, up))
}

/// [D] (container-git-reset-org-folder: git climbing out of a cache reset the org folder) A runner folder inside a
/// git work tree is refused when `serve` starts, naming the work tree; the same folder elsewhere starts.
#[test]
fn a_runner_root_inside_a_git_tree_is_refused() {
    let d = tempfile::tempdir().unwrap();
    fs::create_dir_all(d.path().join(".git")).unwrap();
    let up = Rc::new(RefCell::new(BTreeSet::new()));
    let Err(e) = try_serve_up(d.path(), Profile::Dedicated, Rc::default(), None, None, up) else {
        panic!("a runner folder in a git work tree started");
    };
    let e = e.to_string();
    assert!(
        e.contains("git work tree") && e.contains(&d.path().display().to_string()),
        "{e}"
    );
    let clean = tempfile::tempdir().unwrap();
    let up = Rc::new(RefCell::new(BTreeSet::new()));
    assert!(
        try_serve_up(
            clean.path(),
            Profile::Dedicated,
            Rc::default(),
            None,
            None,
            up
        )
        .is_ok()
    );
}

fn jr() -> JobRef {
    JobRef {
        job: "j1".into(),
        attempt: 1,
        nonce: crate::proto::Nonce([1; 16]),
    }
}

/// [D] pure (Review 22, blocker 2): what is in use names the caches a running attempt mounts (shared and private), so
/// the disk guard never trims one under a build
#[test]
fn the_live_ids_name_the_caches_a_running_attempt_mounts() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, _, _, _) = serve(d.path());
    let cache = |name: &str, sharing| forseti::CacheSpec {
        name: name.into(),
        inside: format!("/{name}"),
        kind: None,
        sharing,
        budget_gib: Some(1),
        env: vec![],
        readonly_env: vec![],
    };
    let mut spec = tests_spec();
    spec.derived.caches = vec![
        cache("cargo-home", forseti::Sharing::Shared),
        cache("dnf", forseti::Sharing::Private),
    ];
    let meta = attempts::Meta {
        hub_id: "hubA".into(),
        r: jr(),
        spec: spec.clone(),
        priority: forseti::Priority::P3,
        grant: forseti::Grant {
            cores: 1,
            mem_cap_mib: 256,
            reserve_mib: 128,
        },
        expected: None,
        bundle: String::new(),
        unit: None,
        admitted: 0,
        started: None,
        input_key: String::new(),
        slot: None,
    };
    let dir = attempts::dir(&d.path().join("root"), "j1", 1);
    s.live.insert(("j1".into(), 1), Live::new(dir, meta));
    let want = crate::sync::cache::item_ids(
        spec.project.as_str(),
        spec.trust,
        spec.role,
        "j1.1",
        &spec
            .derived
            .caches
            .iter()
            .map(crate::sync::cache::SuiteCache::from)
            .collect::<Vec<_>>(),
    );
    assert_eq!(want.len(), 2, "{want:?}");
    let ids = s.live_ids();
    for id in &want {
        assert!(ids.contains(id), "{id} is not kept: {ids:?}");
    }
}

/// [D] hello answers from the platform: its boot id, whether attempts outlive the link, and the contract's missing
/// items; the probe sends the platform's job-runner features.
#[test]
fn hello_and_probe_come_from_the_platform() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, out, _, _) = serve(d.path());
    assert!(
        s.handle(Frame::Hello {
            version: PROTO_VERSION,
            hub_id: "hubA".into()
        }) == Next::Go
    );
    let frames = out.take();
    let Some(Frame::HelloOk {
        boot_id,
        linger,
        missing,
        ..
    }) = frames.first()
    else {
        panic!("no hello-ok: {frames:?}");
    };
    assert_eq!(boot_id, "fake-boot");
    assert!(*linger);
    assert_eq!(missing[0].what, "fake item");
    assert!(s.handle(Frame::Probe) == Next::Go);
    let frames = out.take();
    let Some(Frame::ProbeResult { features, .. }) = frames.first() else {
        panic!("no probe-result: {frames:?}");
    };
    assert_eq!(features, &vec!["fake-feature".to_string()]);
}

/// [D] The probe and every ready say the memory the machine has available, so the hub can tell a user whose floor and
/// reserve leave no room for jobs; a workstation's `--reserve-mib` is the reserve the budget takes.
#[test]
fn the_available_memory_and_the_set_reserve_reach_the_hub() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, out, _, _) =
        serve_reserving(d.path(), Profile::Workstation, Rc::default(), Some(1024));
    assert!(
        s.handle(Frame::Hello {
            version: PROTO_VERSION,
            hub_id: "hubA".into()
        }) == Next::Go
    );
    out.take();
    assert!(s.handle(Frame::Probe) == Next::Go);
    let frames = out.take();
    let Some(Frame::ProbeResult {
        mem_available_mib, ..
    }) = frames.first()
    else {
        panic!("no probe-result: {frames:?}");
    };
    assert_eq!(*mem_available_mib, 16_384);
    assert!(s.ready() == Next::Go);
    let frames = out.take();
    let Some(Frame::Ready {
        free_mib,
        mem_available_mib,
        ..
    }) = frames.first()
    else {
        panic!("no ready: {frames:?}");
    };
    assert_eq!(*mem_available_mib, 16_384);
    assert_eq!(*free_mib, 16_384 - 1536 - 1024);
}

/// A workstation `serve` on the fake, with TWEAK applied to its config.
fn serve_tweaked(d: &Path, tweak: impl FnOnce(&mut Config)) -> (Serve<Out>, Out) {
    let up = Rc::new(RefCell::new(BTreeSet::new()));
    let (s, out, _, _) = try_serve_as(
        d,
        Profile::Workstation,
        Rc::default(),
        None,
        None,
        up,
        tweak,
    )
    .unwrap();
    (s, out)
}

/// A heavy job's offer, as the hub's `offer` frame.
fn heavy_offer() -> Frame {
    let mut spec = super::tests_spec();
    spec.weight = forseti::Weight::Heavy;
    Frame::Offer {
        r: jr(),
        spec: Box::new(spec),
        priority: forseti::Priority::P3,
        expected: None,
        input_key: String::new(),
        grant_hint: None,
    }
}

/// [D] A light `serve` (the hub's own machine) takes the laptop's rules: its `ready` counts the user's 2 GiB out of the
/// memory, and a heavy offer is refused for the mode, where the same offer to an ordinary workstation is admitted.
#[test]
fn a_light_serve_holds_heavy_jobs_and_keeps_the_users_reserve() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, out) = serve_tweaked(d.path(), |c| c.light = true);
    hello(&mut s);
    out.take();
    assert!(s.ready() == Next::Go);
    let Some(Frame::Ready { free_mib, .. }) = out.take().into_iter().next() else {
        panic!("no ready");
    };
    assert_eq!(free_mib, 16_384 - 1536 - forseti::LIGHT_RESERVE_MIB as i64);
    s.handle(heavy_offer());
    let frames = out.take();
    assert!(
        frames.iter().any(|f| matches!(
            f,
            Frame::Refuse {
                reason: Some(forseti::WaitReason::Mode),
                ..
            }
        )),
        "{frames:?}"
    );

    let other = tempfile::tempdir().unwrap();
    let (mut s, out) = serve_tweaked(other.path(), |_| {});
    hello(&mut s);
    out.take();
    s.handle(heavy_offer());
    let frames = out.take();
    assert!(
        frames.iter().any(|f| matches!(f, Frame::Admit { .. })),
        "{frames:?}"
    );
}

/// [D] The hub's `rules` change a light `serve`'s admission from the next offer: the laptop-only mode's end lets the
/// heavy offer in, and the battery switch and the per-job ceiling reach its limits; another runner ignores them.
#[test]
fn rules_change_a_light_serves_admission_and_no_others() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, out) = serve_tweaked(d.path(), |c| c.light = true);
    hello(&mut s);
    assert!(
        s.handle(Frame::Rules {
            battery_ok: true,
            heavy_until: Some(now_s() + 3600),
            max_job_mib: Some(8192),
        }) == Next::Go
    );
    assert_eq!(
        (
            s.limits.no_jobs_on_battery,
            s.limits.max_job_mib,
            s.limits.light_only
        ),
        (false, Some(8192), true)
    );
    out.take();
    s.handle(heavy_offer());
    let frames = out.take();
    assert!(
        frames.iter().any(|f| matches!(f, Frame::Admit { .. })),
        "{frames:?}"
    );
    assert!(
        s.handle(Frame::Rules {
            battery_ok: false,
            heavy_until: None,
            max_job_mib: None,
        }) == Next::Go
    );
    assert_eq!(
        (s.limits.no_jobs_on_battery, s.limits.max_job_mib),
        (true, None)
    );

    let other = tempfile::tempdir().unwrap();
    let (mut s, _) = serve_tweaked(other.path(), |_| {});
    hello(&mut s);
    let before = s.limits;
    s.handle(Frame::Rules {
        battery_ok: true,
        heavy_until: Some(now_s() + 3600),
        max_job_mib: Some(8192),
    });
    assert_eq!(s.limits, before);
}

/// [D] The hub's own machine runs two schedulers on one disk, the in-place jobs' and this `serve`'s: a named one keeps its
/// own reservations apart from the default's; the binary it runs from (the installed bundle, not the hub) names its bundle.
#[test]
fn a_serve_with_its_own_scheduler_and_binary_keeps_them() {
    let d = tempfile::tempdir().unwrap();
    let exe = d.path().join("root/bin/b1/sleipnir");
    let (s, _) = serve_tweaked(d.path(), |c| {
        c.scheduler = Some("drgnx-hub-runner".into());
        c.exe = Some(exe.clone());
    });
    assert_eq!(s.scheduler, "drgnx-hub-runner");
    assert_ne!(s.scheduler, "drgnx-hub");
    assert_eq!(s.bundle, "b1");
    let plain = tempfile::tempdir().unwrap();
    let (s, _) = serve_tweaked(plain.path(), |_| {});
    assert_eq!(s.scheduler, "drgnx-hubA");
}

/// [D] An attempt from offer to finished through the platform: admitted on its machine, launched by it (on the
/// attempt's own empty source), its log and result pumped once the platform says its unit is down; a cancel of a
/// started attempt is the platform's kill.
#[test]
fn an_attempt_runs_through_the_platform() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, out, calls, up) = serve(d.path());
    s.handle(Frame::Hello {
        version: PROTO_VERSION,
        hub_id: "hubA".into(),
    });
    out.take();
    s.handle(Frame::Offer {
        r: jr(),
        spec: Box::new(super::tests_spec()),
        priority: forseti::Priority::P3,
        expected: None,
        input_key: String::new(),
        grant_hint: None,
    });
    let frames = out.take();
    assert!(
        matches!(frames.first(), Some(Frame::Admit { .. })),
        "{frames:?}"
    );
    s.handle(Frame::Start {
        r: jr(),
        image: Some("img".into()),
        env: vec![],
        net_hosts: vec![],
        pins: vec![],
        parser: String::new(),
    });
    let frames = out.take();
    assert!(
        matches!(frames.first(), Some(Frame::Started { unit, .. }) if unit == "fake-j1"),
        "{frames:?}"
    );
    let dir = attempts::dir(&d.path().join("root"), "j1", 1);
    assert_eq!(
        calls.borrow().launched,
        vec![("j1".to_string(), dir.join("src"))]
    );
    // a cancel while it runs is the platform's kill, after the reason is written
    s.handle(Frame::Cancel { r: jr() });
    assert_eq!(calls.borrow().killed, vec!["j1".to_string()]);
    // the unit is down: the poll that checks units (tick's, every READY_EVERY) pumps the log, then finished; the
    // ended attempt's cleanup goes through the platform
    up.borrow_mut().clear();
    assert_eq!(s.pump(&("j1".to_string(), 1), true), Ok(true));
    s.cleanup();
    let frames = out.take();
    assert!(
        frames.iter().any(|f| matches!(f, Frame::Log { .. })),
        "{frames:?}"
    );
    assert!(
        frames.iter().any(|f| matches!(f, Frame::Finished { .. })),
        "{frames:?}"
    );
    assert!(calls.borrow().cleanups >= 1);
}

// [D] (the org hub, 2026-11-28 06:10 and 06:21: the desktop's link lost for "no frame for 45 s" at load 33): the
// cleanup pass (`podman ps`, the unit and slice lists, the removals, each up to 30 s on a busy machine) runs on a thread
// of its own, never in the loop that sends the pings; a second pass asked for while one runs waits for its end
#[test]
fn the_cleanup_pass_runs_off_the_protocol_loop() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, _out, calls, _up) = serve(d.path());
    let (tx, rx) = mpsc::channel();
    s.events = Some(tx);
    s.cleanup();
    s.cleanup();
    let threads = calls.borrow().cleanup_threads.clone();
    assert!(matches!(rx.recv().unwrap(), Event::Cleaned));
    assert_eq!(
        *saman::lock(&threads),
        vec!["serve-cleanup".to_string()],
        "one pass, on its own thread"
    );
    s.cleaned();
    assert!(matches!(rx.recv().unwrap(), Event::Cleaned));
    s.cleaned();
    assert_eq!(
        saman::lock(&threads).len(),
        2,
        "the pass asked for meanwhile ran after"
    );
    assert!(rx.try_recv().is_err(), "and no third");
}

/// Offers `jr()` and answers its admit, with the units command ARGV asked for before `start`.
fn offered_with_units(s: &mut Serve<Out>, out: &Out, argv: Option<Vec<String>>) {
    s.handle(Frame::Hello {
        version: PROTO_VERSION,
        hub_id: "hubA".into(),
    });
    out.take();
    s.handle(Frame::Offer {
        r: jr(),
        spec: Box::new(super::tests_spec()),
        priority: forseti::Priority::P3,
        expected: None,
        input_key: String::new(),
        grant_hint: None,
    });
    out.take();
    if let Some(argv) = argv {
        s.handle(Frame::UnitsAsk { r: jr(), argv });
    }
    s.handle(Frame::Start {
        r: jr(),
        image: Some("img".into()),
        env: vec![],
        net_hosts: vec![],
        pins: vec![],
        parser: String::new(),
    });
}

/// [D] A stage that keeps pass records per unit: `start` lists the units through the platform and sends `units`, and
/// the attempt waits; the hub's plan then launches it with the plan's command, not the job's own.
#[test]
fn a_units_plan_replaces_the_command_and_launches() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, out, calls, _) = serve(d.path());
    calls.borrow_mut().units = Some("a crates/a\n".into());
    offered_with_units(&mut s, &out, Some(vec!["list".into()]));
    let frames = out.take();
    assert!(
        matches!(frames.as_slice(), [Frame::Units { text, err: None, .. }] if text == "a crates/a\n"),
        "{frames:?}"
    );
    assert_eq!(calls.borrow().listed, vec![vec!["list".to_string()]]);
    assert!(calls.borrow().launched.is_empty(), "it waits for the plan");
    s.handle(Frame::UnitsPlan {
        r: jr(),
        argv: Some(vec!["only".into(), "a".into()]),
        skip: false,
    });
    let frames = out.take();
    assert!(
        matches!(frames.first(), Some(Frame::Started { .. })),
        "{frames:?}"
    );
    assert_eq!(
        calls.borrow().commands,
        vec![vec!["only".to_string(), "a".to_string()]]
    );
}

/// [D] A plan that says `skip` runs nothing: the attempt ends with a pass and no launch.
#[test]
fn a_skipped_plan_passes_without_running() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, out, calls, _) = serve(d.path());
    calls.borrow_mut().units = Some(String::new());
    offered_with_units(&mut s, &out, Some(vec!["list".into()]));
    out.take();
    s.handle(Frame::UnitsPlan {
        r: jr(),
        argv: None,
        skip: true,
    });
    assert!(calls.borrow().launched.is_empty());
    let result =
        crate::linux::result::ResultJson::read(&attempts::dir(&d.path().join("root"), "j1", 1))
            .unwrap();
    assert_eq!(result.verdict, Verdict::Pass);
}

/// [D] A listing that fails says so (`err`), and a plan of none runs the job as it is; an attempt with no units
/// command starts at once; an empty command is answered with empty text and no platform call.
#[test]
fn a_failed_listing_or_no_plan_runs_the_job_whole() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, out, calls, _) = serve(d.path());
    offered_with_units(&mut s, &out, Some(vec!["list".into()]));
    let frames = out.take();
    assert!(
        matches!(frames.as_slice(), [Frame::Units { err: Some(_), .. }]),
        "{frames:?}"
    );
    s.handle(Frame::UnitsPlan {
        r: jr(),
        argv: None,
        skip: false,
    });
    assert!(matches!(out.take().first(), Some(Frame::Started { .. })));
    assert_eq!(calls.borrow().commands, vec![super::tests_spec().command]);
    let d2 = tempfile::tempdir().unwrap();
    let (mut s2, out2, calls2, _) = serve(d2.path());
    offered_with_units(&mut s2, &out2, Some(vec![]));
    let frames = out2.take();
    assert!(
        matches!(frames.as_slice(), [Frame::Units { text, err: None, .. }] if text.is_empty()),
        "{frames:?}"
    );
    assert!(calls2.borrow().listed.is_empty());
}

/// [D] The cleanup runs every ten minutes from the serve loop's tick, besides `serve`'s start and every job's end, so
/// an orphan container never outlives ten minutes plus its sweep (the clock: the last cleanup's time, backdated).
#[test]
fn the_cleanup_runs_every_ten_minutes() {
    // time is the test's: the loop's clock reads this one, an hour past its origin, so a reading can be backdated
    let clock = stund::Manual::default();
    clock.advance(Duration::from_secs(3600));
    let _clock = clock.on_this_thread();
    let d = tempfile::tempdir().unwrap();
    let (mut s, out, calls, _) = serve(d.path());
    s.handle(Frame::Hello {
        version: PROTO_VERSION,
        hub_id: "hubA".into(),
    });
    out.take();
    let before = calls.borrow().cleanups;
    assert!(s.tick() == Next::Go);
    assert_eq!(calls.borrow().cleanups, before, "not before ten minutes");
    // backdated from the loop's own last-cleanup reading, on the test's clock
    let base = s.last_cleanup;
    s.last_cleanup = base - CLEANUP_EVERY + Duration::from_secs(5);
    assert!(s.tick() == Next::Go);
    assert_eq!(calls.borrow().cleanups, before, "five seconds early");
    s.last_cleanup = base - CLEANUP_EVERY;
    assert!(s.tick() == Next::Go);
    assert_eq!(calls.borrow().cleanups, before + 1);
    assert!(s.tick() == Next::Go);
    assert_eq!(
        calls.borrow().cleanups,
        before + 1,
        "the timer starts again"
    );
    assert_eq!(CLEANUP_EVERY, Duration::from_secs(600));
}

fn offer(s: &mut Serve<Out>) {
    s.handle(Frame::Offer {
        r: jr(),
        spec: Box::new(super::tests_spec()),
        priority: forseti::Priority::P3,
        expected: None,
        input_key: String::new(),
        grant_hint: None,
    });
}

/// [D] A platform with its own memory-pressure event (a Mac's) sets the ladder: at warn no offer is admitted; at
/// critical a workstation's running attempt is evicted (requeued, no strike), never killed as the runner's fault.
#[test]
fn the_platforms_pressure_event_sets_the_ladder() {
    let d = tempfile::tempdir().unwrap();
    let pressure = Rc::new(Cell::new(Some(Level::Normal)));
    let (mut s, out, calls, _) = serve_with(d.path(), Profile::Workstation, pressure.clone());
    s.handle(Frame::Hello {
        version: PROTO_VERSION,
        hub_id: "hubA".into(),
    });
    pressure.set(Some(Level::Tight));
    s.ready();
    out.take();
    offer(&mut s);
    let frames = out.take();
    assert!(
        matches!(frames.first(), Some(Frame::Refuse { .. })),
        "{frames:?}"
    );
    pressure.set(Some(Level::Normal));
    s.ready();
    out.take();
    offer(&mut s);
    assert!(matches!(out.take().first(), Some(Frame::Admit { .. })));
    s.handle(Frame::Start {
        r: jr(),
        image: Some("img".into()),
        env: vec![],
        net_hosts: vec![],
        pins: vec![],
        parser: String::new(),
    });
    pressure.set(Some(Level::Danger));
    s.ready();
    assert_eq!(calls.borrow().killed, vec!["j1".to_string()]);
    let dir = attempts::dir(&d.path().join("root"), "j1", 1);
    assert_eq!(
        crate::linux::jobexec::read_kill_reason(&dir).as_deref(),
        Some(crate::linux::jobexec::EVICTED)
    );
}

/// Offers timing job ID (attempt 1) to S.
fn offer_timing(s: &mut Serve<Out>, id: &str) -> JobRef {
    let r = JobRef {
        job: id.into(),
        ..jr()
    };
    let mut spec = super::tests_spec();
    spec.lane = forseti::Lane::Timing { pinned: Some(0) };
    s.handle(Frame::Offer {
        r: r.clone(),
        spec: Box::new(spec),
        priority: forseti::Priority::P3,
        expected: None,
        input_key: String::new(),
        grant_hint: None,
    });
    r
}

/// [D] (design §5.6) A timing attempt takes the island before it starts (work moves to the rest) and knows it
/// (`DRGNX_PERF_ISLAND`); a second waits `IslandBusy` while it runs; at its end the work gets every CPU again.
#[test]
fn the_work_slice_moves_off_the_island_and_back() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, out, calls, up) = serve_island(d.path(), "0-5,12-17");
    s.handle(Frame::Hello {
        version: PROTO_VERSION,
        hub_id: "hubA".into(),
    });
    out.take();
    calls.borrow_mut().islands.clear();
    let r = offer_timing(&mut s, "t1");
    s.handle(Frame::Start {
        r: r.clone(),
        image: Some("img".into()),
        env: vec![],
        net_hosts: vec![],
        pins: vec![],
        parser: String::new(),
    });
    assert_eq!(calls.borrow().islands, vec![Some("0-5,12-17".to_string())]);
    assert!(
        calls.borrow().envs[0].contains(&("DRGNX_PERF_ISLAND".into(), "0-5,12-17".into())),
        "{:?}",
        calls.borrow().envs
    );
    out.take();
    offer_timing(&mut s, "t2");
    let frames = out.take();
    assert!(
        matches!(
            frames.first(),
            Some(Frame::Refuse {
                reason: Some(forseti::WaitReason::IslandBusy),
                ..
            })
        ),
        "{frames:?}"
    );
    up.borrow_mut().clear();
    assert_eq!(s.pump(&("t1".to_string(), 1), true), Ok(true));
    assert!(s.tick() == Next::Go);
    assert_eq!(
        calls.borrow().islands,
        vec![Some("0-5,12-17".to_string()), None]
    );
}

/// [D] (design §5.6, plan risk 4) `serve` killed mid-timing: at its next start, with the timing job gone, the work
/// slice gets every CPU back before anything else.
#[test]
fn a_restart_restores_the_work_slices_cpus() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, out, calls, up) = serve_island(d.path(), "0-5,12-17");
    s.handle(Frame::Hello {
        version: PROTO_VERSION,
        hub_id: "hubA".into(),
    });
    out.take();
    let r = offer_timing(&mut s, "t1");
    s.handle(Frame::Start {
        r,
        image: Some("img".into()),
        env: vec![],
        net_hosts: vec![],
        pins: vec![],
        parser: String::new(),
    });
    assert_eq!(
        calls.borrow().islands.last(),
        Some(&Some("0-5,12-17".to_string()))
    );
    // killed: nothing of it runs on, and the job went with it
    drop(s);
    up.borrow_mut().clear();
    let (_s2, _, calls2, _) = serve_island(d.path(), "0-5,12-17");
    assert_eq!(calls2.borrow().islands, vec![None]);
}

/// [D] (mem-guard.sh's resume) The ladder lets paused jobs go on one per tick, the oldest paused first (not the first
/// by name), after three calm ticks; while the pressure holds nothing resumes.
#[test]
fn the_ladder_resumes_one_paused_job_per_tick_oldest_first() {
    let d = tempfile::tempdir().unwrap();
    let pressure = Rc::new(Cell::new(Some(Level::Pressure)));
    let (mut s, _, calls, _) = serve_with(d.path(), Profile::Dedicated, pressure.clone());
    s.paused = vec!["zed".into(), "amy".into()];
    s.ready();
    s.ready();
    s.ready();
    assert!(calls.borrow().unpaused.is_empty(), "under pressure");
    pressure.set(Some(Level::Normal));
    s.ready();
    s.ready();
    assert!(calls.borrow().unpaused.is_empty(), "two calm ticks");
    s.ready();
    assert_eq!(calls.borrow().unpaused, ["zed"]);
    s.ready();
    assert_eq!(calls.borrow().unpaused, ["zed", "amy"]);
    assert!(s.paused.is_empty());
}

/// [D] A `serve` that stops lets what it paused go on, and a `serve` that starts lets go on what an earlier one left
/// paused (its attempt's `disturbed` mark says `paused`): a frozen job never waits for a ladder that is gone.
#[test]
fn serve_start_resumes_what_was_paused() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, out, calls, up) = serve(d.path());
    s.handle(Frame::Hello {
        version: PROTO_VERSION,
        hub_id: "hubA".into(),
    });
    out.take();
    offer(&mut s);
    s.handle(Frame::Start {
        r: jr(),
        image: Some("img".into()),
        env: vec![],
        net_hosts: vec![],
        pins: vec![],
        parser: String::new(),
    });
    // still running: no result yet, its unit up; the ladder had paused it, then this serve was killed
    let dir = attempts::dir(&d.path().join("root"), "j1", 1);
    fs::remove_file(dir.join(crate::linux::result::RESULT)).unwrap();
    crate::linux::jobexec::disturbed(&dir, "paused").unwrap();
    s.paused = vec!["j9".into()];
    drop(s);
    assert_eq!(calls.borrow().unpaused, ["j9"], "a stop lets its pauses go");
    let (_s2, _, calls2, _) = serve_up(d.path(), Profile::Dedicated, Rc::default(), None, None, up);
    assert_eq!(
        calls2.borrow().unpaused,
        ["j1"],
        "a start lets the left one go"
    );
}

/// Item REL of KIND, last used at LAST_USED (epoch seconds), made under the runner folder of D and registered.
fn put(d: &Path, rel: &str, kind: ItemKind, last_used: u64) {
    let root = d.join("root");
    fs::create_dir_all(root.join(rel)).unwrap();
    crate::fsio::write(root.join(rel).join("f"), b"bytes").unwrap();
    let item = DiskItem {
        id: rel.into(),
        kind,
        owner: "p".into(),
        machine: String::new(),
        bytes: GB,
        last_used,
        created: last_used,
        name: None,
        budget_bytes: None,
        trust: forseti::JobTrust::Private,
    };
    Register::open(&root)
        .unwrap()
        .add(item, Path::new(rel))
        .unwrap();
}

fn hello(s: &mut Serve<Out>) {
    s.handle(Frame::Hello {
        version: PROTO_VERSION,
        hub_id: "hubA".into(),
    });
}

/// [D] §4.8: below the evict floor the guard runs before an admission (the old artifact goes, then the job is
/// admitted), and from the loop's tick every ten minutes; the admitted job's folder is in use and stays.
#[test]
fn serve_runs_the_guard_before_admission_and_every_ten_minutes() {
    let clock = stund::Manual::default();
    clock.advance(Duration::from_secs(3600));
    let _clock = clock.on_this_thread();
    let d = tempfile::tempdir().unwrap();
    let (mut s, out, calls, _) = serve(d.path());
    hello(&mut s);
    out.take();
    let root = d.path().join("root");
    put(d.path(), "artifacts/old", ItemKind::Artifact, 0);
    calls.borrow_mut().disk_free = [50 * GB].into();
    offer(&mut s);
    let frames = out.take();
    assert!(!root.join("artifacts/old").exists(), "the pass ran first");
    assert!(
        frames
            .iter()
            .any(|f| matches!(f, Frame::Evicted { order: None, done }
            if done.iter().any(|e| e.id == "artifacts/old" && e.refused.is_none()))),
        "{frames:?}"
    );
    assert!(
        matches!(frames.last(), Some(Frame::Admit { .. })),
        "{frames:?}"
    );
    // the timer: not before ten minutes, then a pass
    put(d.path(), "artifacts/older", ItemKind::Artifact, 0);
    assert!(s.tick() == Next::Go);
    assert!(
        root.join("artifacts/older").exists(),
        "not before ten minutes"
    );
    let base = s.disk.last_pass;
    s.disk.last_pass = base - CLEANUP_EVERY;
    assert!(s.tick() == Next::Go);
    assert!(!root.join("artifacts/older").exists(), "the timer's pass");
    // the admitted attempt's folder is the hub's until it is collected
    assert!(attempts::dir(&root, "j1", 1).exists());
    let reg = Register::open(&root).unwrap();
    assert!(reg.get("jobs/j1.1").is_some(), "registered at admission");
}

/// [D] RF2: a `serve` the hub hasn't spoken to keeps the pins the hub sent last (written down), and its pass stops
/// once the floor is met: the oldest unpinned item goes, the pinned one and the rest stay.
#[test]
fn without_the_hub_the_guard_keeps_the_last_pins_and_meets_the_floor() {
    let d = tempfile::tempdir().unwrap();
    let (mut a, _, _, _) = serve(d.path());
    hello(&mut a);
    a.handle(Frame::Pins {
        pins: forseti::disk::Pins {
            active: Default::default(),
            pinned: ["artifacts/keep".to_string()].into(),
            learned_at: None,
            merged: Default::default(),
        },
    });
    drop(a);
    put(d.path(), "artifacts/keep", ItemKind::Artifact, 0);
    put(d.path(), "artifacts/a", ItemKind::Artifact, 1);
    put(d.path(), "artifacts/b", ItemKind::Artifact, 2);
    let (mut b, _, calls, _) = serve(d.path());
    assert!(b.disk.pins.pinned.contains("artifacts/keep"));
    assert!(b.disk.pins.learned_at.is_some());
    // the plan's reading, the first eviction's, then the floor is met
    calls.borrow_mut().disk_free = [50 * GB, 50 * GB, 90 * GB].into();
    assert!(b.guard_pass(None) == Next::Go);
    let root = d.path().join("root");
    assert!(!root.join("artifacts/a").exists());
    assert!(root.join("artifacts/b").exists(), "the floor was met");
    assert!(root.join("artifacts/keep").exists(), "pinned");
}

/// [D] The `disk` frame at hello carries the disk (free, total, the quota, btrfs's unallocated), the use per kind and
/// every item; the next carries only what changed or went.
#[test]
fn the_disk_report_carries_classes_and_changed_items() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, out, calls, _) = serve(d.path());
    calls.borrow_mut().quota_gb = Some(100);
    put(d.path(), "artifacts/x", ItemKind::Artifact, 0);
    put(d.path(), "outputs/y", ItemKind::Output, 0);
    hello(&mut s);
    let report = |frames: Vec<Frame>| {
        frames
            .into_iter()
            .find_map(|f| match f {
                Frame::Disk(r) => Some(r),
                _ => None,
            })
            .expect("a disk frame")
    };
    let r = report(out.take());
    assert_eq!((r.free, r.total), (500 * GB, 1000 * GB));
    assert_eq!(r.quota, Some(100 * GB));
    assert_eq!(r.btrfs_unallocated, Some(3 * GB));
    assert_eq!(r.ours, 2 * GB);
    let kinds: Vec<(ItemKind, u32, u64)> = r
        .classes
        .iter()
        .map(|c| (c.kind, c.items, c.evictable_bytes))
        .collect();
    assert_eq!(
        kinds,
        [(ItemKind::Output, 1, GB), (ItemKind::Artifact, 1, GB)]
    );
    let mut ids: Vec<&str> = r.changed.iter().map(|i| i.id.as_str()).collect();
    ids.sort();
    assert_eq!(ids, ["artifacts/x", "outputs/y"]);
    assert!(r.gone.is_empty());
    // one gone, one new: the next report names those only
    let root = d.path().join("root");
    Register::open(&root)
        .unwrap()
        .remove("artifacts/x")
        .unwrap();
    put(d.path(), "artifacts/z", ItemKind::Artifact, 0);
    assert!(s.disk_report() == Next::Go);
    let r = report(out.take());
    let ids: Vec<&str> = r.changed.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, ["artifacts/z"]);
    assert_eq!(r.gone, ["artifacts/x"]);
}

/// [D] The owner's cap: `runner.conf`'s `[disk] quota_gb`, which the hub's value can lower and never raise.
#[test]
fn the_runner_conf_quota_caps_the_hubs() {
    use forseti::disk::owners_quota;
    let conf = "[features]\nkvm = [\"p\"]\n\n[disk]\nquota_gb = 200\n";
    assert_eq!(super::platform::disk_quota_gb(conf), Some(200));
    assert_eq!(
        super::platform::disk_quota_gb("[features]\nquota_gb = 5\n"),
        None
    );
    assert_eq!(
        super::platform::disk_quota_gb("[disk]\nquota_gb = lots\n"),
        None
    );
    assert_eq!(owners_quota(Some(200), Some(500)), Some(200));
    assert_eq!(owners_quota(Some(200), Some(100)), Some(100));
    assert_eq!(owners_quota(None, Some(100)), Some(100));
    assert_eq!(owners_quota(Some(200), None), Some(200));
    assert_eq!(owners_quota(None, None), None);
    // the runner's own passes keep its cap
    let d = tempfile::tempdir().unwrap();
    let (s, _, calls, _) = serve(d.path());
    calls.borrow_mut().quota_gb = Some(200);
    assert_eq!(s.disk_rules().quota_gb, Some(200));
}

/// [D] (Tasks 9, 10b) `runner.conf` sets the slot family's most instances (`[slots] max_slots`, 16 without) and what the
/// disk moves (`[io] device_mbps`, none without): both read the same table subset as the quota, nothing else counts, and
/// a runner that does not know its disk counts no IO.
#[test]
fn the_runner_conf_sets_slots_and_io() {
    use super::platform::{io_device_mbps, max_slots};
    let conf = "[slots]\nmax_slots = 6\n\n[io]\ndevice_mbps = 450\n";
    assert_eq!(max_slots(conf), 6);
    assert_eq!(io_device_mbps(conf), Some(450.0));
    assert_eq!(max_slots(""), crate::sync::slot::DEFAULT_MAX_SLOTS);
    assert_eq!(
        max_slots("[slots]\nmax_slots = 0\n"),
        crate::sync::slot::DEFAULT_MAX_SLOTS
    );
    assert_eq!(
        max_slots("[disk]\nmax_slots = 6\n"),
        crate::sync::slot::DEFAULT_MAX_SLOTS
    );
    assert_eq!(io_device_mbps(""), None);
    assert_eq!(io_device_mbps("[io]\ndevice_mbps = 0\n"), None);
    // a platform that does not know the disk leaves admission's limits without a figure
    let d = tempfile::tempdir().unwrap();
    let (s, _, _, _) = serve(d.path());
    assert_eq!(s.limits.io_device_mbps, None);
}

/// [D] The hub's order: each item re-checked before it goes; a live attempt's folder and an item the register doesn't
/// hold are kept, and the answer names the order and every refusal.
#[test]
fn an_order_from_the_hub_is_rechecked_and_answered() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, out, _, _) = serve(d.path());
    hello(&mut s);
    offer(&mut s);
    out.take();
    put(d.path(), "artifacts/a", ItemKind::Artifact, 0);
    s.handle(Frame::Evict {
        order: 7,
        ids: vec!["artifacts/a".into(), "jobs/j1.1".into(), "nope".into()],
        why: "reclaim".into(),
    });
    let frames = out.take();
    let Some(Frame::Evicted { order, done }) =
        frames.iter().find(|f| matches!(f, Frame::Evicted { .. }))
    else {
        panic!("no answer: {frames:?}");
    };
    assert_eq!(*order, Some(7));
    let got: Vec<(&str, Option<&str>)> = done
        .iter()
        .map(|e| (e.id.as_str(), e.refused.as_deref()))
        .collect();
    assert_eq!(
        got,
        [
            ("artifacts/a", None),
            ("jobs/j1.1", Some("in use")),
            ("nope", Some("not in the disk register")),
        ]
    );
    assert!(done.iter().all(|e| e.why == Why::Ordered("reclaim".into())));
    let root = d.path().join("root");
    assert!(!root.join("artifacts/a").exists());
    assert!(attempts::dir(&root, "j1", 1).exists());
}

/// [D] btrfs's unallocated bytes from sysfs: the devices' sizes (512-byte sectors) less each class's `disk_total`, for
/// the file system the runner folder's mount names (the longest mount point that holds it).
#[cfg(target_os = "linux")]
#[test]
fn btrfs_unallocated_is_read_from_sysfs() {
    use super::platform::{mount_of, unallocated};
    let mountinfo = "22 1 0:21 / / rw - ext4 /dev/sda1 rw\n\
                     40 22 0:35 / /srv rw,relatime shared:1 - btrfs /dev/mapper/luks-1 rw\n";
    assert_eq!(
        mount_of(mountinfo, Path::new("/srv/runner")),
        Some(("btrfs".into(), "/dev/mapper/luks-1".into()))
    );
    assert_eq!(
        mount_of(mountinfo, Path::new("/var/x")),
        Some(("ext4".into(), "/dev/sda1".into()))
    );
    let t = tempfile::tempdir().unwrap();
    let fsd = t.path().join("0f1e-uuid");
    fs::create_dir_all(fsd.join("devices/dm-0")).unwrap();
    crate::fsio::write(fsd.join("devices/dm-0/size"), "2000\n").unwrap();
    for (class, n) in [("data", 500_000), ("metadata", 20_000), ("system", 4000)] {
        fs::create_dir_all(fsd.join("allocation").join(class)).unwrap();
        crate::fsio::write(
            fsd.join("allocation").join(class).join("disk_total"),
            format!("{n}\n"),
        )
        .unwrap();
    }
    assert_eq!(unallocated(t.path(), "dm-0"), Some(2000 * 512 - 524_000));
    assert_eq!(unallocated(t.path(), "sdb"), None);
}

/// [D] `runner.conf` sets the output pool: `[outputs] outputs_max` folders a partition (6 without) and
/// `output_cap_gb` a folder (80 without); a zero or another table counts for nothing.
#[test]
fn the_runner_conf_sets_the_output_pool() {
    use super::platform::{output_cap_gb, outputs_max};
    let conf = "[outputs]\noutputs_max = 3\noutput_cap_gb = 40\n";
    assert_eq!((outputs_max(conf), output_cap_gb(conf)), (3, 40));
    assert_eq!((outputs_max(""), output_cap_gb("")), (6, 80));
    assert_eq!(outputs_max("[outputs]\noutputs_max = 0\n"), 6);
    assert_eq!(outputs_max("[slots]\noutputs_max = 3\n"), 6);
}

/// [D] A job whose stage declares an output waits, naming it (`OutputBusy`), while every folder of the output's pool
/// is held; once one is free again it is admitted.
#[test]
fn an_offer_waits_with_output_busy_while_every_pool_folder_is_held() {
    use crate::sync::outputs::{Pool, key_of};
    let d = tempfile::tempdir().unwrap();
    let (mut s, out, _, _) = serve(d.path());
    let root = d.path().join("root");
    crate::fsio::write(root.join("runner.conf"), "[outputs]\noutputs_max = 1\n").unwrap();
    let mut spec = super::tests_spec();
    spec.derived.outputs = vec![forseti::OutputDecl {
        name: "target".into(),
        path: "target".into(),
        point: forseti::Point::Env("OUT_DIR".into()),
        mtime: true,
        reuse: forseti::Reuse::Always,
        trim: forseti::TrimDecl::default(),
    }];
    let decl = spec.derived.outputs[0].clone();
    let mut pool = Pool::open(&root, 1, 80 * GB).unwrap();
    let held = pool
        .borrow(&key_of(&spec, &decl, &[]), &decl, d.path(), "other", &[])
        .unwrap();
    let send = |s: &mut Serve<Out>, spec: &forseti::JobSpec| {
        s.handle(Frame::Offer {
            r: jr(),
            spec: Box::new(spec.clone()),
            priority: forseti::Priority::P3,
            expected: None,
            input_key: String::new(),
            grant_hint: None,
        });
    };
    hello(&mut s);
    out.take();
    send(&mut s, &spec);
    let frames = out.take();
    assert!(
        matches!(
            frames.first(),
            Some(Frame::Refuse { reason: Some(forseti::WaitReason::OutputBusy { output }), .. })
                if output == "target"
        ),
        "{frames:?}"
    );
    drop(held);
    send(&mut s, &spec);
    let frames = out.take();
    assert!(
        matches!(frames.first(), Some(Frame::Admit { .. })),
        "{frames:?}"
    );
}

/// [D] A guard pass registers what slots left under `slots-target/` as idle build dirs and removes them: build output
/// is a stage's declared outputs now, never a slot's folder.
#[test]
fn a_guard_pass_removes_a_legacy_slot_target() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, _, _, _) = serve(d.path());
    let root = d.path().join("root");
    fs::create_dir_all(root.join("slots-target/abc-0")).unwrap();
    crate::fsio::write(root.join("slots-target/abc-0/f"), "built").unwrap();
    s.guard_pass(None);
    assert!(!root.join("slots-target/abc-0").exists());
}

/// [D] `runner.conf` names the storage: `ephemeral = true` (an instance store or a hosted runner's work disk) and
/// `hosted = true` under `[disk]`; neither by default, and another table counts for nothing.
#[test]
fn the_runner_conf_sets_the_storage_kind() {
    use super::platform::{Storage, storage};
    assert_eq!(storage(""), Storage::default());
    assert_eq!(
        storage("[disk]\nephemeral = true\n"),
        Storage {
            ephemeral: true,
            hosted: false
        }
    );
    assert_eq!(
        storage("[disk]\nquota_gb = 50\nhosted = true\nephemeral = true\n"),
        Storage {
            ephemeral: true,
            hosted: true
        }
    );
    assert_eq!(storage("[disk]\nephemeral = false\n"), Storage::default());
    assert_eq!(storage("[slots]\nephemeral = true\n"), Storage::default());
}

/// [D] The `disk` frame carries every filesystem the adapters read and the storage kind.
#[test]
fn the_disk_report_carries_the_filesystems_and_the_storage_kind() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, out, calls, _) = serve(d.path());
    calls.borrow_mut().fs = vec![forseti::disk::FsReading {
        mount: "/srv".into(),
        fstype: "xfs".into(),
        free: 5 * GB,
        total: 9 * GB,
        adapter: true,
        ..Default::default()
    }];
    calls.borrow_mut().storage = super::platform::Storage {
        ephemeral: true,
        hosted: true,
    };
    hello(&mut s);
    let r = out
        .take()
        .into_iter()
        .find_map(|f| match f {
            Frame::Disk(r) => Some(r),
            _ => None,
        })
        .expect("a disk frame");
    assert_eq!(r.fs.len(), 1);
    assert_eq!(
        (r.fs[0].mount.as_str(), r.fs[0].fstype.as_str()),
        ("/srv", "xfs")
    );
    assert!(r.ephemeral && r.hosted);
}

/// [D] btrfs with under 16 GiB unallocated runs a pass as if the disk were below the floor, though `df` reads plenty:
/// build output idle over two hours goes; with 40 GiB unallocated it stays.
#[test]
fn a_btrfs_under_16_gib_runs_a_pass_as_if_below_the_floor() {
    let clock = stund::Manual::default();
    clock.advance(Duration::from_secs(10 * 3600));
    let _clock = clock.on_this_thread();
    let btrfs = |gib: u64| forseti::disk::FsReading {
        mount: "/".into(),
        fstype: "btrfs".into(),
        free: 500 * GB,
        total: 1000 * GB,
        adapter: true,
        btrfs: Some(forseti::disk::Btrfs {
            unallocated: gib << 30,
            ..Default::default()
        }),
        ..Default::default()
    };
    let d = tempfile::tempdir().unwrap();
    let (mut s, _, calls, _) = serve(d.path());
    let root = d.path().join("root");
    let idle = crate::sync::register::epoch_s() - 3 * 3600;
    put(d.path(), "outputs/idle3h", ItemKind::Output, idle);
    calls.borrow_mut().fs = vec![btrfs(40)];
    s.guard_pass(None);
    assert!(
        root.join("outputs/idle3h").exists(),
        "plenty unallocated: nothing goes"
    );
    calls.borrow_mut().fs = vec![btrfs(10)];
    s.guard_pass(None);
    assert!(
        !root.join("outputs/idle3h").exists(),
        "under 16 GiB: the idle build output goes"
    );
}

/// [D] An eviction's frame carries what the filesystem gave back: the `df` delta around the removal.
#[test]
fn a_guard_pass_reports_what_the_filesystem_gave_back() {
    let d = tempfile::tempdir().unwrap();
    let (mut s, out, calls, _) = serve(d.path());
    hello(&mut s);
    out.take();
    put(d.path(), "artifacts/old", ItemKind::Artifact, 0);
    // the pass's own read, then around the removal: 10 GB free before, 14 GB after
    calls.borrow_mut().disk_free = [10 * GB, 10 * GB, 14 * GB].into();
    s.guard_pass(None);
    let frames = out.take();
    let freed = frames.iter().find_map(|f| match f {
        Frame::Evicted { done, .. } => done
            .iter()
            .find(|e| e.id == "artifacts/old")
            .map(|e| e.freed),
        _ => None,
    });
    assert_eq!(freed, Some(Some(4 * GB)), "{frames:?}");
}

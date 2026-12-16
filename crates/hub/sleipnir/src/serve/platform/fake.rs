//! A double of the machine under `serve`: no systemd, no cgroups, no podman. It answers the [`Platform`] calls from
//! its own state and records what it was asked, so `serve`'s protocol loop runs in a unit test, and in the hub's tests
//! of the in-process runner. It stands for the OS, not for our own code (`docs/develop/sleipnir.md`, "Platforms").
//! Compiled for this crate's tests and, behind `fake-platform`, for another crate's dev-dependency only.

use super::{LaunchReq, Platform, Storage};
use crate::linux::parse::RowVerdict;
use crate::linux::reserve::Reservations;
use crate::linux::resize;
use crate::linux::result::{ResultJson, RowResult};
use crate::proto::{Facts, Missing};
use crate::serve::attempts::LOG;
use crate::serve::cleanup;
use crate::sync::guard::{Df, GB};
use forseti::safety::Level;
use forseti::{Grant, Limits, Profile, Verdict};
use std::collections::{BTreeSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};

/// State the fake shares with the test, behind a lock: the fake is `Send + Sync` as every platform is.
pub type Shared<T> = Arc<Mutex<T>>;

/// What the fake platform was asked, in order.
#[derive(Default)]
pub struct Calls {
    /// The attempts launched: job and source folder.
    pub launched: Vec<(String, PathBuf)>,
    /// The attempts killed.
    pub killed: Vec<String>,
    /// The memory every running attempt uses, MiB, as the fake reads it (none: 10).
    pub used_mib: Option<u64>,
    /// The processes named `rustc` the fake counts in every job's cgroup.
    pub rustc: u32,
    /// The jobserver fifo of each job, as the test knows it: a resize reads how many tokens it holds at that moment.
    pub fifos: std::collections::BTreeMap<String, PathBuf>,
    /// The resizes asked, in order: the container, the cap it had and the cap it got, MiB, and the tokens that the job's
    /// fifo held at that moment (none: the test named no fifo for it).
    pub resizes: Vec<(String, u64, u64, Option<usize>)>,
    /// The jobs the ladder paused and let go on, in order.
    pub paused: Vec<String>,
    /// The jobs the ladder let go on.
    pub unpaused: Vec<String>,
    /// The cleanup passes started.
    pub cleanups: usize,
    /// The thread each cleanup pass ran on, by name.
    pub cleanup_threads: Shared<Vec<String>>,
    /// Whether the cleanup passes started from now on panic when they run (a test of a pass that dies).
    pub cleanup_panics: bool,
    /// The island set on (its CPUs) or off, in order.
    pub islands: Vec<Option<String>>,
    /// Each launched attempt's environment.
    pub envs: Vec<Vec<(String, String)>>,
    /// The runner folder's free bytes the fake's `df` says, of 1000 GB: one reading each, the last for good (none:
    /// 500 GB).
    pub disk_free: VecDeque<u64>,
    /// The runner folder whose artifact store a finished build commits into, as the real platform does (none: the fake
    /// only says it committed).
    pub commit_root: Option<PathBuf>,
    /// Its `runner.conf`'s disk cap, GB.
    pub quota_gb: Option<u64>,
    /// A `quota_gb` line of its `runner.conf` that is no number (its value).
    pub quota_unreadable: Option<String>,
    /// Its `runner.conf`'s `[retry] end_tries` (none: the runner's default).
    pub end_tries: Option<u32>,
    /// Whether the fake says it has no IO pressure stall information.
    pub no_psi: bool,
    /// The memory pressure (`some`, avg10, percent) the fake machine reads: a test changes it while `serve` runs.
    pub mem_psi: f64,
    /// Whether the fake can arm a memory-pressure trigger for the runner's own cgroup (`ready` then wakes on the event).
    pub psi_trigger: bool,
    /// The filesystems the fake's adapters read, the runner folder's first.
    pub fs: Vec<forseti::disk::FsReading>,
    /// The kind of storage it says it works on.
    pub storage: Storage,
    /// What the fake's units command prints (none: it fails).
    pub units: Option<String>,
    /// Each units command it was asked to run.
    pub listed: Vec<Vec<String>>,
    /// The command each launched attempt ran with, in order.
    pub commands: Vec<Vec<String>>,
    /// How many times the image store's `df` was asked for.
    pub podman_dfs: usize,
    /// The folder of each launched attempt, in order.
    pub dirs: Vec<PathBuf>,
    /// Whether the fake machine runs on battery (its `on_ac` is then false).
    pub on_battery: bool,
    /// The debug adapters whose stream a test opened, in order ([`Platform::stream_listen`]).
    pub adapters: Vec<Arc<Adapter>>,
}

/// The adapter's side of a fake stream: the test says bytes as the adapter, hears what the runner wrote to it, and can make
/// the adapter vanish (its end closes with no `stream-close`).
pub struct Adapter {
    say: Mutex<mpsc::Sender<Vec<u8>>>,
    heard: Mutex<mpsc::Receiver<Vec<u8>>>,
    /// How many bytes the runner has read from the adapter.
    taken: Arc<std::sync::atomic::AtomicU64>,
    /// Whether the runner's read has seen the end of the stream.
    ended: Arc<std::sync::atomic::AtomicBool>,
}

impl Adapter {
    /// The adapter writes BYTES.
    pub fn say(&self, bytes: &[u8]) {
        saman::delivered(
            saman::lock(&self.say).send(bytes.to_vec()),
            "the fake stream",
        );
    }

    /// The adapter closes its end (an empty write is the end of the stream).
    pub fn vanish(&self) {
        saman::delivered(saman::lock(&self.say).send(Vec::new()), "the fake stream");
    }

    /// What the runner has written to the adapter since the last call, if anything (a test waits on this with its own
    /// bound).
    pub fn heard(&self) -> Option<Vec<u8>> {
        saman::lock(&self.heard).try_recv().ok()
    }

    /// How many bytes the runner has read from the adapter so far.
    pub fn taken(&self) -> u64 {
        self.taken.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Whether the runner's read has seen the end of the stream (the link was shut, or the adapter vanished).
    pub fn ended(&self) -> bool {
        self.ended.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// The runner's end of a fake stream.
struct FakeLink {
    from_adapter: Mutex<mpsc::Receiver<Vec<u8>>>,
    /// What an adapter's write held beyond the last read's buffer.
    rest: Mutex<Vec<u8>>,
    /// The adapter's own sender, so that a shutdown can end a read that waits (an empty write).
    wake: mpsc::Sender<Vec<u8>>,
    to_adapter: Mutex<mpsc::Sender<Vec<u8>>>,
    taken: Arc<std::sync::atomic::AtomicU64>,
    ended: Arc<std::sync::atomic::AtomicBool>,
}

impl crate::serve::stream::Link for FakeLink {
    fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        use std::sync::atomic::Ordering::SeqCst;
        let mut rest = saman::lock(&self.rest);
        if rest.is_empty() {
            match saman::lock(&self.from_adapter).recv() {
                Ok(v) => *rest = v,
                Err(_) => {
                    self.ended.store(true, SeqCst);
                    return Ok(0);
                }
            }
        }
        let n = rest.len().min(buf.len());
        buf[..n].copy_from_slice(&rest[..n]);
        rest.drain(..n);
        if n == 0 {
            self.ended.store(true, SeqCst);
        }
        self.taken.fetch_add(n as u64, SeqCst);
        Ok(n)
    }
    fn write_all(&self, bytes: &[u8]) -> io::Result<()> {
        saman::lock(&self.to_adapter)
            .send(bytes.to_vec())
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))
    }
    fn shutdown(&self) {
        saman::delivered(self.wake.send(Vec::new()), "the fake stream");
    }
}

/// The fake's listener: the adapter is connected already.
struct FakeListener(Arc<FakeLink>);

impl crate::serve::stream::Listener for FakeListener {
    fn accept(&self, _b: &saman::Blocking) -> io::Result<Arc<dyn crate::serve::stream::Link>> {
        Ok(self.0.clone())
    }
    fn cancel(&self, _b: &saman::Blocking) {}
}

/// The units the fake says are up, shared with the test.
pub type Up = Shared<BTreeSet<String>>;

/// A gate on some of the fake's calls (`contract`, `reservations`, `launch`, `kill`, `cleanup-pass`, `attempt-ended`, `artifact-commit`): each says its name as it begins,
/// and the one the gate holds waits until the test lets it through, so a test sees what `serve` does while a call of
/// the machine is slow.
pub struct Gate {
    held: &'static str,
    open: Mutex<mpsc::Receiver<()>>,
    said: Mutex<mpsc::Sender<&'static str>>,
}

impl Gate {
    /// A gate that holds the calls named HELD: the test lets one through for each `()` it sends on the first end, and
    /// every one for good when it drops it; it hears each call's name, held or not, on the second.
    pub fn new(held: &'static str) -> (Arc<Gate>, mpsc::Sender<()>, mpsc::Receiver<&'static str>) {
        let (open_tx, open) = mpsc::channel();
        let (said, heard) = mpsc::channel();
        let gate = Gate {
            held,
            open: Mutex::new(open),
            said: Mutex::new(said),
        };
        (Arc::new(gate), open_tx, heard)
    }

    fn at(&self, b: &saman::Blocking, call: &'static str) {
        saman::delivered(saman::lock(&self.said).send(call), "the test's ear");
        if call == self.held {
            // a gate the test dropped is open for good
            let _opened = saman::recv(b, &saman::lock(&self.open)).is_ok();
        }
    }
}

/// The fake machine: a 32 GB, 8-core workstation with 500 of 1000 GB free, where every launched attempt passes.
pub struct Fake {
    /// The folder of the reservation files.
    pub runtime: PathBuf,
    /// What it was asked.
    pub calls: Shared<Calls>,
    /// The attempts' units it says are up.
    pub up: Up,
    /// The kernel's memory-pressure level, as a Mac's event would set it (none: the PSI ladder).
    pub pressure: Shared<Option<Level>>,
    /// The probe's features: what the machine has (`podman`, `kvm`), none by default.
    pub features: Vec<String>,
    /// The boot id it reports, so a test can make it the hub's.
    pub boot_id: String,
    /// The rows (by name, all passing) each launched attempt's result holds; none: a result without rows.
    pub rows: Vec<String>,
    /// What the host lacks of the runner contract (`hello-ok`'s `missing`, the health check's judgement); empty: it
    /// meets the contract. One item by default, so a test of `serve` alone sees the answer of a host that lacks one.
    pub missing: Vec<Missing>,
    /// The gate on its calls, when a test holds one ([`Gate`]).
    pub gate: Option<Arc<Gate>>,
    /// Whether a launched attempt ends at once (its result is written at the launch, as job-exec would at a command's
    /// end); false: it runs on, and the test writes its result ([`Fake::passing`]).
    pub ends: bool,
    /// The memory the fake machine says is available, MiB: a test changes it while `serve` runs.
    pub avail_mib: Shared<u64>,
    /// Whether a look at an attempt's unit fails now (the tool does not answer): a test changes it while `serve` runs.
    pub look_fails: Shared<bool>,
    /// The wake `serve` armed for the pressure trigger (`calls.psi_trigger` set): a test calls it as the kernel would.
    pub pressure_wake: Shared<Option<Box<dyn Fn() -> bool + Send>>>,
}

impl Fake {
    /// The call NAME begins: said to the gate, and held there when it holds that call.
    fn at(&self, b: &saman::Blocking, name: &'static str) {
        if let Some(g) = &self.gate {
            g.at(b, name);
        }
    }

    /// A fake that meets the runner contract: what the hub's tests of the in-process runner run `serve` on, so the
    /// runner's health check passes.
    pub fn healthy(runtime: PathBuf) -> Fake {
        Fake {
            missing: vec![],
            ..Fake::new(runtime)
        }
    }

    /// A fake with RUNTIME for its reservation files and nothing recorded yet.
    pub fn new(runtime: PathBuf) -> Fake {
        Fake {
            runtime,
            calls: Shared::default(),
            up: Shared::default(),
            pressure: Shared::default(),
            features: vec![],
            boot_id: "fake-boot".into(),
            rows: vec![],
            missing: vec![Missing {
                what: "fake item".into(),
                fix: "nothing to do".into(),
                late: false,
            }],
            gate: None,
            ends: true,
            avail_mib: Arc::new(Mutex::new(16_384)),
            look_fails: Shared::default(),
            pressure_wake: Shared::default(),
        }
    }

    /// The result of a passing run of attempt ATTEMPT under GRANT, as the fake writes it at a launch.
    pub fn passing(&self, attempt: u32, grant: Grant) -> ResultJson {
        ResultJson {
            verdict: Verdict::Pass,
            step: None,
            infra: None,
            counts: Default::default(),
            rows: self
                .rows
                .iter()
                .map(|name| RowResult {
                    name: name.clone(),
                    verdict: RowVerdict::Pass,
                    attempt,
                    machine: "fake".into(),
                    excerpt: None,
                })
                .collect(),
            failing: vec![],
            machine: "fake".into(),
            grant,
            wall_s: 0.0,
            cpu_s: 0.0,
            mem_peak_mib: 0,
            peak_with_cache_mib: 0,
            io_mib: 0,
            mem_overshoot_mib: None,
            peaks: vec![],
            cache: None,
            disturbed: false,
            log: String::new(),
        }
    }
}

impl Platform for Fake {
    fn end_tries(&self) -> u32 {
        saman::lock(&self.calls)
            .end_tries
            .unwrap_or(crate::serve::wait::END_TRIES)
    }

    fn machine(
        &self,
        _b: &saman::Blocking,
        now: u64,
        _limits: &Limits,
    ) -> io::Result<forseti::MachineState> {
        // the free space is what `df` reads next: admission and the disk guard see one disk
        // read before the literal below: a lock taken inside it lives to its end, where `on_ac` takes it again
        let mem_some10 = saman::lock(&self.calls).mem_psi;
        // as the Linux platform reads it: what the work disk's filesystem says of itself
        let disk_health = saman::lock(&self.calls)
            .fs
            .first()
            .map(|r| r.health())
            .unwrap_or_default();
        let disk_free_gb = saman::lock(&self.calls)
            .disk_free
            .front()
            .map_or(500, |avail| avail / GB);
        Ok(forseti::MachineState {
            name: "fake".into(),
            profile: Profile::Dedicated,
            now,
            boot_id: self.boot_id.clone(),
            mem_total_mib: 32_768,
            mem_available_mib: *saman::lock(&self.avail_mib),
            psi: forseti::Psi {
                mem_some10,
                ..Default::default()
            },
            disk_free_gb,
            disk_total_gb: 1000,
            disk_unused_gib: 0,
            disk_health,
            on_ac: !saman::lock(&self.calls).on_battery,
            last_start: None,
            last_start_small: false,
            running: vec![],
            features: self.features.clone(),
            reachable: true,
            others: vec![],
            island: None,
        })
    }
    fn limits(&self, _b: &saman::Blocking, profile: Profile) -> Limits {
        // the start gap lets a real machine's memory show after a start; the fake's shows none, so it has no gap, and a
        // test with several jobs in a row never waits for one in real time
        Limits {
            start_gap_s: 0,
            ..Limits::for_profile(profile, 32_768, 8)
        }
    }
    fn boot_id(&self, _b: &saman::Blocking) -> String {
        self.boot_id.clone()
    }
    fn contract(&self, b: &saman::Blocking) -> Result<Facts, Vec<Missing>> {
        self.at(b, "contract");
        if !self.missing.is_empty() {
            return Err(self.missing.clone());
        }
        Ok(Facts {
            arch: std::env::consts::ARCH.into(),
            os: "linux".into(),
            cores: 8,
            mem_mib: 32_768,
            disk_free_gb: 500,
            linger: true,
            ..Facts::default()
        })
    }
    fn survives_link(&self, _b: &saman::Blocking) -> bool {
        true
    }
    fn job_runner(&self, _b: &saman::Blocking) -> (Option<String>, Option<String>, Vec<String>) {
        let mut features = vec!["fake-feature".to_string()];
        features.extend(self.features.iter().cloned());
        (None, None, features)
    }
    fn reservations(&self, b: &saman::Blocking) -> Reservations {
        self.at(b, "reservations");
        Reservations::at(&self.runtime)
    }
    fn start_time(&self, _b: &saman::Blocking, _pid: u32) -> io::Result<u64> {
        Ok(7)
    }
    fn current_mib(&self, _b: &saman::Blocking, _job: &str) -> Option<u64> {
        Some(saman::lock(&self.calls).used_mib.unwrap_or(10))
    }
    fn list_units(
        &self,
        _b: &saman::Blocking,
        _req: &LaunchReq,
        argv: &[String],
    ) -> villa::Result<String> {
        let mut c = saman::lock(&self.calls);
        c.listed.push(argv.to_vec());
        c.units
            .clone()
            .ok_or_else(|| villa::Error::unavailable("the fake's units command fails"))
    }
    fn launch(&self, b: &saman::Blocking, req: &LaunchReq) -> villa::Result<(String, u32)> {
        self.at(b, "launch");
        let unit = format!("fake-{}", req.meta.r.job);
        {
            let mut c = saman::lock(&self.calls);
            c.commands.push(req.meta.spec.command.clone());
            c.launched
                .push((req.meta.r.job.clone(), req.src.to_path_buf()));
            c.envs.push(req.env.clone());
            c.dirs.push(req.dir.to_path_buf());
        }
        // what job-exec would leave: its log and its result
        eitri::replace_file(
            b,
            std::path::Path::new(&req.dir.join(LOG)),
            b"hello from the fake\n",
        )
        .map_err(|e| villa::Error::io(e.to_string()).with_source(e))?;
        if self.ends {
            self.passing(req.meta.r.attempt, req.meta.grant)
                .write(b, &req.dir)
                .map_err(|e| villa::Error::io(e.to_string()))?;
        }
        saman::lock(&self.up).insert(unit.clone());
        Ok((unit, 4242))
    }
    fn attempt_ended(
        &self,
        b: &saman::Blocking,
        _dir: &Path,
        _spec: &forseti::JobSpec,
        _attempt: &str,
    ) -> villa::Result<()> {
        self.at(b, "attempt-ended");
        Ok(())
    }
    fn artifact_done(
        &self,
        b: &saman::Blocking,
        dir: &Path,
        spec: &forseti::JobSpec,
        passed: bool,
    ) -> villa::Result<super::ArtifactEnd> {
        self.at(b, "artifact-commit");
        let root = saman::lock(&self.calls).commit_root.clone();
        match root {
            Some(root) => super::artifacts::done(b, &root, dir, spec, passed),
            None => Ok(super::ArtifactEnd::Committed),
        }
    }
    fn stream_listen(
        &self,
        _b: &saman::Blocking,
        _dir: &Path,
        _name: &str,
    ) -> villa::Result<Arc<dyn crate::serve::stream::Listener>> {
        let (say, from_adapter) = mpsc::channel();
        let (to_adapter, heard) = mpsc::channel();
        let taken = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let ended = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let link = Arc::new(FakeLink {
            from_adapter: Mutex::new(from_adapter),
            rest: Mutex::new(Vec::new()),
            wake: say.clone(),
            to_adapter: Mutex::new(to_adapter),
            taken: taken.clone(),
            ended: ended.clone(),
        });
        saman::lock(&self.calls).adapters.push(Arc::new(Adapter {
            say: Mutex::new(say),
            heard: Mutex::new(heard),
            taken,
            ended,
        }));
        Ok(Arc::new(FakeListener(link)))
    }
    fn job_procs(&self, _b: &saman::Blocking, _id: &str, comm: &str) -> u32 {
        if comm == "rustc" {
            saman::lock(&self.calls).rustc
        } else {
            0
        }
    }
    fn active(&self, _b: &saman::Blocking, unit: &str) -> bool {
        saman::lock(&self.up).contains(unit)
    }
    fn unit_state(&self, b: &saman::Blocking, unit: &str) -> super::UnitState {
        if *saman::lock(&self.look_fails) {
            super::UnitState::Unknown
        } else if self.active(b, unit) {
            super::UnitState::Up
        } else {
            super::UnitState::Down
        }
    }
    fn kill(&self, b: &saman::Blocking, _dir: &Path, id: &str) -> villa::Result<()> {
        // recorded before the gate hears it: a test that heard the kill reads it in `killed` (said first, a loaded
        // machine let the test read `killed` between the two)
        saman::lock(&self.calls).killed.push(id.to_string());
        self.at(b, "kill");
        Ok(())
    }
    fn pause(&self, _b: &saman::Blocking, id: &str) -> villa::Result<()> {
        saman::lock(&self.calls).paused.push(id.to_string());
        Ok(())
    }
    fn unpause(&self, _b: &saman::Blocking, id: &str) -> villa::Result<()> {
        saman::lock(&self.calls).unpaused.push(id.to_string());
        Ok(())
    }
    fn grow_candidate(
        &self,
        _b: &saman::Blocking,
        _id: &str,
        _cap_mib: u64,
        _max_mib: u64,
    ) -> Option<resize::Sized> {
        None
    }
    fn sized(
        &self,
        _b: &saman::Blocking,
        id: &str,
        cap_mib: u64,
        max_mib: u64,
    ) -> Option<resize::Sized> {
        Some(resize::Sized {
            job: forseti::JobId(id.to_string()),
            container: format!("drgnx-run-{id}"),
            machine: "fake".into(),
            cap_mib,
            current_mib: saman::lock(&self.calls).used_mib.unwrap_or(10),
            max_mib,
        })
    }
    fn resize(&self, _b: &saman::Blocking, r: &resize::Resize) -> villa::Result<()> {
        let mut calls = saman::lock(&self.calls);
        // the tokens the job's fifo holds when its cap changes: the order of the cap and the tokens is read from it
        let held = calls.fifos.get(&r.job.0).and_then(|p| {
            let fd = rustix::fs::open(
                p,
                rustix::fs::OFlags::RDWR | rustix::fs::OFlags::NONBLOCK,
                rustix::fs::Mode::empty(),
            )
            .ok()?;
            rustix::io::ioctl_fionread(&fd)
                .ok()
                .and_then(|n| usize::try_from(n).ok())
        });
        calls
            .resizes
            .push((r.container.clone(), r.from_mib, r.to_mib, held));
        Ok(())
    }
    fn weight_unit(&self, _b: &saman::Blocking, _id: &str) -> Option<String> {
        None
    }
    fn set_weight(&self, _b: &saman::Blocking, _unit: &str, _w: u32) -> villa::Result<()> {
        Ok(())
    }
    fn hand_key(
        &self,
        _b: &saman::Blocking,
        _dir: &Path,
        _name: &str,
        _value: &[u8],
    ) -> io::Result<()> {
        Err(io::ErrorKind::NotFound.into())
    }
    fn island_check(&self, _b: &saman::Blocking, _island: &str) -> villa::Result<()> {
        Ok(())
    }
    fn island(&self, _b: &saman::Blocking, on: Option<&str>) -> villa::Result<()> {
        saman::lock(&self.calls)
            .islands
            .push(on.map(str::to_string));
        Ok(())
    }
    fn cleanup_pass(
        &self,
        b2: &saman::Blocking,
        root: &Path,
        owner: &cleanup::Owner,
    ) -> Box<dyn FnOnce(&saman::Blocking) + Send> {
        // made on the loop itself: a test holds it here to hold the loop
        self.at(b2, "cleanup-pass");
        let mut c = saman::lock(&self.calls);
        c.cleanups += 1;
        let threads = c.cleanup_threads.clone();
        let panics = c.cleanup_panics;
        // the one removal of a reservation file is the plan's (what the real host does with `Remove::Reservation`)
        let (root, own, up) = (
            root.to_path_buf(),
            cleanup::OwnerBuf::of(owner),
            self.up.clone(),
        );
        let reservations = Reservations::at(&self.runtime);
        let scheduler = format!("drgnx-{}", owner.hub_id);
        Box::new(move |b| {
            let name = std::thread::current().name().unwrap_or("").to_string();
            saman::lock(&threads).push(name);
            assert!(!panics, "a test's cleanup pass dies");
            let seen = cleanup::Seen {
                folders: crate::serve::attempts::scan(b, &root, &|u| saman::lock(&up).contains(u)),
                reservations: reservations
                    .read_own(b, &scheduler)
                    .into_iter()
                    .map(|r| r.job)
                    .collect(),
                ..Default::default()
            };
            for r in cleanup::plan(&own.owner(), &seen) {
                if let cleanup::Remove::Reservation(job) = r {
                    annall::done(
                        reservations.remove(b, &scheduler, &job),
                        "the fake's reservation",
                    );
                }
            }
        })
    }
    fn pressure(&self) -> Option<Level> {
        *saman::lock(&self.pressure)
    }
    fn df(&self, _b: &saman::Blocking, _root: &Path) -> io::Result<Df> {
        let mut c = saman::lock(&self.calls);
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
    fn btrfs_unallocated(&self, _b: &saman::Blocking, _root: &Path) -> Option<u64> {
        Some(3 * GB)
    }
    fn disk_quota_gb(&self) -> Option<u64> {
        saman::lock(&self.calls).quota_gb
    }
    fn disk_quota_unreadable(&self) -> Option<String> {
        saman::lock(&self.calls).quota_unreadable.clone()
    }
    fn pressure_trigger(&self) -> bool {
        saman::lock(&self.calls).psi_trigger
    }
    fn arm_pressure(&self, _b: &saman::Blocking, wake: Box<dyn Fn() -> bool + Send>) -> bool {
        if !saman::lock(&self.calls).psi_trigger {
            return false;
        }
        *saman::lock(&self.pressure_wake) = Some(wake);
        true
    }
    fn io_pressure_missing(&self, _b: &saman::Blocking) -> bool {
        saman::lock(&self.calls).no_psi
    }
    fn fs_readings(
        &self,
        _b: &saman::Blocking,
        _roots: &[PathBuf],
    ) -> Vec<forseti::disk::FsReading> {
        saman::lock(&self.calls).fs.clone()
    }
    fn podman_df(&self, _b: &saman::Blocking) -> Option<String> {
        saman::lock(&self.calls).podman_dfs += 1;
        None
    }

    fn storage(&self) -> Storage {
        saman::lock(&self.calls).storage
    }
}

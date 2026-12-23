//! [`LinuxPlatform`]: transient systemd user units in job slices, containers under rootless podman, cgroups and PSI.

use super::super::attempts::LOG;
use super::super::{Config, NET_ALLOW, Pins, SLICE_ROOT};
use super::super::{cleanup, cleanup_host};
use super::{LaunchReq, Platform};
use crate::jobs::cachestats;
use crate::jobs::parse::Parser;
use crate::linux::jobexec::{HELPER_SOCK, HelperSpec, JobExec};
use crate::linux::podman::{self, Caps, ContainerImage, ContainerReq, RunnerArgs, RunnerMounts};
use crate::linux::probe::{self, Probe};
use crate::linux::psi;
use crate::linux::resize;
use crate::linux::{run, slices, unit};
use crate::proto::{Facts, Missing};
use crate::serve::pool;
use forseti::{Limits, MachineRole, MachineState};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

/// The hub's allow-list for the attempt's proxy (Linux: a Mac job has no network yet).
const NET_ALLOW: &str = "net-allow";
/// How long the relay sidecar's image check or import may take.
const PX_IMAGE_LIMIT: Duration = Duration::from_secs(60);
/// How long a stage's units command may run before the job goes without pass records.
const UNITS_LIMIT: Duration = Duration::from_secs(120);
/// How long the build phase of an output-keyed stage may make no progress (no CPU, no bytes) before it is killed.
const BUILD_LIMIT: Duration = Duration::from_secs(900);

mod attempt;

/// Linux: transient systemd user units in job slices, rootless podman containers, cgroups and PSI.
pub struct LinuxPlatform {
    probe: Probe,
    prefix: String,
    hub_id: String,
    root: PathBuf,
    name: String,
    /// The `sleipnir` that runs job-exec, and whose folder holds the bundle's other binaries.
    exe: PathBuf,
    /// The opt-in container features the user allowed here, per project.
    features: Vec<(String, podman::Feature)>,
    /// The projects its own `runner.conf` lets use `/dev/kvm`.
    kvm_projects: Vec<String>,
    /// Its own `runner.conf` keeps image builds off the network (`[features] build-net = "off"`).
    build_net_off: bool,
    /// Its own `runner.conf` turns `nested-containers` off (`[features] nested-containers = "off"`).
    nested_off: bool,
    /// The login's name (`id -un`), for its `/etc/subuid` and `/etc/subgid` lines; empty when `id` failed (its id's
    /// lines still count).
    user: String,
    /// The file-system matrix its own `runner.conf` names (`[features] fs-matrix = "PATH"`).
    fs_matrix: Option<PathBuf>,
    /// The owner's disk cap its own `runner.conf` sets, GB (`[disk] quota_gb`).
    disk_quota_gb: Option<u64>,
    /// A `quota_gb` line of `runner.conf` that is no number (its value): the quota is unknown.
    quota_unreadable: Option<String>,
    /// The most instances one slot family may have (`[slots] max_slots`).
    max_slots: u32,
    /// How many times an attempt's end may fail before it is given up (`[retry] end_tries`).
    end_tries: u32,
    /// The kind of storage (`[disk] ephemeral`, `hosted`).
    storage: super::Storage,
    /// The timing slice's partition fallback was said (once per runner).
    partition_said: AtomicBool,
    /// A PSI trigger on the runner's own cgroup is armed ([`Platform::arm_pressure`]).
    psi_armed: AtomicBool,
    /// The source of presence ([`Platform::arm_presence`]); its child ends when the platform is dropped.
    logind: std::sync::Mutex<Option<crate::linux::logind::Logind>>,
    /// The bundle's `drgnx-view` makes its namespaces on this host (`--probe` passed): the runner can make views.
    view_ok: bool,
}

impl LinuxPlatform {
    pub fn new(b: &saman::Blocking, cfg: &Config, exe: &Path) -> villa::Result<LinuxPlatform> {
        let probe = Probe::system(b, &cfg.name, SLICE_ROOT, &cfg.root)
            .map_err(|e| villa::Error::unavailable(format!("the probe: {e}")))?;
        let conf = eitri::read_string(
            b,
            std::path::Path::new(&cfg.root.join("runner.conf")),
            eitri::SMALL_FILE,
        )
        .unwrap_or_default();
        let owner = super::OwnerConf::of(&conf);
        Ok(LinuxPlatform {
            probe,
            prefix: cfg.prefix.clone(),
            hub_id: cfg.hub_id.clone(),
            root: cfg.root.clone(),
            name: cfg.name.clone(),
            features: cfg
                .features
                .iter()
                .filter_map(|s| {
                    let (p, f) = s.split_once(':')?;
                    Some((p.to_string(), podman::Feature::parse(f)?))
                })
                .collect(),
            kvm_projects: podman::kvm_projects(&conf),
            build_net_off: super::build_net_off(&conf),
            nested_off: podman::nested::owner_off(&conf),
            user: probe::own_name(b),
            fs_matrix: podman::fs_matrix(&conf),
            disk_quota_gb: owner.disk_quota_gb,
            quota_unreadable: owner.quota_unreadable,
            max_slots: owner.max_slots,
            end_tries: owner.end_tries,
            storage: owner.storage,
            exe: exe.to_path_buf(),
            partition_said: AtomicBool::new(false),
            psi_armed: AtomicBool::new(false),
            logind: Default::default(),
            view_ok: crate::view::host_probe(b, exe.parent().unwrap_or(Path::new("."))).0,
        })
    }

    /// Whether this runner offers `nested-containers` now ([`podman::nested::refusal`] on facts read fresh).
    fn nested_offered(&self, b: &saman::Blocking) -> bool {
        podman::nested::refusal(&self.nested_facts(b)).is_none()
    }

    /// What `nested-containers` needs of this machine, read now (a file that does not read counts as the fact missing).
    fn nested_facts(&self, b: &saman::Blocking) -> podman::nested::NestedFacts {
        let read =
            |p: &str| eitri::read_string(b, Path::new(p), eitri::SMALL_FILE).unwrap_or_default();
        let uid = rustix::process::geteuid().as_raw();
        let ids = |file: &str| podman::nested::sub_ids(&read(file), &self.user, uid);
        podman::nested::NestedFacts {
            euid: uid,
            cgroup2: eitri::fs::present(b, Path::new("/sys/fs/cgroup/cgroup.controllers")),
            max_user_namespaces: read("/proc/sys/user/max_user_namespaces")
                .trim()
                .parse()
                .unwrap_or(0),
            apparmor_restricts: read("/proc/sys/kernel/apparmor_restrict_unprivileged_userns")
                .trim()
                == "1",
            sub_ids: ids("/etc/subuid").min(ids("/etc/subgid")),
            kernel: podman::nested::kernel(read("/proc/sys/kernel/osrelease").trim()),
            owner_off: self.nested_off,
        }
    }

    /// The bundle folder this runner's `serve` runs from ([`crate::serve::installed_bundle`]); none outside a bundle.
    fn installed_bundle(&self) -> Option<PathBuf> {
        crate::serve::installed_bundle(&self.root, &self.exe)
    }

    /// The platform on the fixture machine PROBE (`admit`'s rows).
    #[cfg(test)]
    pub(crate) fn from_probe(probe: Probe) -> LinuxPlatform {
        LinuxPlatform {
            name: probe.name.clone(),
            root: probe.folder.clone(),
            probe,
            prefix: "t".into(),
            hub_id: "hubA".into(),
            exe: PathBuf::from("/nonexistent/sleipnir"),
            kvm_projects: vec![],
            build_net_off: false,
            nested_off: false,
            user: String::new(),
            fs_matrix: None,
            disk_quota_gb: None,
            quota_unreadable: None,
            max_slots: crate::sync::slot::DEFAULT_MAX_SLOTS,
            end_tries: crate::serve::wait::END_TRIES,
            storage: super::Storage::default(),
            features: vec![],
            partition_said: AtomicBool::new(false),
            psi_armed: AtomicBool::new(false),
            logind: Default::default(),
            view_ok: false,
        }
    }

    /// The slice of the attempt with run id ID: under the timing slice for a timing job (its slice is there), else under
    /// the work slice.
    fn slice_of(&self, b: &saman::Blocking, id: &str) -> villa::Result<String> {
        let timing = slices::timing_job_slice(SLICE_ROOT, id)?;
        if eitri::fs::is_dir(b, self.probe.slice_dir(&timing)) {
            return Ok(timing);
        }
        slices::job_slice(SLICE_ROOT, id)
    }

    /// The container of the attempt with run id ID.
    fn container(&self, id: &str) -> String {
        format!("{}-{id}", self.prefix)
    }

    /// The relay sidecar's image, imported from the bundle's `drgnx-px-<arch>-linux-musl` beside this binary if it
    /// isn't there yet (tagged by content: a new bundle is a new image).
    fn px_image(&self, b: &saman::Blocking) -> villa::Result<String> {
        let arch = if std::env::consts::ARCH == "aarch64" {
            "arm64"
        } else {
            "amd64"
        };
        let dir = self.exe.parent().unwrap_or(Path::new("."));
        let bin = ferja::image::binary_for(dir, arch);
        let px = eitri::fs::read(b, &bin).map_err(|e| {
            villa::Error::unavailable(format!(
                "drgnx could not build its proxy image: {}: {e}",
                bin.display()
            ))
        })?;
        let env: Vec<_> = stig::vars();
        ferja::image::ensure_image(
            b,
            Path::new("podman"),
            &env,
            &ferja::image::image_tar(&px),
            PX_IMAGE_LIMIT,
        )
        .map_err(|e| {
            villa::Error::unavailable(format!("drgnx could not build its proxy image: {e}"))
        })
    }
}

impl Platform for LinuxPlatform {
    fn pressure_trigger(&self) -> bool {
        self.psi_armed.load(std::sync::atomic::Ordering::Acquire)
    }
    fn arm_pressure(
        &self,
        b: &saman::Blocking,
        watches: &[probe::Watch],
        wake: Box<dyn Fn() -> bool + Send>,
    ) -> villa::Result<()> {
        // the system file first; where the kernel refuses it, the runner's own cgroup (when it is delegated to us)
        let text = eitri::read_string(b, Path::new("/proc/self/cgroup"), eitri::SMALL_FILE)
            .unwrap_or_default();
        let own: Vec<PathBuf> = text
            .lines()
            .find_map(|l| l.strip_prefix("0::"))
            .map(|rel| {
                vec![
                    Path::new("/sys/fs/cgroup")
                        .join(rel.trim().trim_start_matches('/'))
                        .join(psi::CGROUP_MEMORY),
                ]
            })
            .unwrap_or_default();
        let work = self.probe.slice_dir(&format!("{SLICE_ROOT}-work.slice"));
        let users = ["app.slice", "session.slice"].map(|s| self.probe.manager.join(s));
        let mut triggers = vec![];
        for w in watches {
            let (kind, us) = (w.kind, w.stall_us);
            match w.file {
                probe::WatchFile::MemorySystem => triggers.extend(probe::arm_or_fallback(
                    b,
                    &psi::system(Path::new("/proc"), psi::Kind::Memory),
                    &own,
                    kind,
                    us,
                )),
                probe::WatchFile::IoSystem => triggers.extend(probe::arm_or_fallback(
                    b,
                    &psi::system(Path::new("/proc"), psi::Kind::Io),
                    &[],
                    kind,
                    us,
                )),
                probe::WatchFile::WorkMemory => triggers.extend(probe::arm_or_fallback(
                    b,
                    &psi::cgroup(&work, psi::Kind::Memory),
                    &[],
                    kind,
                    us,
                )),
                probe::WatchFile::WorkCpu => triggers.extend(probe::arm_or_fallback(
                    b,
                    &psi::cgroup(&work, psi::Kind::Cpu),
                    &[],
                    kind,
                    us,
                )),
                probe::WatchFile::UserMemory => {
                    for u in &users {
                        triggers.extend(probe::arm_or_fallback(
                            b,
                            &psi::cgroup(u, psi::Kind::Memory),
                            &[],
                            kind,
                            us,
                        ));
                    }
                }
                probe::WatchFile::UserCpu => {
                    for u in &users {
                        triggers.extend(probe::arm_or_fallback(
                            b,
                            &psi::cgroup(u, psi::Kind::Cpu),
                            &[],
                            kind,
                            us,
                        ));
                    }
                }
            }
        }
        let armed = !triggers.is_empty()
            && saman::spawn_thread("sleipnir-psi", move |_b| {
                // one thread waits on every trigger, with no timeout: the kernel's event is the only wake
                while let Ok(fired) = probe::wait_any(&triggers, None) {
                    if fired && !wake() {
                        return;
                    }
                }
            })
            .is_ok();
        self.psi_armed
            .store(armed, std::sync::atomic::Ordering::Release);
        if armed {
            Ok(())
        } else {
            Err(villa::Error::unavailable("no PSI trigger could be armed"))
        }
    }
    /// Linux reads PSI, so it has no pressure level of its own.
    fn pressure(&self) -> Option<forseti::safety::Level> {
        None
    }
    fn cgroups(&self) -> bool {
        true
    }
    fn podman_df(&self, b: &saman::Blocking) -> Option<String> {
        let out = crate::tool::limited(
            b,
            Path::new("podman"),
            &["system", "df", "--format", "json"],
            &[],
            Duration::from_secs(10),
        )
        .ok()?;
        String::from_utf8(out.stdout).ok()
    }
    fn pressure_read(&self, b: &saman::Blocking, jobs: &[String]) -> Option<probe::PressureRead> {
        let slices: Vec<(String, String)> = jobs
            .iter()
            .filter_map(|id| Some((id.clone(), self.slice_of(b, id).ok()?)))
            .collect();
        self.probe
            .pressure_read(b, &format!("{SLICE_ROOT}-work.slice"), &slices)
            .ok()
    }
    fn arm_presence(
        &self,
        b: &saman::Blocking,
        wake: Box<dyn Fn(super::super::presence::Seen) -> bool + Send>,
    ) -> villa::Result<()> {
        let source = crate::linux::logind::Logind::start(b, "sleipnir-logind", wake);
        let armed = source.is_some();
        *saman::lock(&self.logind) = source;
        if armed {
            Ok(())
        } else {
            Err(villa::Error::unavailable(
                "this host has no logind, so the machine is always away",
            ))
        }
    }
    fn machine(&self, b: &saman::Blocking, now: u64, limits: &Limits) -> io::Result<MachineState> {
        let mut state = self.probe.machine(b, now, limits)?;
        // what admission reads of the work disk: a read-only flip, a network filesystem, btrfs's unallocated bytes
        state.disk_health = crate::sync::fs::machine_readings(b, std::slice::from_ref(&self.root))
            .first()
            .map(|r| r.health())
            .unwrap_or_default();
        Ok(state)
    }

    fn limits(&self, b: &saman::Blocking, role: MachineRole) -> Limits {
        let mem = self.probe.memory(b).map(|m| m.total_mib).unwrap_or(0);
        let cores = self
            .probe
            .cpus_usable(b)
            .map(|c| c.len() as u32)
            .unwrap_or(1);
        Limits::for_role(role, mem, cores)
    }

    fn boot_id(&self, b: &saman::Blocking) -> String {
        self.probe.boot_id(b).unwrap_or_default()
    }

    fn contract(&self, b: &saman::Blocking) -> Result<Facts, Vec<Missing>> {
        probe::contract(b, &self.probe, Path::new("podman"))
    }

    /// Whether linger is on for this user (logind's live answer), so its jobs outlive the link.
    fn survives_link(&self, b: &saman::Blocking) -> bool {
        let uid = rustix::process::getuid().as_raw().to_string();
        run::limited(
            b,
            Path::new("loginctl"),
            &["show-user", &uid, "--property=Linger", "--value"],
            &[],
            run::SYSTEMCTL_LIMIT,
        )
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "yes")
    }

    /// podman's caps check (a container's memory, CPU and pid limits take), and `podman` as the feature once they do;
    /// then `gpu` and `kvm` where this user can open them ([`Probe::devices`]), and `account:admin` for an
    /// administrator's login.
    fn job_runner(&self, b: &saman::Blocking) -> (Option<String>, Option<String>, Vec<String>) {
        let env = crate::tool::tool_env_os(b, &[]);
        // a `podman info` that took longer than its bound is not known to refuse the caps: it is late, not a refusal
        let (limits, late) =
            match podman::check_limits(b, Path::new("podman"), &env, run::SYSTEMCTL_LIMIT) {
                Ok(_) => (None, None),
                Err(e) if e.kind() == villa::Kind::Timeout => (None, Some(e.to_string())),
                Err(e) => (Some(e.to_string()), None),
            };
        let mut features = if limits.is_none() && late.is_none() {
            vec!["podman".to_string()]
        } else {
            vec![]
        };
        features.extend(self.probe.devices(b, Path::new("/dev")));
        // the projects its own config lets use kvm, for the hub to read with the device (D2)
        features.extend(self.kvm_projects.iter().map(|p| format!("kvm-for:{p}")));
        // what its pool's file system does for a second build folder, as a real clone and a real mount found it: the hub
        // tells the user at `runner add` when neither is there ([`forseti::share::cold_text`])
        let share = crate::sync::share::probe(b, &self.root).facts;
        if share.reflink {
            features.push("fs-clone".into());
        }
        if share.overlay {
            features.push("fs-overlay".into());
        }
        // the matrix is on offer where its own config names one: a job that asks is placed only on such a runner
        if self.fs_matrix.is_some() {
            features.push("fs-matrix".into());
        }
        // the bundle folder it runs from (the installed release's), read-only to a job that asks: the install gate
        if self.installed_bundle().is_some() {
            features.push("installed-bundle".into());
        }
        // its own config keeps image builds off the network: the hub sends it none from the tree (placement decision 2)
        if self.build_net_off {
            features.push("build-net-off".into());
        }
        // `nested-containers`, or `nested-containers-no:WORD` saying why not (the runner list shows it); the hub
        // advertises it only on a `mine` runner where the user enabled it for the project
        features.push(podman::nested::fact(&self.nested_facts(b)));
        // an administrator's login is taken as any other; the runner list shows what that exposes
        if probe::is_admin(&probe::own_groups(b)) {
            features.push("account:admin".into());
        }
        (limits, late, features)
    }

    fn current_mib(&self, b: &saman::Blocking, id: &str) -> Option<u64> {
        let slice = self.slice_of(b, id).ok()?;
        self.probe.cgroup(b, &slice).ok().map(|c| c.need_mib())
    }

    /// The attempt's job slice, its `job.json` (its container's `podman run`), `sleipnir job-exec` in a transient
    /// service.
    fn launch(&self, b: &saman::Blocking, req: &LaunchReq) -> villa::Result<(String, u32)> {
        let (dir, meta) = (req.dir.as_path(), &req.meta);
        let id = &meta.r.job;
        // the attempt's slice, container, sidecar and label carry its run id: never shared by two attempts of the job
        let run = meta.r.run_id();
        crate::ownvar::carried(&req.env)?;
        let mut ra0 = RunnerArgs::runner(&self.prefix, &self.hub_id, "job.slice");
        ra0.own = req.env.clone();
        ra0.allowed = podman::allowed_for(
            meta.spec.project.as_str(),
            &self.features,
            &self.kvm_projects,
            self.build_net_off,
            self.nested_offered(b),
        );
        ra0.fs_matrix = self.fs_matrix.clone();
        ra0.installed_bundle = self.installed_bundle();
        // a `files` download is the runner's own command, with a proxy of its own: no container, no relay
        let files = super::artifacts::files_job(
            b,
            &self.root,
            &self.exe,
            dir,
            &req.src,
            &meta.spec,
            &req.net_hosts,
        )?;
        let canary = super::artifacts::canary_on_host(&meta.spec, req.image.as_deref());
        let mut plan = match (&files, canary) {
            (Some(argv), _) => super::artifacts::Plan::Host {
                argv: argv.clone(),
                env: vec![],
                cwd: None,
            },
            (None, Some(host)) => host,
            (None, None) => super::artifacts::prepare(
                b,
                &self.root,
                dir,
                &req.src,
                &meta.spec,
                &super::artifacts::Attempt {
                    id: &format!("{id}.{}", meta.r.attempt),
                    pooled: &req.pooled,
                    jobs: meta.jobs,
                },
                &ra0,
            )?,
        };
        // a fetch that has the hub's list downloads first, then runs its steps in the container with no network: the
        // attempt's one command is the runner's own `files-fetch` (a proxy of its own, the store first), which puts the
        // container's command in its place when the download has passed
        let download = match (&plan, meta.spec.derived.fetch.as_ref()) {
            (super::artifacts::Plan::Run(r), Some(f)) if f.list.is_some() => {
                r.out.as_ref().map(|out| {
                    let at = super::artifacts::DownloadAt {
                        root: &self.root,
                        exe: &self.exe,
                        dir,
                        src: &req.src,
                    };
                    super::artifacts::download_argv(b, &at, &meta.spec, &req.net_hosts, out)
                })
            }
            _ => None,
        }
        .transpose()?;
        // a stage that uses a cache with `stats` runs the stats command after its own, in the same container (the tool keeps
        // its counts in its server process): the output goes to a folder of the attempt's own, which job-exec reads at the
        // end. An artifact's build has none. (`list_units` plans too, and runs no job: it does not come here.)
        let mut cache_stats = None;
        if let super::artifacts::Plan::Run(r) = &mut plan
            && meta.spec.derived.build.is_none()
            && meta.spec.derived.caches.iter().any(|c| c.stats.is_some())
        {
            let host = dir.join("cache-stats");
            eitri::fs::create_dir_all(b, &host)
                .map_err(|e| villa::Error::io(format!("{}: {e}", host.display())))?;
            cache_stats = cachestats::attach(
                &meta.spec.derived.caches,
                &host,
                &mut r.argv,
                &mut r.outputs,
            );
        }
        let image = match (&plan, req.image.clone()) {
            (super::artifacts::Plan::Host { .. }, i) => i.unwrap_or_default(),
            (_, Some(i)) => i,
            (_, None) => {
                return Err(villa::Error::invalid(
                    "a runner job is a container job: it needs an image",
                ));
            }
        };
        if let Some(why) = crate::linux::confined::refusal(b) {
            return Err(villa::Error::refused(why));
        }
        image_here(b, Path::new("podman"), &meta.spec, &image, &self.name)?;
        // the job's own copy of the bundle's drgnx-key: each container relabels its mounts (`Z`); the container runs it,
        // so its write descriptor is kept out of the runner's other forks (hlaup)
        let own_copy = |name: &str| -> villa::Result<PathBuf> {
            let from = self.exe.with_file_name(name);
            let to = dir.join(name);
            hlaup::copy(b, &from, &to).map(|_| to).map_err(|e| {
                villa::Error::unavailable(format!(
                    "{name} from the bundle ({}): {e}",
                    from.display()
                ))
            })
        };
        let keys = if meta.spec.keys.is_empty() {
            None
        } else {
            Some(podman::KeyMounts {
                helper: own_copy("drgnx-key")?,
                vars: match &plan {
                    super::artifacts::Plan::Run(r) if !r.key_vars.is_empty() => r.key_vars.clone(),
                    _ => meta
                        .spec
                        .keys
                        .iter()
                        .map(|k| (k.clone(), k.clone()))
                        .collect(),
                },
            })
        };
        let hub_allow = if req.net_hosts.is_empty() || files.is_some() || download.is_some() {
            None
        } else {
            let text = req.net_hosts.join("\n") + "\n";
            crate::net::allow_list(&text)?;
            let f = dir.join(NET_ALLOW);
            eitri::replace_file(b, std::path::Path::new(&f), AsRef::<[u8]>::as_ref(&text))
                .map_err(|e| villa::Error::unavailable(format!("{NET_ALLOW}: {e}")))?;
            Some(f)
        };
        let parser =
            Parser::from_name(&req.parser).map_err(|e| villa::Error::unavailable(e.message()))?;
        slices::ensure_tree(b, SLICE_ROOT)?;
        // a timing job runs on the island: its slice is under the timing slice, out of the work slice's CPUs
        let slice = if matches!(meta.spec.lane, forseti::Lane::Timing { pinned: Some(_) }) {
            slices::timing_job_slice(SLICE_ROOT, &run)?
        } else {
            slices::job_slice(SLICE_ROOT, &run)?
        };
        // the job's slice is guarded at its limits before it starts, from the pool's one list (the pool is the only place that
        // names a property), and never throttled below them
        slices::set(b, &slice, &crate::serve::pool::job_limits(req.guard_mib))?;
        // when the kernel's OOM acts in the slice it ends the whole job, host-exec or container (a failure is told, and
        // the job starts: its processes are then killed one by one, as before)
        if let Err(e) = slices::start_whole_kill(b, &self.probe.manager, &slice) {
            annall::eline!("sleipnir serve: {slice}: no whole-job OOM kill: {e}");
        }
        let mut ra = RunnerArgs::runner(&self.prefix, &self.hub_id, &slice);
        ra.own = req.env.clone();
        // the opt-ins the user gave this job's project here (D2)
        ra.allowed = podman::allowed_for(
            meta.spec.project.as_str(),
            &self.features,
            &self.kvm_projects,
            self.build_net_off,
            self.nested_offered(b),
        );
        ra.fs_matrix = self.fs_matrix.clone();
        ra.installed_bundle = self.installed_bundle();
        ra.render_node = self.probe.render_node(b, Path::new("/dev"));
        ra.views = Some(dir.join("ro"));
        // phase B of an output-keyed stage: its own copy of the wrapper, and the table the runner wrote
        if let Some(v) = &req.view {
            ra.view = Some(podman::ViewMounts {
                helper: own_copy("drgnx-view")?,
                table: v.table.clone(),
                failures: v.failures.clone(),
                seen: v.seen.clone(),
            });
        }
        // `tmp = "disk"`: /tmp is a folder of the attempt's own, registered with it and gone with it
        if meta.spec.derived.tmp_disk {
            let tmp = dir.join("tmp");
            eitri::fs::create_dir_all(b, &tmp)
                .map_err(|e| villa::Error::io(format!("{}: {e}", tmp.display())))?;
            ra.tmp = Some(tmp);
        }
        // a networked or keyed job's relay: the sidecar's image from the bundle's binary, its name and its argv for the
        // helper (a keyed job reads its keys through it)
        let relay = if hub_allow.is_none() && keys.is_none() {
            None
        } else {
            Some(net_helper(&ra, &run, &self.px_image(b)?, keys.is_some())?)
        };
        let proxy = relay.as_ref().map(|r| r.0.clone());
        let caps = Caps {
            proxy,
            ..job_caps(req.guard_mib, image, req.pins.clone())
        };
        let keyed = keys.is_some();
        let subdir = if meta.spec.cwd == Path::new(".") {
            PathBuf::new()
        } else {
            meta.spec.cwd.clone()
        };
        // a container stage writes its tree in its own layer over the read-only slot (none for a private copy, which it
        // writes itself, or a host stage); the preset's report is read from that layer or from its output folder
        let (overlay, report) = match &plan {
            super::artifacts::Plan::Run(r) if !meta.spec.writes_tree => {
                let o = crate::linux::overlay::make(b, dir, "tree")?;
                // an old report is never read as this attempt's: one in an output that the stage writes directly goes now
                if let Some(rel) = meta.spec.derived.report.as_deref() {
                    crate::linux::overlay::clear_stale_report(
                        b,
                        rel,
                        &subdir,
                        &meta.spec.derived.outputs,
                        &r.outputs,
                    )?;
                }
                let report = meta.spec.derived.report.as_deref().map(|rel| {
                    crate::linux::overlay::report_file(
                        rel,
                        &subdir,
                        &meta.spec.derived.outputs,
                        &r.outputs,
                        &o.upper,
                    )
                });
                (Some(o), report)
            }
            _ => (None, None),
        };
        crate::linux::overlay::set_disk_cap(b, dir, meta.spec.disk_gib)?;
        let creq = ContainerReq {
            features: meta
                .spec
                .features
                .iter()
                .filter_map(|f| podman::Feature::parse(f))
                .collect(),
            image: match &plan {
                super::artifacts::Plan::Run(r) => r.image.clone(),
                super::artifacts::Plan::Host { .. } => "job".into(),
            },
            argv: match &plan {
                super::artifacts::Plan::Run(r) => r.argv.clone(),
                super::artifacts::Plan::Host { .. } => vec![],
            },
            worktree: req.src.to_path_buf(),
            subdir,
            job: run.clone(),
            net: hub_allow.is_some(),
            keys,
            runner: Some(RunnerMounts {
                writes_tree: meta.spec.writes_tree,
                overlay: overlay.clone(),
                outputs: match &plan {
                    super::artifacts::Plan::Run(r) => r.outputs.clone(),
                    _ => vec![],
                },
                caches: match &plan {
                    super::artifacts::Plan::Run(r) => r.caches.clone(),
                    _ => vec![],
                },
                git_ro: req.git_ro.clone(),
                jobserver: req.jobserver.clone(),
                trace: None,
                uses: match &plan {
                    super::artifacts::Plan::Run(r) => r.uses.clone(),
                    _ => vec![],
                },
                out: match &plan {
                    super::artifacts::Plan::Run(r) => r.out.clone(),
                    _ => None,
                },
                env: match &plan {
                    super::artifacts::Plan::Run(r) => r.env.clone(),
                    _ => vec![],
                },
            }),
        };
        // a traced container stage runs behind the njosn shim (recorded keys). It is traced only when the runner can serve
        // a listener and the job's own arguments hold the confinement the recorder relies on; else it runs as before and
        // the helper says why it recorded nothing
        let mut creq = creq;
        let mut record = None;
        if let (Some(tspec), super::artifacts::Plan::Run(r)) = (&meta.spec.derived.trace, &plan) {
            let mut rs = crate::linux::jobexec::RecordSpec {
                nonce: fresh_nonce(),
                untraced: meta.no_trace,
                mounts: njosn::MountTable::default(),
                trace: tspec.clone(),
                tables_dir: None,
                maps: vec![],
                lowers: vec![],
            };
            if rs.untraced.is_none() {
                rs.untraced = podman::trace::untraced_reason(&creq, njosn::probe::kernel().access);
            }
            if rs.untraced.is_none() {
                let shim = own_copy("drgnx-njosn")?;
                if let Some(m) = creq.runner.as_mut() {
                    m.trace = Some(podman::trace::TraceMounts {
                        shim,
                        sock: dir.join(crate::helper::recorder::SOCK),
                        nonce: rs.nonce,
                        probe_roots: tspec.tables.probe_roots.clone(),
                    });
                }
                let trial = podman::argv(&creq, &caps, &ra).map_err(podman::Refusal::into_error)?;
                if !podman::trace::access_args_ok(&trial) {
                    if let Some(m) = creq.runner.as_mut() {
                        m.trace = None;
                    }
                    rs.untraced = Some(forseti::recorded::NoTraceReason::NoAccess);
                }
            }
            if rs.untraced.is_none() {
                rs.mounts = podman::trace::mount_table(&creq);
                // the stage's script writes its tables in the first output folder (a layer's upper, if it has one)
                if let Some(first) = r.outputs.first() {
                    rs.tables_dir = Some(crate::linux::overlay::tables_folder(b, first)?);
                }
                rs.maps = r
                    .outputs
                    .iter()
                    .map(|o| {
                        (
                            PathBuf::from(&o.inside),
                            o.layer.as_ref().map_or(o.host.clone(), |l| l.upper.clone()),
                        )
                    })
                    .collect();
                // a layer's lower folder holds what cargo found fresh: its `.d` files are read there
                rs.lowers = r
                    .outputs
                    .iter()
                    .filter(|o| o.layer.is_some())
                    .map(|o| (PathBuf::from(&o.inside), o.host.clone()))
                    .collect();
            }
            record = Some(rs);
        }
        let container =
            podman::name_of(&ra.name_prefix, &run).map_err(|r| villa::Error::invalid(r.message))?;
        // a host stage (or an image build) runs its own command line; only a host stage has a folder and variables
        let (host_env, host_cwd, is_host) = match &plan {
            super::artifacts::Plan::Host { env, cwd, .. } => {
                (env.clone(), cwd.clone(), cwd.is_some())
            }
            super::artifacts::Plan::Run(_) => (vec![], None, false),
        };
        let (mut argv, own) = match &plan {
            super::artifacts::Plan::Host { argv, .. } => (argv.clone(), None),
            // layers of the runner's own: job-exec makes the container and mounts them, the command starts it
            super::artifacts::Plan::Run(_) => {
                crate::linux::jobexec::container_start(&creq, &caps, &ra, &container)?
            }
        };
        // the download phase first: its command, then `--` and the container's command
        if let Some(mut first) = download {
            first.push("--".to_string());
            first.append(&mut argv);
            argv = first;
        }
        let log = dir.join(LOG);
        JobExec {
            id: id.clone(),
            attempt: meta.r.attempt,
            machine: self.name.clone(),
            slice: slice.clone(),
            argv,
            env: host_env,
            cwd: host_cwd,
            log: log.clone(),
            state_logs: vec![],
            overlay,
            report,
            keyed,
            parser,
            expect: meta.spec.expect,
            grant: meta.grant,
            timeout_s: meta.spec.timeout_s,
            stall_s: meta.spec.derived.stall_s,
            silent_s: meta.spec.derived.silent_s,
            cpu_s: meta.spec.derived.cpu_s,
            cpu_runs: meta.spec.derived.cpu_runs,
            unit_from_argv: meta.spec.derived.unit_from_argv.clone(),
            // every runner job has its helper: the disk watch, and its keys and proxy when it has them
            helper: Some(HelperSpec {
                root: self.root.clone(),
                keys: meta.spec.keys.clone(),
                hub_allow,
                net: relay.as_ref().map(|r| r.0.clone()),
                sidecar_argv: relay.map(|r| r.1).unwrap_or_default(),
                container: (!is_host).then_some(container),
                record,
                ..HelperSpec::default()
            }),
            cache_stats,
            no_trace: meta.no_trace,
            own,
        }
        .write(b, dir)
        .map_err(|e| villa::Error::unavailable(format!("job.json: {e}")))?;
        let name = format!("{}-{id}-{}", self.prefix, meta.r.attempt);
        let unit = unit::start(
            b,
            &unit::UnitReq {
                unit: name,
                id: id.clone(),
                attempt: meta.r.attempt,
                slice,
                runtime_max_s: meta.spec.timeout_s + unit::UNIT_SLACK_S,
                log,
                env: vec![],
                argv: vec![
                    self.exe.display().to_string(),
                    "job-exec".into(),
                    dir.display().to_string(),
                ],
                binds_to: None,
                keyed,
            },
        )?;
        let pid = run::systemctl_ok(b, &["show", "--property=MainPID", "--value", &unit])
            .ok()
            .and_then(|p| p.parse::<u32>().ok())
            .unwrap_or(0);
        Ok((unit, pid))
    }

    /// ARGV in the attempt's own container (its image, source, caches and outputs; no keys, no network), to completion:
    /// its output. A host stage runs it in its folder. Bounded by [`UNITS_LIMIT`].
    fn list_units(
        &self,
        b: &saman::Blocking,
        req: &LaunchReq,
        argv: &[String],
    ) -> villa::Result<String> {
        let out = self.in_attempt(b, req, argv, UNITS_LIMIT)?;
        crate::serve::listing::listed(out.status.code(), &out.stdout, &out.stderr)
    }

    fn run_phase(
        &self,
        b: &saman::Blocking,
        req: &LaunchReq,
        argv: &[String],
    ) -> villa::Result<super::PhaseRun> {
        let out = self.in_attempt(b, req, argv, BUILD_LIMIT)?;
        let mut log = out.stdout;
        log.extend_from_slice(&out.stderr);
        Ok(super::PhaseRun {
            ok: out.status.success(),
            log,
        })
    }

    fn can_view(&self) -> bool {
        self.view_ok
    }

    fn view_classes(
        &self,
        b: &saman::Blocking,
        req: &LaunchReq,
    ) -> villa::Result<Option<crate::viewtable::MountClasses>> {
        if !self.view_ok {
            return Ok(None);
        }
        self.classes_of(b, req)
    }

    fn active(&self, b: &saman::Blocking, unit: &str) -> bool {
        unit::active(b, unit)
    }

    fn unit_state(&self, b: &saman::Blocking, unit: &str) -> super::UnitState {
        unit::state(b, unit)
    }

    fn kill(&self, b: &saman::Blocking, dir: &Path, id: &str) -> villa::Result<()> {
        if !has_container(b, dir) {
            return Ok(());
        }
        let name = self.container(id);
        run::limited(
            b,
            Path::new("podman"),
            &["kill", &name],
            &[],
            run::SYSTEMCTL_LIMIT,
        )
        .map(|_| ())
        .map_err(|e| villa::Error::unavailable(format!("podman kill {name}: {e}")))
    }

    fn pause(&self, b: &saman::Blocking, id: &str) -> villa::Result<()> {
        resize::pause(b, &self.container(id))
    }

    fn unpause(&self, b: &saman::Blocking, id: &str) -> villa::Result<()> {
        resize::unpause(b, &self.container(id))
    }

    fn reclaim(&self, b: &saman::Blocking, id: &str, file: &str, mib: u64) -> villa::Result<()> {
        let file = resize::container_cgroup(b, &self.container(id))?.join(file);
        eitri::write_in_place(b, &file, format!("{mib}M").as_bytes())
            .map_err(|e| villa::Error::io(format!("{}: {e}", file.display())))
    }

    fn weight_unit(&self, b: &saman::Blocking, id: &str) -> Option<String> {
        self.slice_of(b, id).ok()
    }

    fn set_properties(
        &self,
        b: &saman::Blocking,
        unit: &pool::Unit,
        props: &[(&'static str, String)],
    ) -> villa::Result<()> {
        let name = match unit {
            pool::Unit::Root => format!("{SLICE_ROOT}.slice"),
            pool::Unit::Work => format!("{SLICE_ROOT}-work.slice"),
            pool::Unit::Named(n) => n.clone(),
        };
        crate::linux::slices::set(b, &name, props)
    }

    fn hand_key(
        &self,
        b: &saman::Blocking,
        dir: &Path,
        name: &str,
        value: &[u8],
    ) -> io::Result<()> {
        crate::helper::keys::hand(b, &dir.join(HELPER_SOCK), name, value)
    }

    fn island_check(&self, b: &saman::Blocking, island: &str) -> villa::Result<()> {
        self.probe.island_cpuset(b)?;
        slices::island_whole_l3(b, Path::new("/sys/devices/system/cpu"), island)?;
        let usable = self
            .probe
            .cpus_usable(b)
            .map_err(|e| villa::Error::unavailable(format!("the usable CPUs: {e}")))?;
        let cpus = probe::parse_cpu_list(island)?;
        if let Some(c) = cpus.iter().find(|c| !usable.contains(c)) {
            return Err(villa::Error::invalid(format!(
                "the island {island} has CPU {c}, which this runner may not use"
            )));
        }
        if cpus.len() >= usable.len() {
            return Err(villa::Error::invalid(format!(
                "the island {island} leaves no CPU for work"
            )));
        }
        Ok(())
    }

    fn island(&self, b: &saman::Blocking, on: Option<&str>) -> villa::Result<()> {
        let by_systemd = self.probe.cpuset_by_systemd(b)?;
        let rest = match on {
            None => String::new(),
            Some(island) => {
                let usable = self
                    .probe
                    .cpus_usable(b)
                    .map_err(|e| villa::Error::unavailable(format!("the usable CPUs: {e}")))?;
                let isl = probe::parse_cpu_list(island)?;
                let rest: Vec<u32> = usable.into_iter().filter(|c| !isl.contains(c)).collect();
                slices::cpu_list(&rest)
            }
        };
        slices::island_on(
            b,
            &self.probe.manager,
            SLICE_ROOT,
            on.map(|i| (i, rest.as_str())),
            by_systemd,
            &self.partition_said,
        )
        .map(|_| ())
    }

    fn cleanup_pass(
        &self,
        _b2: &saman::Blocking,
        root: &Path,
        owner: &cleanup::Owner,
    ) -> Box<dyn FnOnce(&saman::Blocking) + Send> {
        let host = cleanup_host::SystemHost {
            prefix: self.prefix.clone(),
            hub_id: self.hub_id.clone(),
            root: root.to_path_buf(),
            work_dir: self.probe.slice_dir(&format!("{SLICE_ROOT}-work.slice")),
            timing_dir: self.probe.slice_dir(&format!("{SLICE_ROOT}-timing.slice")),
        };
        let owner = cleanup::OwnerBuf::of(owner);
        Box::new(move |b| cleanup::pass(b, &host, &owner.owner()))
    }

    fn df(&self, b: &saman::Blocking, root: &Path) -> io::Result<crate::sync::guard::Df> {
        // a test build's facts file sets the disk the guard sees, as it does the machine's
        #[cfg(feature = "test-hooks")]
        if eitri::fs::present(b, self.probe.folder.join(probe::TEST_MACHINE)) {
            let d = self.probe.disk_seen(b)?;
            let gb = crate::sync::guard::GB;
            return Ok(crate::sync::guard::Df {
                total: d.size_gb.saturating_mul(gb),
                avail: d.free_gb.saturating_mul(gb),
            });
        }
        crate::sync::guard::df(b, root)
    }

    fn btrfs_unallocated(&self, b: &saman::Blocking, root: &Path) -> Option<u64> {
        let mountinfo = eitri::read_string(
            b,
            std::path::Path::new("/proc/self/mountinfo"),
            eitri::SMALL_FILE,
        )
        .ok()?;
        let (fstype, source) = mount_of(&mountinfo, root)?;
        if fstype != "btrfs" {
            return None;
        }
        // a mapper name (`/dev/mapper/luks-…`) is a link to its `dm-N`, which sysfs lists
        let dev = eitri::fs::canonicalize(b, &source).unwrap_or_else(|_| PathBuf::from(&source));
        let name = dev.file_name()?.to_str()?;
        unallocated(b, Path::new("/sys/fs/btrfs"), name)
    }

    fn fs_readings(&self, b: &saman::Blocking, roots: &[PathBuf]) -> Vec<forseti::disk::FsReading> {
        let mut out = crate::sync::fs::machine_readings(b, roots);
        // the runner folder's file system, by what it can do (a real clone and a real mount), never by its name
        if let (Some(first), Some(root)) = (out.first_mut(), roots.first())
            && !crate::sync::share::shares_free(b, root)
        {
            first.notes.push(forseti::disk::DiskNote {
                level: forseti::disk::FsLevel::Warn,
                text: forseti::share::cold_text(),
                command: None,
            });
        }
        out
    }

    fn storage(&self) -> super::Storage {
        self.storage
    }

    fn disk_quota_gb(&self) -> Option<u64> {
        self.disk_quota_gb
    }

    fn disk_quota_unreadable(&self) -> Option<String> {
        self.quota_unreadable.clone()
    }

    fn io_pressure_missing(&self, b: &saman::Blocking) -> bool {
        psi::io_missing(b, Path::new("/proc"))
    }

    fn artifact_done(
        &self,
        b: &saman::Blocking,
        dir: &Path,
        spec: &forseti::JobSpec,
        passed: bool,
    ) -> villa::Result<super::ArtifactEnd> {
        super::artifacts::done(b, &self.root, dir, spec, passed)
    }

    fn attempt_ended(
        &self,
        b: &saman::Blocking,
        dir: &Path,
        spec: &forseti::JobSpec,
        attempt: &str,
    ) -> villa::Result<()> {
        super::artifacts::attempt_ended(b, &self.root, dir, spec, attempt)
    }

    fn max_slots(&self) -> u32 {
        self.max_slots
    }

    fn end_tries(&self) -> u32 {
        self.end_tries
    }

    fn telemetry_source(
        &self,
        b: &saman::Blocking,
    ) -> Option<(
        crate::serve::telemetry::Roots,
        Option<Box<dyn crate::serve::telemetry::GpuReader>>,
    )> {
        let roots = crate::serve::telemetry::Roots {
            proc: self.probe.proc_root.clone(),
            cgroup: self.probe.manager.clone(),
            folder: self.root.clone(),
        };
        // NVIDIA's library when the driver has it, else an amdgpu card's sysfs; neither: no GPU series. The static (musl)
        // runner bundle cannot load NVIDIA's glibc library, so it reads the sysfs card only.
        #[cfg(not(target_env = "musl"))]
        let nvml = crate::serve::telemetry_nvml::Nvml::load()
            .map(|g| Box::new(g) as Box<dyn crate::serve::telemetry::GpuReader>);
        #[cfg(target_env = "musl")]
        let nvml: Option<Box<dyn crate::serve::telemetry::GpuReader>> = None;
        let gpu = nvml.or_else(|| {
            crate::serve::telemetry::SysfsGpu::find(b, &self.probe.sys_root)
                .map(|g| Box::new(g) as Box<dyn crate::serve::telemetry::GpuReader>)
        });
        Some((roots, gpu))
    }

    fn job_cgroup(&self, b: &saman::Blocking, id: &str) -> Option<std::path::PathBuf> {
        let slice = self.slice_of(b, id).ok()?;
        Some(self.probe.slice_dir(&slice))
    }

    fn job_procs(&self, b: &saman::Blocking, id: &str, comm: &str) -> Option<u32> {
        let dir = self.job_cgroup(b, id)?;
        Some(count_procs(b, &dir, &self.probe.proc_root, comm, 3))
    }
}

/// The processes in the cgroup DIR and the cgroups under it (DEPTH levels) whose program is named COMM (`PROC_ROOT/<pid>/comm`).
/// An attempt's nonce: the shim sends it back, so only this attempt's container is taken. The hasher's keys are random per
/// process and per instance, which is all a nonce needs here (it names an attempt, it guards nothing secret).
fn fresh_nonce() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish()
}

fn count_procs(b: &saman::Blocking, dir: &Path, proc_root: &Path, comm: &str, depth: u8) -> u32 {
    let mut n = 0;
    if let Ok(pids) = eitri::read_string(b, &dir.join("cgroup.procs"), eitri::SMALL_FILE) {
        for pid in pids.lines() {
            let name = eitri::read_string(
                b,
                &proc_root.join(pid.trim()).join("comm"),
                eitri::SMALL_FILE,
            );
            if name.is_ok_and(|c| c.trim() == comm) {
                n += 1;
            }
        }
    }
    if depth > 0
        && let Ok(entries) = eitri::fs::read_dir(b, dir)
    {
        for e in entries.flatten() {
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                n += count_procs(b, &e.path(), proc_root, comm, depth - 1);
            }
        }
    }
    n
}

/// The file system type and source of the mount FOLDER is on, from MOUNTINFO (`/proc/self/mountinfo`): the longest
/// mount point that holds it.
pub(in crate::serve) fn mount_of(mountinfo: &str, folder: &Path) -> Option<(String, String)> {
    let mut best: Option<(usize, String, String)> = None;
    for line in mountinfo.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let mut r = right.split(' ');
        let (Some(point), Some(fstype), Some(source)) =
            (left.split(' ').nth(4), r.next(), r.next())
        else {
            continue;
        };
        // mountinfo escapes a space and the like as octal
        let point = point.replace("\\040", " ");
        if folder.starts_with(&point) && best.as_ref().is_none_or(|(n, _, _)| point.len() > *n) {
            best = Some((point.len(), fstype.to_string(), source.to_string()));
        }
    }
    best.map(|(_, t, s)| (t, s))
}

/// The bytes no chunk holds yet on the btrfs whose device is DEV (a name under `/sys/class/block`), from sysfs at
/// BTRFS (`/sys/fs/btrfs`): the devices' sizes less what each allocation class takes on disk (`disk_total`).
pub(in crate::serve) fn unallocated(b: &saman::Blocking, btrfs: &Path, dev: &str) -> Option<u64> {
    let read = |p: PathBuf| -> Option<u64> {
        eitri::read_string(b, std::path::Path::new(&p), eitri::SMALL_FILE)
            .ok()?
            .trim()
            .parse()
            .ok()
    };
    for fs_dir in eitri::fs::read_dir(b, btrfs).ok()?.flatten() {
        let devices = fs_dir.path().join("devices");
        if !eitri::fs::present(b, devices.join(dev)) {
            continue;
        }
        let mut size = 0u64;
        for d in eitri::fs::read_dir(b, &devices).ok()?.flatten() {
            // a block device's size is in 512-byte sectors
            size = size.saturating_add(read(d.path().join("size"))?.saturating_mul(512));
        }
        let mut taken = 0u64;
        for class in ["data", "metadata", "system"] {
            taken = taken.saturating_add(
                read(
                    fs_dir
                        .path()
                        .join("allocation")
                        .join(class)
                        .join("disk_total"),
                )
                .unwrap_or(0),
            );
        }
        return Some(size.saturating_sub(taken));
    }
    None
}

/// A networked job's relay as its `job.json` names it: the sidecar ([`podman::JobNet`]) and the sidecar's `podman`
/// arguments for the helper, for job ID under RA from the relay image IMAGE.
pub(in crate::serve) fn net_helper(
    ra: &RunnerArgs,
    id: &str,
    image: &str,
    keyed: bool,
) -> villa::Result<(podman::JobNet, Vec<String>)> {
    let names = podman::net_names(ra, id).map_err(|r| villa::Error::invalid(r.message))?;
    let argv = podman::sidecar_argv(&names, ra, image, keyed)
        .map_err(|r| villa::Error::invalid(r.message))?
        .into_iter()
        .map(|a| {
            a.into_string()
                .map_err(|_| villa::Error::invalid("a sidecar argument is not UTF-8"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok((
        podman::JobNet {
            sidecar: names.sidecar,
        },
        argv,
    ))
}

/// The caps of a container job in IMAGE, its memory its guard GUARD_MIB, its proxy pinning PINS. No CPU cap: the
/// grant's cores size only the job's `{jobs}`.
pub(in crate::serve) fn job_caps(guard_mib: u64, image: String, pins: Pins) -> Caps {
    Caps {
        images: vec![ContainerImage {
            name: "job".into(),
            image,
        }],
        memory: format!("{}M", guard_mib.max(6)),
        // no CPU quota: the job shares the CPU by `cpu.weight` and its jobserver tokens (the allocator design, 5.3.4);
        // its grant's cores size only its `{jobs}`
        cpus: None,
        pids: podman::pids_for(guard_mib),
        proxy: None,
        net_hosts: vec![],
        pins,
    }
}

/// Refuses the start of a job of SPEC in IMAGE when PODMAN has no such image on this machine (RUNNER): a job pulls none
/// (`--pull=never`), and podman's own words would read as the job's failure. Only for an image that the job's key names: an
/// image artifact is there by its commit.
fn image_here(
    b: &saman::Blocking,
    podman: &Path,
    spec: &forseti::JobSpec,
    image: &str,
    runner: &str,
) -> villa::Result<()> {
    if spec.image_digest().is_none() {
        return Ok(());
    }
    let ask = ["image", "exists", image];
    let out = run::limited(b, podman, &ask, &[], run::SYSTEMCTL_LIMIT)?;
    match out.status.code() {
        Some(0) => Ok(()),
        Some(1) => Err(villa::Error::unavailable(format!(
            "the image {image} is not on the runner {runner}, and a job pulls none: run `podman pull {image}` there as \
             the runner's user, or make the toolchain an image artifact whose Containerfile begins with `FROM {image}`"
        ))),
        _ => Err(villa::Error::unavailable(format!(
            "podman does not say whether the image {image} is on the runner {runner}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))),
    }
}

/// Whether the attempt in DIR runs in a container of its own: its `job.json` names the container the job's helper
/// watches. A host job (an image build: `podman build` run by job-exec itself) has none, and `podman kill NAME` for it
/// finds no container; unreadable, it is taken to have one (the kill is tried).
fn has_container(b: &saman::Blocking, dir: &Path) -> bool {
    let Ok(text) = eitri::read_string(b, &dir.join(crate::linux::jobexec::SPEC), eitri::SMALL_FILE)
    else {
        return true;
    };
    let Ok(spec) = serde_json::from_str::<serde_json::Value>(&text) else {
        return true;
    };
    spec["helper"]["container"].is_string()
}

/// This machine's platform on Linux ([`super::native`]).
pub(super) fn native_platform(
    b: &saman::Blocking,
    cfg: &Config,
    exe: &Path,
) -> villa::Result<Box<dyn Platform>> {
    Ok(Box::new(LinuxPlatform::new(b, cfg, exe)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] (a stand-in for podman; a job runs `--pull=never`) an image that the runner does not have refuses the start with the
    // image, the runner and what to do; a podman that gives no answer refuses it too, and an image that is there starts
    #[test]
    fn a_stage_whose_image_is_not_here_is_refused_with_what_to_do() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let key = format!("sha256:{}", "a".repeat(64));
            let image = format!("registry.example/own@{key}");
            let mut spec = crate::serve::tests_spec();
            spec.derived.toolchain = Some(key);
            let answers = |code: i32| {
                let p = t.path().join(format!("podman{code}"));
                let text = format!(
                    "#!/bin/sh\n[ \"$1 $2 $3\" = \"image exists {image}\" ] && exit {code}\nexit 9\n"
                );
                hlaup::write(b, &p, text).unwrap();
                p
            };
            assert!(image_here(b, &answers(0), &spec, &image, "r1").is_ok());
            let e = image_here(b, &answers(1), &spec, &image, "r1")
                .expect_err("the image is not there")
                .to_string();
            for word in [
                image.as_str(),
                "r1",
                &format!("podman pull {image}"),
                "image artifact",
            ] {
                assert!(e.contains(word), "{word}: {e}");
            }
            assert!(image_here(b, &answers(125), &spec, &image, "r1").is_err());
            // a job whose key names no image is not asked for
            spec.derived.toolchain = None;
            assert!(image_here(b, &answers(1), &spec, &image, "r1").is_ok());
        })
        .unwrap();
    }

    // [D] pure (a file; the switch proof run of 2026-12-12: an image build evicted by the ladder was killed with `podman
    // kill`, which found no container and held a control thread of `serve` for as long as podman's storage lock): a host
    // job, which has no container, is not killed through podman: job-exec stops it when it sees the kill reason
    #[test]
    fn a_host_build_has_no_container_to_kill() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let dir = |name: &str, job: &str| {
                let d = t.path().join(name);
                eitri::fs::create_dir_all(b, &d).unwrap();
                eitri::fs::write_atomic(b, &d.join(crate::linux::jobexec::SPEC), job).unwrap();
                d
            };
            let boxed = dir("a", r#"{"helper":{"container":"drgnx-j1"}}"#);
            let host = dir("b", r#"{"helper":{"container":null}}"#);
            let bare = dir("c", r#"{"helper":null}"#);
            assert!(
                has_container(b, &boxed),
                "a container job is killed with podman"
            );
            assert!(!has_container(b, &host), "a host build has none");
            assert!(!has_container(b, &bare), "a job with no helper has none");
            // not readable: tried
            assert!(has_container(b, &t.path().join("none")));
        })
        .unwrap();
    }

    // [D] pure (the switch proof run of 2026-12-12: a nextest stage with 16 test threads, each starting a hub, ended with
    // `OS can't spawn worker thread: Resource temporarily unavailable` under a fixed 512 processes, and two tests hung):
    // the process limit of a job grows with its memory cap, which is its share of the machine; a small job keeps 512
    #[test]
    fn the_process_limit_of_a_job_follows_its_memory_cap() {
        let caps = |mem_cap_mib| job_caps(mem_cap_mib, "img".into(), vec![]).pids;
        assert_eq!(caps(256), podman::PIDS, "a small job keeps the floor");
        assert!(caps(22_528) >= 16 * 1024, "{}", caps(22_528));
        assert!(caps(22_528) > caps(8_192));
    }

    // [D] pure (the c42 desktop, 2026-12-21: a build ran with `cpu.max` "100000 100000" on 24 idle cores, CPU pressure
    // 56 %): a runner's job has no CPU quota, whatever its grant's cores; it shares the CPU by `cpu.weight` and its
    // jobserver tokens (the allocator design, 5.3.4, work-conserving)
    #[test]
    fn a_runners_job_has_no_cpu_quota() {
        assert_eq!(job_caps(8192, "img".into(), vec![]).cpus, None);
    }
}

//! [`DarwinPlatform`]: a Mac runner. Host jobs (no containers, no keys) under Seatbelt, each attempt's job-exec in a
//! session of its own with a pid file (`darwin::attempt`: launchd can't take a job from an ssh login, spike S1). No
//! pause, grow or CPU weights; memory is watched, not kernel-enforced (the watchdog, M6).

use super::super::Config;
use super::super::attempts::{self, LOG};
use super::super::cleanup;
use super::{LaunchReq, Platform};
use crate::darwin::{jobexec, proxy, sandbox};
use crate::jobs::parse::Parser;
use crate::linux::jobexec::{HelperSpec, JobExec};
use forseti::{Limits, MachineRole, MachineState};
use hofr::{Facts, Missing};
use jord::darwin::{attempt, memwatch, pressure, probe, tools};
use std::io;
use std::os::fd::{AsFd, AsRawFd};
use std::path::{Path, PathBuf};

/// A Mac runner, in its own standard account.
pub struct DarwinPlatform {
    root: PathBuf,
    hub_id: String,
    name: String,
    /// What `runner add` allowed beyond the dedicated standard account.
    allow: probe::Allow,
    /// The `sleipnir` that runs job-exec.
    exe: PathBuf,
    /// The machine as last read (`hello`, `probe`, each `ready`'s re-read of the tools).
    raw: std::sync::Mutex<probe::Raw>,
    /// What the machine's own `runner.conf` says, read at the start, as a Linux runner reads it.
    owner: super::OwnerConf,
}

impl DarwinPlatform {
    pub fn new(b: &saman::Blocking, cfg: &Config, exe: &Path) -> villa::Result<DarwinPlatform> {
        pressure::start();
        Ok(DarwinPlatform {
            root: cfg.root.clone(),
            hub_id: cfg.hub_id.clone(),
            name: cfg.name.clone(),
            allow: cfg.allow,
            exe: exe.to_path_buf(),
            raw: std::sync::Mutex::new(probe::read(b, &cfg.root)),
            owner: super::OwnerConf::read(b, &cfg.root),
        })
    }

    /// The attempt folders of ID: an attempt's run id (`<job>_<n>`) names its one folder `<job>.<n>`; a plain job id
    /// names every attempt's.
    fn dirs_of(&self, b: &saman::Blocking, id: &str) -> Vec<PathBuf> {
        let Ok(rd) = eitri::fs::read_dir(b, attempts::jobs(&self.root)) else {
            return vec![];
        };
        let want = hofr::run_id_parts(id);
        rd.flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .rsplit_once('.')
                    .and_then(|(j, n)| Some((j.to_string(), n.parse::<u32>().ok()?)))
                    .is_some_and(|(j, n)| match want {
                        Some((job, attempt)) => j == job && n == attempt,
                        None => j == id,
                    })
            })
            .map(|e| e.path())
            .collect()
    }
}

/// Memory still free for new work, MiB: `kern.memorystatus_level` (the percentage available) of TOTAL.
fn available_mib(total: u64) -> u64 {
    let mut level: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>();
    // SAFETY: a NUL-terminated name and an int-sized buffer
    let rc = unsafe {
        libc::sysctlbyname(
            c"kern.memorystatus_level".as_ptr(),
            (&mut level as *mut libc::c_int).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return 0;
    }
    total * level.clamp(0, 100) as u64 / 100
}

/// A Mac has no units, containers or slices: the cleanup reads the attempt folders and removes nothing.
struct NoUnits<'a>(&'a Path);

impl cleanup::Host for NoUnits<'_> {
    fn seen(&self, b: &saman::Blocking, _owner: &cleanup::Owner) -> cleanup::Seen {
        cleanup::Seen {
            containers: serde_json::Value::Array(vec![]),
            units: vec![],
            folders: attempts::scan(b, self.0, &|units| {
                let up = units.iter().filter(|u| attempt::active(b, Path::new(u)));
                Some(up.map(|u| (*u).to_string()).collect())
            }),
            slices: None,
            ..cleanup::Seen::default()
        }
    }

    fn remove(&self, _b: &saman::Blocking, _r: &cleanup::Remove) -> villa::Result<()> {
        Ok(())
    }
}

/// What an attempt's command runs under: its environment, its folder and its Seatbelt profile.
struct Boxed {
    /// What runs in the box: the stage's argv as this Mac runs it.
    stage: crate::darwin::stage::Stage,
    env: Vec<(String, String)>,
    chdir: PathBuf,
    profile: PathBuf,
}

impl DarwinPlatform {
    /// The box of the attempt of REQ, its lent folders linked and its profile written: one for the job and for the
    /// listing of its units, so no command of the project runs outside it. PROXY_PORT is the job's one way out.
    fn boxed(
        &self,
        b: &saman::Blocking,
        req: &LaunchReq,
        proxy_port: Option<u16>,
        argv: &[String],
    ) -> villa::Result<Boxed> {
        let (dir, meta) = (req.dir.as_path(), &req.meta);
        let id = &meta.r.job;
        let (home, tmp) = sandbox::home_tmp(dir);
        for d in [&home, &tmp] {
            eitri::fs::create_dir_all(b, d)
                .map_err(|e| villa::Error::unavailable(format!("{}: {e}", d.display())))?;
        }
        let stage = crate::darwin::stage::prepare(
            b,
            &crate::darwin::stage::Given {
                dir,
                src: &req.src,
                cwd: &meta.spec.cwd,
                derived: &meta.spec.derived,
                disk_gib: meta.spec.disk_gib,
                jobs: meta.grant.cores,
                pooled: &req.pooled,
            },
            argv,
        )?;
        let marker = format!("{}/{id}/{}", self.hub_id, meta.r.attempt);
        let records = tools::records_for(b, &self.root, &meta.spec.features)?;
        let tools_dir = self.root.join("tools");
        let bin = self.root.join("bin");
        let shim = jord::darwin::brew::ensure_shim(b, &self.root, &self.exe)
            .map_err(|e| villa::Error::unavailable(format!("the brew shim: {e}")))?;
        let mut spec = sandbox::spec(&sandbox::Job {
            dir,
            src: &req.src,
            cwd: &meta.spec.cwd,
            writes_tree: meta.spec.writes_tree,
            marker: &marker,
            tools_dir: &tools_dir,
            tools: &records,
            bin: &bin,
            proxy_port,
        });
        spec.write.extend(stage.write.iter().cloned());
        // the stage's variables stand over the box's; the marker is the runner's
        for (name, value) in &stage.env {
            if name != memwatch::MARKER {
                spec.env.retain(|(n, _)| n != name);
                spec.env.push((name.clone(), value.clone()));
            }
        }
        let env = spec.env.clone();
        let ctx = gleipnir::Context {
            home: stig::var_os(stig::HOME_VAR)
                .map(PathBuf::from)
                .unwrap_or_default(),
            closed: vec![],
            open_inside_closed: vec![],
            user_sockets: vec![],
            run_parents: vec![],
            program_dirs: sandbox::PATH
                .split(':')
                .map(PathBuf::from)
                .chain([shim])
                .chain(
                    records
                        .iter()
                        .flat_map(|r| r.path.iter().map(PathBuf::from)),
                )
                .collect(),
            env_deny: vec![],
        };
        let valid = gleipnir::validate(b, spec, &ctx, gleipnir::spec::Target::Macos)
            .map_err(|r| villa::Error::unavailable(format!("the job's sandbox: {}", r.message)))?;
        // out of the probe's lock: `mac_context` reads the disk, and every reader of the facts takes that lock
        let (developer_dir, darwin_user_dir) = {
            let raw = saman::lock(&self.raw);
            (
                raw.developer_dir.text().to_string(),
                raw.darwin_user_dir.text().to_string(),
            )
        };
        let mac = sandbox::mac_context(b, &developer_dir, &darwin_user_dir)
            .map_err(|e| villa::Error::unavailable(format!("the job's profile: {e}")))?;
        let profile = gleipnir::sbpl::profile(&valid, &mac)
            .map_err(|r| villa::Error::unavailable(format!("the job's profile: {}", r.message)))?;
        let sb = dir.join("job.sb");
        eitri::replace_file(b, &sb, AsRef::<[u8]>::as_ref(&profile))
            .map_err(|e| villa::Error::unavailable(format!("job.sb: {e}")))?;
        Ok(Boxed {
            stage,
            env,
            chdir: valid.spec().chdir.clone(),
            profile: sb,
        })
    }
}

impl Platform for DarwinPlatform {
    fn machine(&self, b: &saman::Blocking, now: u64, limits: &Limits) -> io::Result<MachineState> {
        let (total, boot_id) = {
            let raw = saman::lock(&self.raw);
            (
                raw.memsize.text().trim().parse::<u64>().unwrap_or(0) / (1024 * 1024),
                raw.boot_session.text().to_string(),
            )
        };
        let disk = rustix::fs::statvfs(&self.root).map_err(io::Error::from)?;
        let gb = |blocks: u64| blocks * disk.f_frsize / 1_000_000_000;
        let batt = jord::linux::run::limited(
            b,
            Path::new("/usr/bin/pmset"),
            &["-g", "batt"],
            &[],
            jord::linux::run::SYSTEMCTL_LIMIT,
        )
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
        Ok(MachineState {
            name: self.name.clone(),
            role: limits.role,
            now,
            boot_id,
            mem_total_mib: total,
            mem_available_mib: available_mib(total),
            disk_free_gb: gb(disk.f_bavail),
            disk_total_gb: gb(disk.f_blocks),
            disk_unused_gib: 0,
            disk_health: crate::sync::fs::machine_readings(b, std::slice::from_ref(&self.root))
                .first()
                .map(|r| r.health())
                .unwrap_or_default(),
            on_ac: probe::on_ac(&batt),
            running: vec![],
            features: vec![],
            reachable: true,
            island: None,
        })
    }

    fn volumes(
        &self,
        b: &saman::Blocking,
        root: &Path,
        items: &[(String, PathBuf)],
    ) -> Vec<forseti::disk::real::Volume> {
        crate::sync::fs::volumes(b, root, items)
    }

    fn fs_readings(&self, b: &saman::Blocking, roots: &[PathBuf]) -> Vec<forseti::disk::FsReading> {
        crate::sync::fs::machine_readings(b, roots)
    }

    fn limits(&self, _b: &saman::Blocking, role: MachineRole) -> Limits {
        let raw = saman::lock(&self.raw);
        let mem = raw.memsize.text().trim().parse::<u64>().unwrap_or(0) / (1024 * 1024);
        let cores = raw.ncpu.text().trim().parse::<u32>().unwrap_or(1);
        Limits::for_role(role, mem, cores)
    }

    fn boot_id(&self, _b: &saman::Blocking) -> String {
        saman::lock(&self.raw).boot_session.text().to_string()
    }

    fn contract(&self, b: &saman::Blocking) -> Result<Facts, Vec<Missing>> {
        // read outside the lock: the probe runs commands, and the other calls read the last one meanwhile
        let mut fresh = probe::read(b, &self.root);
        fresh.keep_answered(&saman::lock(&self.raw));
        for (command, read_at) in &fresh.kept {
            annall::eline!(
                "sleipnir serve: no answer from `{command}` in {} s: its answer of {} s ago stays",
                probe::TOOL_LIMIT.as_secs(),
                fresh.read_at.saturating_sub(*read_at)
            );
        }
        *saman::lock(&self.raw) = fresh;
        probe::contract(&saman::lock(&self.raw), self.allow)
    }

    /// Always: an attempt runs in a session of its own, which outlives the link.
    fn survives_link(&self, _b: &saman::Blocking) -> bool {
        true
    }

    fn job_runner(&self, _b: &saman::Blocking) -> (Option<String>, Option<String>, Vec<String>) {
        (None, None, probe::features(&saman::lock(&self.raw)))
    }

    /// What the job's processes hold now: the watchdog's last scan (the sum of their physical footprint: no page cache,
    /// as on Linux), from the newest attempt's folder.
    fn current_mib(&self, b: &saman::Blocking, id: &str) -> Option<u64> {
        let attempt = |p: &PathBuf| {
            p.extension()
                .and_then(|e| e.to_str()?.parse::<u32>().ok())
                .unwrap_or(0)
        };
        let dir = self.dirs_of(b, id).into_iter().max_by_key(attempt)?;
        eitri::read_string(
            b,
            std::path::Path::new(&dir.join(jobexec::MEM_NOW)),
            eitri::SMALL_FILE,
        )
        .ok()?
        .trim()
        .parse()
        .ok()
    }

    fn launch(&self, b: &saman::Blocking, req: &LaunchReq) -> villa::Result<(String, u32)> {
        let (dir, meta) = (req.dir.as_path(), &req.meta);
        let id = &meta.r.job;
        if req.image.is_some() {
            return Err(villa::Error::unavailable(
                "a Mac runner runs host jobs: no container image",
            ));
        }
        if !meta.spec.keys.is_empty() {
            return Err(villa::Error::unavailable("a Mac runner never gets keys"));
        }
        if !req.env.is_empty() {
            return Err(villa::Error::unavailable(
                "a Mac job has no extra variables",
            ));
        }
        // a networked job's proxy port, bound here on both loopbacks so the profile names it and job-exec inherits it
        // (darwin::proxy)
        let net = if req.net_hosts.is_empty() {
            None
        } else {
            let text = req.net_hosts.join("\n") + "\n";
            crate::net::allow_list(&text)?;
            eitri::replace_file(
                b,
                std::path::Path::new(&dir.join(proxy::ALLOW)),
                AsRef::<[u8]>::as_ref(&text),
            )
            .map_err(|e| villa::Error::unavailable(format!("{}: {e}", proxy::ALLOW)))?;
            Some(
                proxy::bind()
                    .map_err(|e| villa::Error::unavailable(format!("the job's proxy port: {e}")))?,
            )
        };
        let parser =
            Parser::from_name(&req.parser).map_err(|e| villa::Error::unavailable(e.message()))?;
        let Boxed {
            stage,
            env,
            chdir,
            profile: sb,
        } = self.boxed(b, req, net.as_ref().map(|n| n.port), &meta.spec.command)?;
        for note in &stage.notes {
            crate::linux::jobexec::note_in_log(b, &dir.join(LOG), &note.to_string());
        }
        let mut argv = vec![
            jobexec::SANDBOX_EXEC.to_string(),
            "-f".into(),
            sb.display().to_string(),
        ];
        argv.extend(stage.argv);
        JobExec {
            id: id.clone(),
            attempt: meta.r.attempt,
            machine: self.name.clone(),
            slice: String::new(),
            argv,
            env,
            cwd: Some(chdir),
            log: dir.join(LOG),
            state_logs: vec![],
            overlay: None,
            report: stage.report,
            keyed: false,
            parser,
            expect: meta.spec.expect,
            grant: meta.grant,
            timeout_s: meta.spec.timeout_s,
            stall_s: None,
            silent_s: None,
            // macOS reads no CPU time of a job's processes (item 13: a child tree's rusage may follow); its wall box stands
            cpu_s: None,
            cpu_runs: 0,
            unit_from_argv: None,
            helper: net.as_ref().map(|n| HelperSpec {
                hub_allow: Some(dir.join(proxy::ALLOW)),
                proxy_fd: Some(n.v4.as_raw_fd()),
                proxy_v6_fd: n.v6.as_ref().map(|l| l.as_raw_fd()),
                proxy_port: Some(n.port),
                ..HelperSpec::default()
            }),
            cache_stats: None,
            no_trace: None,
            own: None,
            debug: false,
        }
        .write(b, dir)
        .map_err(|e| villa::Error::unavailable(format!("job.json: {e}")))?;
        let pid = attempt::launch(
            b,
            dir,
            &self.exe,
            &[std::ffi::OsStr::new("job-exec"), dir.as_os_str()],
            // a shared machine's jobs yield to its user, as Linux's CPU and IO weights of 20 do
            if req.role == MachineRole::Shared {
                10
            } else {
                0
            },
            &net.iter()
                .flat_map(|n| std::iter::once(n.v4.as_fd()).chain(n.v6.as_ref().map(|l| l.as_fd())))
                .collect::<Vec<_>>(),
        )
        .map_err(|e| villa::Error::unavailable(format!("job-exec: {e}")))?;
        Ok((dir.display().to_string(), pid))
    }

    /// A Mac makes no views, so its attempts never build first.
    fn run_phase(
        &self,
        _b: &saman::Blocking,
        _req: &LaunchReq,
        _argv: &[String],
    ) -> villa::Result<super::PhaseRun> {
        Err(villa::Error::unavailable(
            "a Mac runner makes no views, so it never builds first",
        ))
    }

    /// ARGV in the job's box (a Mac runs no container), with no network, within two minutes of no progress.
    fn list_units(
        &self,
        b: &saman::Blocking,
        req: &LaunchReq,
        argv: &[String],
    ) -> villa::Result<String> {
        // no proxy: the listing has no network
        let boxed = self.boxed(b, req, None, argv)?;
        let out = sandbox::listing(
            b,
            Path::new(jobexec::SANDBOX_EXEC),
            &boxed.profile,
            &boxed.env,
            &boxed.chdir,
            &boxed.stage.argv,
            std::time::Duration::from_secs(120),
        )?;
        super::super::listing::listed(out.status.code(), &out.stdout, &out.stderr)
    }

    fn active(&self, b: &saman::Blocking, unit: &str) -> bool {
        attempt::active(b, Path::new(unit))
    }

    fn kill(
        &self,
        b: &saman::Blocking,
        dir: &Path,
        id: &str,
        _w: &jord::linux::resize::KillWrites,
    ) -> villa::Result<()> {
        self.end(b, dir, id)
    }

    /// The signal goes to the process group, which job-exec is in too.
    fn end(&self, b: &saman::Blocking, _dir: &Path, id: &str) -> villa::Result<()> {
        for d in self.dirs_of(b, id) {
            attempt::kill(b, &d)
                .map_err(|e| villa::Error::unavailable(format!("{}: {e}", d.display())))?;
        }
        Ok(())
    }

    fn pause(&self, _b: &saman::Blocking, _id: &str) -> villa::Result<()> {
        Err(villa::Error::unavailable("a Mac runner doesn't pause jobs"))
    }

    fn unpause(&self, _b: &saman::Blocking, _id: &str) -> villa::Result<()> {
        Err(villa::Error::unavailable("a Mac runner doesn't pause jobs"))
    }

    fn weight_unit(&self, _b: &saman::Blocking, _id: &str) -> Option<String> {
        None
    }

    fn hand_key(
        &self,
        _b: &saman::Blocking,
        _dir: &Path,
        _name: &str,
        _value: &[u8],
    ) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "a Mac runner never gets keys",
        ))
    }

    /// Processes left by this hub's attempts that no longer run (the start-up sweep: under setsid, nothing like
    /// launchd's group cleanup); no units or containers on a Mac. Attempt folders and bundles are the disk engine's.
    fn cleanup_pass(
        &self,
        _b2: &saman::Blocking,
        root: &Path,
        owner: &cleanup::Owner,
    ) -> Box<dyn FnOnce(&saman::Blocking) + Send> {
        let (hub_id, root) = (self.hub_id.clone(), root.to_path_buf());
        let owner = cleanup::OwnerBuf::of(owner);
        Box::new(move |b| {
            // SAFETY: getpid has no failure
            let me = unsafe { libc::getpid() };
            let runs = |job: &str, n: u32| attempt::active(b, &attempts::dir(&root, job, n));
            memwatch::kill_all(&memwatch::strays(&memwatch::marked(b, me), &hub_id, runs));
            cleanup::pass(b, &NoUnits(&root), &owner.owner());
        })
    }

    /// The kernel's memory-pressure event (no PSI on a Mac).
    fn pressure(&self) -> Option<forseti::safety::Level> {
        Some(pressure::level())
    }

    /// The loop reads the pressure level itself; a Mac has no PSI trigger to wake it.
    fn pressure_trigger(&self) -> bool {
        false
    }

    fn arm_pressure(
        &self,
        _b: &saman::Blocking,
        _watches: &[jord::linux::probe::Watch],
        _wake: Box<dyn Fn() -> bool + Send>,
    ) -> villa::Result<()> {
        Err(villa::Error::unavailable("a Mac has no PSI triggers"))
    }

    /// A Mac reads no pressure files: the controller holds on the estimates alone.
    fn pressure_read(
        &self,
        _b: &saman::Blocking,
        _jobs: &[String],
    ) -> Option<jord::linux::probe::PressureRead> {
        None
    }

    fn arm_presence(
        &self,
        _b: &saman::Blocking,
        _wake: Box<dyn Fn(jord::sessions::Seen) -> bool + Send>,
    ) -> villa::Result<()> {
        Err(villa::Error::unavailable(
            "a Mac runner has no source of sessions, so the machine is always away",
        ))
    }

    /// A Mac makes no views ([`Platform::run_phase`]).
    fn can_view(&self) -> bool {
        false
    }

    fn view_classes(
        &self,
        _b: &saman::Blocking,
        _req: &LaunchReq,
    ) -> villa::Result<Option<jord::viewtable::MountClasses>> {
        Ok(None)
    }

    /// The look is one signal to a process group, so it cannot fail.
    fn unit_state(&self, b: &saman::Blocking, unit: &str) -> super::UnitState {
        if self.active(b, unit) {
            super::UnitState::Up
        } else {
            super::UnitState::Down
        }
    }

    fn reclaim(
        &self,
        _b: &saman::Blocking,
        _id: &str,
        _file: &str,
        _mib: u64,
    ) -> villa::Result<()> {
        Err(villa::Error::unavailable(
            "a Mac has no cgroups, so no memory of a job can be reclaimed",
        ))
    }

    fn cgroups(&self) -> bool {
        false
    }

    fn set_properties(
        &self,
        _b: &saman::Blocking,
        _unit: &crate::serve::pool::Unit,
        _props: &[(&'static str, String)],
    ) -> villa::Result<()> {
        Err(villa::Error::unavailable(
            "a Mac has no cgroups, so no job has properties to set",
        ))
    }

    fn island_check(&self, _b: &saman::Blocking, island: &str) -> villa::Result<()> {
        Err(villa::Error::unavailable(format!(
            "a Mac has no timing lane (--island {island})"
        )))
    }

    /// Off is what a Mac always is; on is refused.
    fn island(&self, b: &saman::Blocking, on: Option<&str>) -> villa::Result<()> {
        match on {
            None => Ok(()),
            Some(island) => self.island_check(b, island),
        }
    }

    fn df(&self, b: &saman::Blocking, root: &Path) -> io::Result<crate::sync::guard::Df> {
        crate::sync::guard::df(b, root)
    }

    /// A Mac runner runs no containers, so podman holds nothing here.
    fn podman_df(&self, _b: &saman::Blocking) -> Option<String> {
        None
    }

    fn storage(&self) -> super::Storage {
        self.owner.storage
    }

    fn disk_quota_gb(&self) -> Option<u64> {
        self.owner.disk_quota_gb
    }

    fn disk_quota_unreadable(&self) -> Option<String> {
        self.owner.quota_unreadable.clone()
    }

    /// A Mac has no PSI at all, IO included.
    fn io_pressure_missing(&self, _b: &saman::Blocking) -> bool {
        true
    }

    fn max_slots(&self) -> u32 {
        self.owner.max_slots
    }

    fn end_tries(&self) -> u32 {
        self.owner.end_tries
    }

    fn artifact_done(
        &self,
        _b: &saman::Blocking,
        _dir: &Path,
        _spec: &forseti::JobSpec,
        _passed: bool,
    ) -> villa::Result<super::ArtifactEnd> {
        Err(villa::Error::unavailable(
            "a Mac runner keeps no image artifacts",
        ))
    }

    /// The links to the folders lent to the attempt go: the folders are no longer its own. A Mac keeps no private cache.
    fn attempt_ended(
        &self,
        b: &saman::Blocking,
        dir: &Path,
        _spec: &forseti::JobSpec,
        _attempt: &str,
    ) -> villa::Result<()> {
        sandbox::unlink_pooled(b, dir)
    }

    /// A Mac has no cgroup tree or `/proc` files: no series here.
    fn telemetry_source(
        &self,
        _b: &saman::Blocking,
    ) -> Option<(
        crate::serve::telemetry::Roots,
        Option<Box<dyn crate::serve::telemetry::GpuReader>>,
    )> {
        None
    }

    fn job_cgroup(&self, _b: &saman::Blocking, _id: &str) -> Option<PathBuf> {
        None
    }

    fn job_procs(&self, _b: &saman::Blocking, _id: &str, _comm: &str) -> Option<u32> {
        None
    }
}

/// This machine's platform on a Mac ([`super::native`]).
pub(super) fn native_platform(
    b: &saman::Blocking,
    cfg: &Config,
    exe: &Path,
) -> villa::Result<Box<dyn Platform>> {
    Ok(Box::new(DarwinPlatform::new(b, cfg, exe)?))
}

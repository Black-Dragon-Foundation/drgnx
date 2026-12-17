//! [`DarwinPlatform`]: a Mac runner. Host jobs (no containers, no keys) under Seatbelt, each attempt's job-exec in a
//! session of its own with a pid file (`darwin::attempt`: launchd can't take a job from an ssh login, spike S1). No
//! pause, grow or CPU weights; memory is watched, not kernel-enforced (the watchdog, M6).

use super::super::Config;
use super::super::attempts::{self, LOG};
use super::super::cleanup;
use super::{LaunchReq, Platform};
use crate::darwin::{attempt, jobexec, memwatch, pressure, probe, proxy, sandbox, tools};
use crate::linux::jobexec::{HelperSpec, JobExec};
use crate::linux::parse::Parser;
use crate::linux::reserve::{self, Reservations};
use crate::linux::resize::{Resize, Sized};
use crate::proto::{Facts, Missing};
use forseti::{Limits, MachineState, Profile};
use std::fs;
use std::io;
use std::os::fd::{AsFd, AsRawFd};
use std::path::{Path, PathBuf};

/// A Mac runner, in its own standard account.
pub struct DarwinPlatform {
    root: PathBuf,
    hub_id: String,
    name: String,
    profile: Profile,
    /// What `runner add` allowed beyond the dedicated standard account.
    allow: probe::Allow,
    /// The `sleipnir` that runs job-exec.
    exe: PathBuf,
    /// The machine as last read (`hello`, `probe`, each `ready`'s re-read of the tools).
    raw: std::sync::Mutex<probe::Raw>,
}

impl DarwinPlatform {
    pub fn new(cfg: &Config, exe: &Path) -> villa::Result<DarwinPlatform> {
        pressure::start();
        Ok(DarwinPlatform {
            root: cfg.root.clone(),
            hub_id: cfg.hub_id.clone(),
            name: cfg.name.clone(),
            profile: cfg.profile,
            allow: cfg.allow,
            exe: exe.to_path_buf(),
            raw: std::sync::Mutex::new(probe::read(&cfg.root)),
        })
    }

    fn scheduler(&self) -> String {
        format!("drgnx-{}", self.hub_id)
    }

    /// The attempt folders of job ID.
    fn dirs_of(&self, b: &saman::Blocking, id: &str) -> Vec<PathBuf> {
        let Ok(rd) = eitri::fs::read_dir(b, attempts::jobs(&self.root)) else {
            return vec![];
        };
        rd.flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .rsplit_once('.')
                    .is_some_and(|(j, n)| j == id && n.parse::<u32>().is_ok())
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
    fn seen(&self, _b: &saman::Blocking, _owner: &cleanup::Owner) -> cleanup::Seen {
        cleanup::Seen {
            containers: serde_json::Value::Array(vec![]),
            units: vec![],
            folders: attempts::scan(self.0, &|unit: &str| attempt::active(Path::new(unit))),
            slices: None,
            ..cleanup::Seen::default()
        }
    }

    fn remove(&self, _b: &saman::Blocking, _r: &cleanup::Remove) -> villa::Result<()> {
        Ok(())
    }
}

impl Platform for DarwinPlatform {
    fn machine(
        &self,
        _b: &saman::Blocking,
        now: u64,
        _limits: &Limits,
    ) -> io::Result<MachineState> {
        let (total, boot_id) = {
            let raw = saman::lock(&self.raw);
            (
                raw.memsize.trim().parse::<u64>().unwrap_or(0) / (1024 * 1024),
                raw.boot_session.clone(),
            )
        };
        let disk = rustix::fs::statvfs(&self.root).map_err(io::Error::from)?;
        let gb = |blocks: u64| blocks * disk.f_frsize / 1_000_000_000;
        let batt = crate::linux::run::limited(
            Path::new("/usr/bin/pmset"),
            &["-g", "batt"],
            &[],
            crate::linux::run::SYSTEMCTL_LIMIT,
        )
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
        let others = self
            .reservations()
            .read_others(&self.scheduler())
            .into_iter()
            .filter(|r| r.boot_id == boot_id && reserve::alive(r.pid, r.start_time))
            .collect();
        Ok(MachineState {
            name: self.name.clone(),
            profile: self.profile,
            now,
            boot_id,
            mem_total_mib: total,
            mem_available_mib: available_mib(total),
            psi: Default::default(),
            disk_free_gb: gb(disk.f_bavail),
            disk_total_gb: gb(disk.f_blocks),
            disk_unused_gib: 0,
            disk_health: crate::sync::fs::machine_readings(std::slice::from_ref(&self.root))
                .first()
                .map(|r| r.health())
                .unwrap_or_default(),
            on_ac: probe::on_ac(&batt),
            last_start: None,
            last_start_small: false,
            running: vec![],
            features: vec![],
            reachable: true,
            others,
            island: None,
        })
    }

    fn fs_readings(
        &self,
        _b: &saman::Blocking,
        roots: &[PathBuf],
    ) -> Vec<forseti::disk::FsReading> {
        crate::sync::fs::machine_readings(roots)
    }

    fn limits(&self, _b: &saman::Blocking, profile: Profile) -> Limits {
        let raw = saman::lock(&self.raw);
        let mem = raw.memsize.trim().parse::<u64>().unwrap_or(0) / (1024 * 1024);
        let cores = raw.ncpu.trim().parse::<u32>().unwrap_or(1);
        Limits::for_profile(profile, mem, cores)
    }

    fn boot_id(&self, _b: &saman::Blocking) -> String {
        saman::lock(&self.raw).boot_session.clone()
    }

    fn contract(&self, _b: &saman::Blocking) -> Result<Facts, Vec<Missing>> {
        // read outside the lock: the probe runs commands, and the other calls read the last one meanwhile
        let fresh = probe::read(&self.root);
        *saman::lock(&self.raw) = fresh;
        let others = self
            .reservations()
            .read_others(&self.scheduler())
            .into_iter()
            .map(|r| r.scheduler)
            .collect();
        probe::contract(&saman::lock(&self.raw), others, self.allow)
    }

    /// Always: an attempt runs in a session of its own, which outlives the link.
    fn survives_link(&self, _b: &saman::Blocking) -> bool {
        true
    }

    fn job_runner(&self, _b: &saman::Blocking) -> (Option<String>, Option<String>, Vec<String>) {
        (None, None, probe::features(&saman::lock(&self.raw)))
    }

    /// Under the runner root (a Mac has no `$XDG_RUNTIME_DIR`).
    fn reservations(&self, _b: &saman::Blocking) -> Reservations {
        Reservations::at(&self.root.join("run"))
    }

    fn start_time(&self, _b: &saman::Blocking, pid: u32) -> io::Result<u64> {
        reserve::start_time(pid)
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
        let (home, tmp) = sandbox::home_tmp(dir);
        for d in [&home, &tmp] {
            eitri::fs::create_dir_all(b, d)
                .map_err(|e| villa::Error::unavailable(format!("{}: {e}", d.display())))?;
        }
        let marker = format!("{}/{id}/{}", self.hub_id, meta.r.attempt);
        let records = tools::records_for(&self.root, &meta.spec.features)?;
        let tools_dir = self.root.join("tools");
        let bin = self.root.join("bin");
        let shim = crate::darwin::brew::ensure_shim(b, &self.root, &self.exe)
            .map_err(|e| villa::Error::unavailable(format!("the brew shim: {e}")))?;
        let spec = sandbox::spec(&sandbox::Job {
            dir,
            src: &req.src,
            cwd: &meta.spec.cwd,
            writes_tree: meta.spec.writes_tree,
            marker: &marker,
            tools_dir: &tools_dir,
            tools: &records,
            bin: &bin,
            proxy_port: net.as_ref().map(|n| n.port),
        });
        let env = spec.env.clone();
        let ctx = gleipnir::Context {
            home: std::env::var_os(stig::HOME_VAR)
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
        let valid = gleipnir::validate(spec, &ctx, gleipnir::spec::Target::Macos)
            .map_err(|r| villa::Error::unavailable(format!("the job's sandbox: {}", r.message)))?;
        let mac = {
            let raw = saman::lock(&self.raw);
            sandbox::mac_context(&raw.developer_dir, &raw.darwin_user_dir)
                .map_err(|e| villa::Error::unavailable(format!("the job's profile: {e}")))?
        };
        let profile = gleipnir::sbpl::profile(&valid, &mac)
            .map_err(|r| villa::Error::unavailable(format!("the job's profile: {}", r.message)))?;
        let sb = dir.join("job.sb");
        eitri::replace_file(std::path::Path::new(&sb), AsRef::<[u8]>::as_ref(&profile))
            .map_err(|e| villa::Error::unavailable(format!("job.sb: {e}")))?;
        let mut argv = vec![
            jobexec::SANDBOX_EXEC.to_string(),
            "-f".into(),
            sb.display().to_string(),
        ];
        argv.extend(meta.spec.command.iter().cloned());
        JobExec {
            id: id.clone(),
            attempt: meta.r.attempt,
            machine: self.name.clone(),
            slice: String::new(),
            argv,
            env,
            cwd: Some(valid.spec().chdir.clone()),
            log: dir.join(LOG),
            state_logs: vec![],
            overlay: None,
            report: None,
            keyed: false,
            parser,
            expect: meta.spec.expect,
            grant: meta.grant,
            timeout_s: meta.spec.timeout_s,
            stall_s: None,
            silent_s: None,
            // macOS reads no CPU time of a job's processes (item 13: a child tree's rusage may follow); its wall box stands
            cpu_s: None,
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
        }
        .write(dir)
        .map_err(|e| villa::Error::unavailable(format!("job.json: {e}")))?;
        let pid = attempt::launch(
            dir,
            &self.exe,
            &[std::ffi::OsStr::new("job-exec"), dir.as_os_str()],
            // a workstation's jobs yield to its user, as Linux's CPU and IO weights of 20 do
            if self.profile == Profile::Workstation {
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

    /// ARGV in the attempt's source, as a host command (a Mac runs no container), within two minutes.
    fn list_units(
        &self,
        _b: &saman::Blocking,
        req: &LaunchReq,
        argv: &[String],
    ) -> villa::Result<String> {
        let Some(program) = argv.first() else {
            return Err(villa::Error::invalid("the units command is empty"));
        };
        let mut args = vec![
            "-c".to_string(),
            "cd \"$1\" && shift && exec \"$@\"".to_string(),
            "sh".to_string(),
            req.src.display().to_string(),
            program.clone(),
        ];
        args.extend(argv[1..].iter().cloned());
        let out = crate::tool::limited(
            Path::new("sh"),
            &args,
            &[],
            std::time::Duration::from_secs(120),
        )?;
        if !out.status.success() {
            return Err(villa::Error::unavailable(format!(
                "the units command exited {}",
                out.status
            )));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn active(&self, _b: &saman::Blocking, unit: &str) -> bool {
        attempt::active(Path::new(unit))
    }

    fn kill(&self, b: &saman::Blocking, _dir: &Path, id: &str) -> villa::Result<()> {
        for d in self.dirs_of(b, id) {
            attempt::kill(&d)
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

    fn grow_candidate(
        &self,
        _b: &saman::Blocking,
        _id: &str,
        _cap_mib: u64,
        _max_mib: u64,
    ) -> Option<Sized> {
        None
    }

    fn sized(
        &self,
        _b: &saman::Blocking,
        _id: &str,
        _cap_mib: u64,
        _max_mib: u64,
    ) -> Option<Sized> {
        None
    }

    fn resize(&self, _b: &saman::Blocking, _r: &Resize) -> villa::Result<()> {
        Err(villa::Error::unavailable(
            "a Mac runner doesn't resize jobs",
        ))
    }

    fn weight_unit(&self, _b: &saman::Blocking, _id: &str) -> Option<String> {
        None
    }

    fn set_weight(&self, _b: &saman::Blocking, _unit: &str, _w: u32) -> villa::Result<()> {
        Err(villa::Error::unavailable("a Mac runner has no CPU weights"))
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
            let runs = |job: &str, n: u32| attempt::active(&attempts::dir(&root, job, n));
            memwatch::kill_all(&memwatch::strays(&memwatch::marked(me), &hub_id, runs));
            cleanup::pass(b, &NoUnits(&root), &owner.owner());
        })
    }

    /// The kernel's memory-pressure event (no PSI on a Mac).
    fn pressure(&self) -> Option<forseti::safety::Level> {
        Some(pressure::level())
    }
}

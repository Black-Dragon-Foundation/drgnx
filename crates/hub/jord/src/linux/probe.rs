//! The machine probe: what a scheduler needs to know about this machine, read from `/proc`, `/sys` and the cgroup
//! files, and the runner contract a host must meet before it runs a job.
//!
//! Every reader takes its roots from [`Probe`], so the tests point them at fixture trees; [`Probe::system`] is the
//! real machine.

use super::psi;
pub use super::psi::{Pressure, PsiLine, parse as parse_pressure};
use super::run;
use forseti::share::ShareFacts;
use forseti::{Limits, MachineState};
// what a host is once it meets the contract, and one thing it lacks with its fix: the `probe-result` and `hello-ok`
// frames carry them
use hofr::{Facts, Missing};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Whether this user may read and write P.
fn usable(_b: &saman::Blocking, p: &Path) -> bool {
    rustix::fs::access(
        p,
        rustix::fs::Access::READ_OK | rustix::fs::Access::WRITE_OK,
    )
    .is_ok()
}

/// The names in DIR that start with PREFIX, sorted.
fn named(b: &saman::Blocking, dir: &Path, prefix: &str) -> Vec<String> {
    let mut v: Vec<String> = eitri::fs::read_dir(b, dir)
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with(prefix))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// Test builds only: the file in the runner folder whose figures stand in for the host's in [`Probe::machine`].
#[cfg(feature = "test-hooks")]
pub const TEST_MACHINE: &str = "test-machine.json";

/// Where the probe reads, and who it reads for.
#[derive(Clone, Debug)]
pub struct Probe {
    /// The machine's name in a `MachineState`.
    pub name: String,
    /// `/proc`.
    pub proc_root: PathBuf,
    /// `/sys`.
    pub sys_root: PathBuf,
    /// The user manager's cgroup directory (`/sys/fs/cgroup/user.slice/user-U.slice/user@U.service`): our slices
    /// live under it.
    pub manager: PathBuf,
    /// `$XDG_RUNTIME_DIR`: a graphical session's sockets.
    pub runtime_dir: PathBuf,
    /// The runner folder; its filesystem's free space is the disk the jobs use.
    pub folder: PathBuf,
    /// The slice root (`drgnx-runner`): our slices are `<root>.slice` and `<root>-*.slice`.
    pub slice_root: String,
}

impl Probe {
    /// The real machine, with its slices under SLICE_ROOT and its jobs' disk at FOLDER.
    pub fn system(
        b: &saman::Blocking,
        name: &str,
        slice_root: &str,
        folder: &Path,
    ) -> io::Result<Probe> {
        let uid = rustix::process::getuid().as_raw();
        let own = eitri::read_string(
            b,
            std::path::Path::new(&format!("/proc/{}/cgroup", std::process::id())),
            eitri::SMALL_FILE,
        )
        .unwrap_or_default();
        let manager = manager_cgroup(&own, uid);
        let runtime_dir =
            stig::system_runtime_dir().unwrap_or_else(|| PathBuf::from(format!("/run/user/{uid}")));
        Ok(Probe {
            name: name.to_string(),
            proc_root: "/proc".into(),
            sys_root: SYS.into(),
            manager: Path::new("/sys/fs/cgroup").join(manager),
            runtime_dir,
            folder: folder.to_path_buf(),
            slice_root: slice_root.to_string(),
        })
    }

    /// What the user's own session needs now, MiB: `app.slice` and `session.slice` under the user manager, summed
    /// (memory adds; pressure does not). A slice that is not there needs nothing.
    pub fn user_session_need_mib(&self, b: &saman::Blocking) -> u64 {
        ["app.slice", "session.slice"]
            .iter()
            .filter_map(|s| CgroupStat::read(b, &self.manager.join(s)).ok())
            .map(|s| s.need_mib())
            .sum()
    }

    /// One look for the controller: the memory figures, the counters of the pressure files (the system's, the work
    /// slice WORK's, the user session's, `system.slice`'s) and, for each of JOBS (job id, its slice), its figures.
    pub fn pressure_read(
        &self,
        b: &saman::Blocking,
        work: &str,
        jobs: &[(String, String)],
    ) -> io::Result<PressureRead> {
        let mem = self.memory(b)?;
        let total = |dir: &Path, kind: psi::Kind, full: bool| -> u64 {
            psi::total(b, &psi::cgroup(dir, kind), full)
        };
        let system = |kind: psi::Kind, full: bool| -> u64 {
            psi::total(b, &psi::system(&self.proc_root, kind), full)
        };
        let work_dir = self.slice_dir(work);
        let user = |s: &str| self.manager.join(s);
        let (app, session) = (user("app.slice"), user("session.slice"));
        let (mem_k, cpu_k) = (psi::Kind::Memory, psi::Kind::Cpu);
        let mut read = PressureRead {
            avail_mib: mem.available_mib,
            mem_total_mib: mem.total_mib,
            swap_free_mib: self.swap(b).free_mib,
            user_need_mib: self.user_session_need_mib(b),
            mem_some_system_us: system(mem_k, false),
            io_full_system_us: system(psi::Kind::Io, true),
            mem_full_work_us: total(&work_dir, mem_k, true),
            cpu_some_work_us: total(&work_dir, cpu_k, false),
            mem_some_user_us: [total(&app, mem_k, false), total(&session, mem_k, false)],
            cpu_some_user_us: [total(&app, cpu_k, false), total(&session, cpu_k, false)],
            mem_some_system_slice_us: total(
                &self.sys_root.join("fs/cgroup/system.slice"),
                mem_k,
                false,
            ),
            work_cpus: eitri::read_string(
                b,
                std::path::Path::new(&work_dir.join("cpuset.cpus.effective")),
                eitri::SMALL_FILE,
            )
            .ok()
            .and_then(|t| parse_cpu_list(&t).ok())
            .map_or(0, |c| u32::try_from(c.len()).unwrap_or(u32::MAX)),
            machine_io_bytes: eitri::read_string(
                b,
                &self.sys_root.join("fs/cgroup/io.stat"),
                eitri::SMALL_FILE,
            )
            .ok()
            .map(|t| io_stat(b, &t, &mut Devices::of(&self.sys_root)).sum()),
            jobs: Default::default(),
        };
        for (id, slice) in jobs {
            if let Ok(s) = self.cgroup(b, slice) {
                let counted = eitri::fs::present(b, self.slice_dir(slice).join("io.stat"));
                read.jobs.insert(
                    id.clone(),
                    JobRead {
                        need_mib: s.need_mib(),
                        current_mib: s.current / (1024 * 1024),
                        peak_mib: s.peak / (1024 * 1024),
                        swap_mib: s.swap / (1024 * 1024),
                        mem_some_us: s.memory_pressure.some.total,
                        io_bytes: counted.then(|| s.io.sum()),
                        io_written: s.io.written,
                        io_full_us: total(&self.slice_dir(slice), psi::Kind::Io, true),
                    },
                );
            }
        }
        Ok(read)
    }

    /// The machine's swap now (zram and swap files too).
    pub fn swap(&self, b: &saman::Blocking) -> Swap {
        eitri::read_string(b, &self.proc_root.join("meminfo"), eitri::SMALL_FILE)
            .map(|t| parse_swap(&t))
            .unwrap_or_default()
    }

    /// The machine at NOW, under LIMITS (its role). What runs is the scheduler's to fill in (`running`, `features`);
    /// another program's memory is only the lower `MemAvailable`. No pressure: the pressure that decides is the look's
    /// alone ([`Probe::pressure_read`], through `serve`'s one look; the module [`super::psi`]).
    pub fn machine(
        &self,
        b: &saman::Blocking,
        now: u64,
        limits: &Limits,
    ) -> io::Result<MachineState> {
        let mem = self.memory(b)?;
        let disk = self.disk(b)?;
        let boot_id = self.boot_id(b)?;
        let m = MachineState {
            name: self.name.clone(),
            role: limits.role,
            now,
            boot_id,
            mem_total_mib: mem.total_mib,
            mem_available_mib: mem.available_mib,
            disk_free_gb: disk.free_gb,
            disk_total_gb: disk.size_gb,
            disk_unused_gib: 0,
            disk_health: Default::default(),
            on_ac: self.power(b).on_ac,
            running: vec![],
            features: vec![],
            reachable: true,
            island: None,
        };
        #[cfg(feature = "test-hooks")]
        let m = self.test_machine(b, m)?;
        Ok(m)
    }

    /// The runner folder's disk as [`Probe::machine`] sees it: [`Probe::disk`], or in a test build the
    /// [`TEST_MACHINE`] file's figures when there is one.
    pub fn disk_seen(&self, b: &saman::Blocking) -> io::Result<Disk> {
        #[allow(unused_mut)]
        let mut d = self.disk(b)?;
        #[cfg(feature = "test-hooks")]
        if eitri::fs::present(b, self.folder.join(TEST_MACHINE)) {
            let mut m = MachineState {
                name: String::new(),
                role: forseti::MachineRole::Dedicated,
                now: 0,
                boot_id: String::new(),
                mem_total_mib: 0,
                mem_available_mib: 0,
                disk_free_gb: d.free_gb,
                disk_total_gb: d.size_gb,
                disk_unused_gib: 0,
                disk_health: Default::default(),
                on_ac: true,
                running: vec![],
                features: vec![],
                reachable: true,
                island: None,
            };
            m = self.test_machine(b, m)?;
            d.free_gb = m.disk_free_gb;
            d.size_gb = m.disk_total_gb;
        }
        Ok(d)
    }

    /// Test builds only: a fake runner shares its host's `/proc/pressure`, `/proc/meminfo`, disk and
    /// `/sys/class/power_supply`, so the folder's [`TEST_MACHINE`] file, when there is one, sets the machine's
    /// pressure, disk, available memory and mains power. A file that can't be read as one is an error, never the
    /// host's figures.
    #[cfg(feature = "test-hooks")]
    fn test_machine(&self, b: &saman::Blocking, mut m: MachineState) -> io::Result<MachineState> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Facts {
            disk_free_gb: Option<u64>,
            disk_total_gb: Option<u64>,
            mem_available_mib: Option<u64>,
            on_ac: Option<bool>,
        }
        let path = self.folder.join(TEST_MACHINE);
        let text = match eitri::read_string(b, std::path::Path::new(&path), eitri::SMALL_FILE) {
            Ok(t) => t,
            Err(eitri::FsError::Io(e)) if e.kind() == io::ErrorKind::NotFound => return Ok(m),
            Err(e) => return Err(e.into()),
        };
        let f: Facts = serde_json::from_str(&text).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: {e}", path.display()),
            )
        })?;
        m.disk_free_gb = f.disk_free_gb.unwrap_or(m.disk_free_gb);
        m.disk_total_gb = f.disk_total_gb.unwrap_or(m.disk_total_gb);
        m.mem_available_mib = f.mem_available_mib.unwrap_or(m.mem_available_mib);
        m.on_ac = f.on_ac.unwrap_or(m.on_ac);
        Ok(m)
    }

    /// The cgroup directory of SLICE (one of ours, under the user manager).
    pub fn slice_dir(&self, slice: &str) -> PathBuf {
        self.manager.join(slice_path(slice))
    }

    /// Memory, CPU and pressure of SLICE.
    pub fn cgroup(&self, b: &saman::Blocking, slice: &str) -> io::Result<CgroupStat> {
        CgroupStat::read(b, &self.slice_dir(slice))
    }

    /// `/proc/meminfo`.
    pub fn memory(&self, b: &saman::Blocking) -> io::Result<Mem> {
        Ok(parse_meminfo(&eitri::read_string(
            b,
            std::path::Path::new(&self.proc_root.join("meminfo")),
            eitri::SMALL_FILE,
        )?))
    }

    /// `/proc/sys/kernel/random/boot_id`.
    pub fn boot_id(&self, b: &saman::Blocking) -> io::Result<String> {
        Ok(eitri::read_string(
            b,
            std::path::Path::new(&self.proc_root.join("sys/kernel/random/boot_id")),
            eitri::SMALL_FILE,
        )?
        .trim()
        .to_string())
    }

    /// The power supplies: whether one is a battery, and whether the machine is on mains power (true with no supply
    /// at all, as a desktop is).
    pub fn power(&self, b: &saman::Blocking) -> Power {
        power_at(b, &self.sys_root)
    }

    /// The CPUs online, as the kernel lists them (`0-7,16`).
    pub fn cpus_online(&self, b: &saman::Blocking) -> io::Result<Vec<u32>> {
        parse_cpu_list(&eitri::read_string(
            b,
            std::path::Path::new(&self.sys_root.join("devices/system/cpu/online")),
            eitri::SMALL_FILE,
        )?)
    }

    /// The CPUs our jobs may use: the user manager's `cpuset.cpus.effective`, which is narrower than the CPUs online
    /// when the machine (a container, a pinned session) is itself confined; the CPUs online when it can't be read.
    pub fn cpus_usable(&self, b: &saman::Blocking) -> io::Result<Vec<u32>> {
        match eitri::read_string(
            b,
            std::path::Path::new(&self.manager.join("cpuset.cpus.effective")),
            eitri::SMALL_FILE,
        ) {
            Ok(s) if !s.trim().is_empty() => parse_cpu_list(&s),
            _ => self.cpus_online(b),
        }
    }

    /// Free space of the runner folder's filesystem, in whole GB (10⁹ bytes), and its size.
    pub fn disk(&self, _b: &saman::Blocking) -> io::Result<Disk> {
        let s = rustix::fs::statvfs(&self.folder)?;
        let free = s.f_bavail.saturating_mul(s.f_frsize);
        let size = s.f_blocks.saturating_mul(s.f_frsize);
        Ok(Disk {
            free_gb: free / 1_000_000_000,
            size_gb: size / 1_000_000_000,
        })
    }

    /// A graphical session of this user: a Wayland socket in the runtime dir, or an X display.
    pub fn graphical(&self, b: &saman::Blocking) -> bool {
        let has = |dir: &Path, prefix: &str| {
            eitri::fs::read_dir(b, dir).is_ok_and(|d| {
                d.flatten().any(|e| {
                    e.file_name().to_string_lossy().starts_with(prefix)
                        && !e.file_name().to_string_lossy().ends_with(".lock")
                })
            })
        };
        has(&self.runtime_dir, "wayland-") || has(Path::new("/tmp/.X11-unix"), "X")
    }

    /// The devices this user can open read-write, as placement features: `kvm` for `/dev/kvm`, `udmabuf` for
    /// `/dev/udmabuf`, `fuse` for `/dev/fuse`, `gpu` for a DRM render node (`/dev/dri/renderD*`) of a real driver (not `vgem` or `vkms`, which
    /// only share buffers or draw in memory) or NVIDIA's `nvidiactl` with a `nvidiaN`. Names and permissions only:
    /// nothing is opened, so the probe stays cheap and offline. A job gets one only when the user opted in
    /// ([`super::podman::Feature`]).
    pub fn devices(&self, b: &saman::Blocking, dev: &Path) -> Vec<String> {
        let nvidia = usable(b, &dev.join("nvidiactl"))
            && named(b, dev, "nvidia")
                .into_iter()
                .any(|n| n[6..].parse::<u32>().is_ok() && usable(b, &dev.join(&n)));
        let mut features = vec![];
        if self.render_node(b, dev).is_some() || nvidia {
            features.push("gpu".to_string());
        }
        if usable(b, &dev.join("kvm")) {
            features.push("kvm".to_string());
        }
        if usable(b, &dev.join("udmabuf")) {
            features.push("udmabuf".to_string());
        }
        if usable(b, &dev.join("fuse")) {
            features.push("fuse".to_string());
        }
        features
    }

    /// The render node of a real driver this user can open (`/dev/dri/renderD128`): the one a `render` job is given.
    pub fn render_node(&self, b: &saman::Blocking, dev: &Path) -> Option<String> {
        let shares_only = |node: &str| {
            eitri::fs::read_link(
                b,
                self.sys_root
                    .join("class/drm")
                    .join(node)
                    .join("device/driver"),
            )
            .is_ok_and(|d| d.file_name().is_some_and(|n| n == "vgem" || n == "vkms"))
        };
        named(b, &dev.join("dri"), "renderD")
            .into_iter()
            .find(|n| !shares_only(n) && usable(b, &dev.join("dri").join(n)))
            .map(|n| format!("/dev/dri/{n}"))
    }

    /// Whether a unit of ours can be given `memory.swap.max` (swap accounting on the user manager's tree).
    pub fn swap_max_settable(&self, b: &saman::Blocking) -> bool {
        eitri::fs::present(b, self.manager.join("memory.swap.max"))
    }

    /// The facts the contract reports, read from the files (no tools run). SHARE is the caller's ([`FileFacts::share`]).
    pub fn file_facts(&self, b: &saman::Blocking, share: ShareFacts) -> FileFacts {
        let mem = self.memory(b).unwrap_or_default();
        FileFacts {
            arch: std::env::consts::ARCH.to_string(),
            os: os_release(
                &eitri::read_string(
                    b,
                    std::path::Path::new("/etc/os-release"),
                    eitri::SMALL_FILE,
                )
                .unwrap_or_default(),
            ),
            cores: self.cpus_usable(b).map(|c| c.len() as u32).unwrap_or(0),
            mem_mib: mem.total_mib,
            disk_free_gb: self.disk(b).map(|d| d.free_gb).unwrap_or(0),
            landlock_abi: landlock_abi(),
            graphical: self.graphical(b),
            battery: self.power(b).battery,
            swap_max_settable: self.swap_max_settable(b),
            net: super::netfacts::read(b, Path::new("/sys")),
            share,
        }
    }

    /// The timing lane needs the cpuset controller in the user's slice: refused with the reason when the manager's
    /// `cgroup.controllers` lacks it, so an island job never runs on the whole machine unasked.
    pub fn island_cpuset(&self, b: &saman::Blocking) -> villa::Result<()> {
        let have = eitri::read_string(
            b,
            std::path::Path::new(&self.manager.join("cgroup.controllers")),
            eitri::SMALL_FILE,
        )
        .map_err(|e| villa::Error::unavailable(format!("the user slice's controllers: {e}")))?;
        if have.split_whitespace().any(|c| c == "cpuset") {
            return Ok(());
        }
        Err(villa::Error::refused(
            "an island needs the cpuset controller, which this user's slice lacks, and without it the timing job would run on the whole machine: add `cpuset` to `Delegate=` in /etc/systemd/system/user@.service.d/delegate.conf (`Delegate=memory pids cpu cpuset io`), run `systemctl daemon-reload`, then log in again",
        ))
    }

    /// Whether systemd applies `AllowedCPUs` on our slices: set it on our own probe slice and read `cpuset.cpus`
    /// back. A user manager started before cpuset was delegated accepts the property and never writes the file (and
    /// `user@.service`'s `cgroup.subtree_control` still says `cpuset`), so only the read-back tells.
    pub fn cpuset_by_systemd(&self, b: &saman::Blocking) -> villa::Result<bool> {
        let first = self
            .cpus_usable(b)
            .map_err(|e| villa::Error::io(format!("the CPUs usable: {e}")))?
            .first()
            .copied()
            .ok_or_else(|| villa::Error::unavailable("no CPU usable"))?;
        let slice = format!("{}-probe.slice", self.slice_root);
        run::systemctl_ok(b, &["start", &slice])?;
        let set = run::systemctl_ok(
            b,
            &[
                "set-property",
                "--runtime",
                &slice,
                &format!("AllowedCPUs={first}"),
            ],
        );
        let read = eitri::read_string(
            b,
            std::path::Path::new(&self.slice_dir(&slice).join("cpuset.cpus")),
            eitri::SMALL_FILE,
        )
        .map(|s| s.trim().to_string());
        // the probe slice is only a probe: if undoing it fails, the next probe sets it again
        for undo in [
            &["set-property", "--runtime", &slice, "AllowedCPUs="][..],
            &["stop", &slice][..],
        ] {
            if let Err(e) = run::systemctl(b, undo) {
                tracing::debug!(error = %e, "undoing the cpuset probe");
            }
        }
        set?;
        Ok(read.is_ok_and(|s| parse_cpu_list(&s).is_ok_and(|c| c == [first])))
    }
}

/// The user manager's cgroup, relative to `/sys/fs/cgroup`, from a process's `/proc/self/cgroup` (OWN): the path
/// through `user@U.service` when the process runs under it, else the standard place for uid UID.
pub fn manager_cgroup(own: &str, uid: u32) -> PathBuf {
    let want = format!("user@{uid}.service");
    for line in own.lines() {
        let Some(path) = line.strip_prefix("0::") else {
            continue;
        };
        let mut out = PathBuf::new();
        for c in path.split('/').filter(|c| !c.is_empty()) {
            out.push(c);
            if c == want {
                return out;
            }
        }
    }
    PathBuf::from(format!("user.slice/user-{uid}.slice/user@{uid}.service"))
}

/// Where systemd puts SLICE under its manager: each `-` opens a level (`a-b-c.slice` is
/// `a.slice/a-b.slice/a-b-c.slice`).
pub fn slice_path(slice: &str) -> PathBuf {
    let stem = slice.strip_suffix(".slice").unwrap_or(slice);
    let mut out = PathBuf::new();
    let mut acc = String::new();
    for (i, part) in stem.split('-').enumerate() {
        if i > 0 {
            acc.push('-');
        }
        acc.push_str(part);
        out.push(format!("{acc}.slice"));
    }
    out
}

/// `/proc/meminfo`'s two lines a scheduler reads, in MiB.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mem {
    pub total_mib: u64,
    pub available_mib: u64,
}

pub fn parse_meminfo(text: &str) -> Mem {
    let kib = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))
            .and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok())
            .unwrap_or(0)
    };
    Mem {
        total_mib: kib("MemTotal") / 1024,
        available_mib: kib("MemAvailable") / 1024,
    }
}

/// `/proc/meminfo`'s swap lines, in MiB: zram and swap files count like a partition.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Swap {
    pub total_mib: u64,
    pub free_mib: u64,
}

pub fn parse_swap(text: &str) -> Swap {
    let kib = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))
            .and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok())
            .unwrap_or(0)
    };
    Swap {
        total_mib: kib("SwapTotal") / 1024,
        free_mib: kib("SwapFree") / 1024,
    }
}

/// One job's figures in a [`PressureRead`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JobRead {
    /// Its `need` (`anon + shmem + (kernel − slab_reclaimable)`), MiB.
    pub need_mib: u64,
    /// Its `memory.current`, MiB.
    pub current_mib: u64,
    /// Its slice's `memory.peak`, MiB (0 on a kernel without it): the controller's owed growth stops at it.
    pub peak_mib: u64,
    /// Its `memory.swap.current`, MiB: what a freeze pushed out and it has not read back.
    pub swap_mib: u64,
    /// `total` of its slice's `memory.pressure` `some`, µs.
    pub mem_some_us: u64,
    /// What it read from the disks and wrote to them so far ([`io_stat`]), bytes; none: its slice has no `io.stat` (the
    /// user's slice has no `io` controller).
    pub io_bytes: Option<u64>,
    /// The part of [`Self::io_bytes`] that it wrote.
    pub io_written: u64,
    /// `total` of its slice's `io.pressure` `full`, µs: how long all its processes waited for the disk.
    pub io_full_us: u64,
}

/// One look at the machine for the controller: the memory figures and the `total` counters of every pressure file it
/// reads. A counter of a file that is not there reads 0 both times, so its window is 0. The probe is the one reader of
/// these files (the allocator design, 5.1).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PressureRead {
    pub avail_mib: u64,
    pub mem_total_mib: u64,
    /// The free swap or zram, MiB (0: none): what a freeze can push out here.
    pub swap_free_mib: u64,
    /// What the user session needs: `app.slice` and `session.slice` summed (memory adds, pressure does not).
    pub user_need_mib: u64,
    pub mem_some_system_us: u64,
    pub io_full_system_us: u64,
    pub mem_full_work_us: u64,
    pub cpu_some_work_us: u64,
    /// `app.slice` and `session.slice`, in that order: the controller takes the maximum of the two windows.
    pub mem_some_user_us: [u64; 2],
    pub cpu_some_user_us: [u64; 2],
    /// Memory some of `system.slice`: with the user session's, the cgroups outside the work slice (the controller's
    /// memory row, the design 5.3.2; the system's own file also counts the stall of our slowed slices).
    pub mem_some_system_slice_us: u64,
    /// The CPUs of the work slice's `cpuset.cpus.effective`: the cores our jobs may use, without a timing island's
    /// (L5 of the 2026-12-21 utilization audit). 0: the file can't be read.
    pub work_cpus: u32,
    /// What the whole machine read from its disks and wrote to them so far (the root cgroup's `io.stat`, [`io_stat`]),
    /// bytes; none: the file is not there.
    pub machine_io_bytes: Option<u64>,
    pub jobs: std::collections::BTreeMap<String, JobRead>,
}

/// A kernel CPU list (`0-3,8,10-11`).
pub fn parse_cpu_list(text: &str) -> io::Result<Vec<u32>> {
    let bad = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("not a CPU list: {text:?}"),
        )
    };
    let mut out = vec![];
    for part in text.trim().split(',').filter(|p| !p.is_empty()) {
        match part.split_once('-') {
            Some((a, b)) => {
                let (a, b): (u32, u32) =
                    (a.parse().map_err(|_| bad())?, b.parse().map_err(|_| bad())?);
                if a > b {
                    return Err(bad());
                }
                out.extend(a..=b);
            }
            None => out.push(part.parse().map_err(|_| bad())?),
        }
    }
    Ok(out)
}

/// Memory and CPU of one cgroup, in bytes and microseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CgroupStat {
    /// `memory.current`.
    pub current: u64,
    /// `memory.stat`'s `file`: page cache, which a job's "used" leaves out.
    pub file: u64,
    /// `memory.stat`'s `anon`.
    pub anon: u64,
    /// `memory.stat`'s `kernel` (stacks, page tables, slab, …); where the kernel has no such line, what `memory.current`
    /// holds beyond `file` and `anon`.
    pub kernel: u64,
    /// `memory.stat`'s `shmem` (tmpfs and shared memory: counted in `file`, but nothing reclaims it without swap).
    pub shmem: u64,
    /// `memory.stat`'s `slab_reclaimable` (kernel caches that the kernel gives back under pressure: part of `kernel`).
    pub slab_reclaimable: u64,
    /// `memory.swap.current` (0 on a kernel without it).
    pub swap: u64,
    /// `memory.events`' `oom`: how often the cgroup's own limit stopped an allocation that the kernel's OOM killer then
    /// judged (here or below).
    pub oom: u64,
    /// `memory.peak` (0 on a kernel without it).
    pub peak: u64,
    /// `memory.events`' `oom_kill`: processes the kernel killed for this cgroup's limit, here or below.
    pub oom_kill: u64,
    /// `memory.events`' `oom_group_kill`.
    pub oom_group_kill: u64,
    /// `memory.events`' `max`: how often the cgroup hit its `memory.max` (the kernel reclaimed to stay under it).
    pub max_events: u64,
    /// `memory.max` (0 when it is `max`, no limit, or unreadable).
    pub limit: u64,
    /// `cpu.stat`'s `usage_usec`.
    pub cpu_usec: u64,
    /// `io.stat`: what it read and wrote on the disks ([`io_stat`]).
    pub io: IoBytes,
    /// `memory.pressure`.
    pub memory_pressure: Pressure,
}

impl CgroupStat {
    /// Reads the cgroup at DIR.
    pub fn read(b: &saman::Blocking, dir: &Path) -> io::Result<CgroupStat> {
        let read =
            |f: &str| eitri::read_string(b, std::path::Path::new(&dir.join(f)), eitri::SMALL_FILE);
        let num = |s: &str| s.trim().parse::<u64>().unwrap_or(0);
        let key = |text: &str, k: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(k)?.strip_prefix(' '))
                .map(num)
                .unwrap_or(0)
        };
        let events = read("memory.events").unwrap_or_default();
        let stat = read("memory.stat").unwrap_or_default();
        let current = num(&read("memory.current")?);
        let (file, anon) = (key(&stat, "file"), key(&stat, "anon"));
        let kernel = if stat.lines().any(|l| l.starts_with("kernel ")) {
            key(&stat, "kernel")
        } else {
            current.saturating_sub(file).saturating_sub(anon)
        };
        Ok(CgroupStat {
            current,
            file,
            anon,
            kernel,
            shmem: key(&stat, "shmem"),
            slab_reclaimable: key(&stat, "slab_reclaimable"),
            swap: read("memory.swap.current").map(|s| num(&s)).unwrap_or(0),
            oom: key(&events, "oom"),
            peak: read("memory.peak").map(|s| num(&s)).unwrap_or(0),
            oom_kill: key(&events, "oom_kill"),
            oom_group_kill: key(&events, "oom_group_kill"),
            max_events: key(&events, "max"),
            limit: read("memory.max").map(|s| num(&s)).unwrap_or(0),
            cpu_usec: key(&read("cpu.stat").unwrap_or_default(), "usage_usec"),
            io: io_stat(
                b,
                &read("io.stat").unwrap_or_default(),
                &mut Devices::of(Path::new(SYS)),
            ),
            memory_pressure: psi::read(b, &psi::cgroup(dir, psi::Kind::Memory)).unwrap_or_default(),
        })
    }

    /// What the job needs that the kernel cannot take back without hurting it: `anon + shmem + (kernel −
    /// slab_reclaimable)`, bytes, never the page cache. The one definition of a job's `need` (its history row's peak,
    /// the controller's figure, the display); `memory.current − file` would leave out `shmem`, which `file` holds.
    pub fn need_bytes(&self) -> u64 {
        self.anon + self.shmem + self.kernel.saturating_sub(self.slab_reclaimable)
    }

    /// [`Self::need_bytes`] in MiB.
    pub fn need_mib(&self) -> u64 {
        self.need_bytes() / (1024 * 1024)
    }

    /// The job's need with what the kernel or a pause moved to swap, bytes: what its history row's peak counts, so a job
    /// that was pushed out does not teach a smaller need.
    pub fn need_with_swap_bytes(&self) -> u64 {
        self.need_bytes() + self.swap
    }
}

/// Where the kernel shows its devices.
pub const SYS: &str = "/sys";

/// Bytes read from the disks and written to them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IoBytes {
    pub read: u64,
    pub written: u64,
}

impl IoBytes {
    pub fn sum(self) -> u64 {
        self.read.saturating_add(self.written)
    }

    fn plus(self, o: IoBytes) -> IoBytes {
        IoBytes {
            read: self.read.saturating_add(o.read),
            written: self.written.saturating_add(o.written),
        }
    }
}

/// Which block devices are virtual, as a `/sys` says. A reader of many cgroups shares one, and forgets it before its next
/// round: a device's number can come back as another device's.
pub struct Devices {
    sys: PathBuf,
    /// What `/sys` answered since the last [`Devices::forget`].
    known: Vec<(String, bool)>,
    /// The links read so far.
    #[cfg(any(test, feature = "test-hooks"))]
    pub links: u64,
}

impl Devices {
    pub fn of(sys: &Path) -> Devices {
        Devices {
            sys: sys.to_path_buf(),
            known: Vec::new(),
            #[cfg(any(test, feature = "test-hooks"))]
            links: 0,
        }
    }

    /// The next question reads `/sys` again.
    pub fn forget(&mut self) {
        self.known.clear();
    }

    /// Whether DEVICE (`MAJ:MIN`) is virtual. One that `/sys` does not name is a real one.
    fn is_virtual(&mut self, b: &saman::Blocking, device: &str) -> bool {
        if let Some((_, is)) = self.known.iter().find(|(d, _)| d == device) {
            return *is;
        }
        #[cfg(any(test, feature = "test-hooks"))]
        {
            self.links += 1;
        }
        let is = eitri::fs::read_link(b, self.sys.join("dev/block").join(device))
            .is_ok_and(|to| to.components().any(|c| c.as_os_str() == "virtual"));
        self.known.push((device.to_string(), is));
        is
    }
}

/// What a cgroup read and wrote on the disks, from the TEXT of its `io.stat`, with DEVICES. The one reader of that file.
///
/// The kernel counts a byte at each device of a stack (an encrypted disk: at the mapper and at the disk under it), and
/// compressed swap in memory is a device too. So a virtual device (`/sys/dev/block/MAJ:MIN` leads to `devices/virtual`)
/// counts nothing beside a real one. A cgroup with virtual devices only (a multipath head hides its paths) counts the
/// one that moved the most.
pub fn io_stat(b: &saman::Blocking, text: &str, devices: &mut Devices) -> IoBytes {
    let mut real: Option<IoBytes> = None;
    let mut busiest = IoBytes::default();
    for line in text.lines() {
        let n = |k: &str| {
            line.split(' ')
                .find_map(|w| w.strip_prefix(k)?.parse::<u64>().ok())
                .unwrap_or(0)
        };
        let one = IoBytes {
            read: n("rbytes="),
            written: n("wbytes="),
        };
        let device = line.split(' ').next().unwrap_or_default();
        if !devices.is_virtual(b, device) {
            real = Some(real.unwrap_or_default().plus(one));
        } else if one.sum() > busiest.sum() {
            busiest = one;
        }
    }
    real.unwrap_or(busiest)
}

/// The window of every PSI trigger, µs. The kernel accepts a trigger from an unprivileged user only when its window is
/// a multiple of 2 s (`psi.rst`), so no trigger of this crate has another window.
pub const PSI_WINDOW_US: u64 = 2_000_000;

/// Which stall a trigger waits for: some tasks stalled, or all tasks stalled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stall {
    Some,
    Full,
}

/// A pressure file a controller trigger watches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatchFile {
    /// `/proc/pressure/memory`, with the runner's own cgroup where the kernel refuses the system file.
    MemorySystem,
    /// `/proc/pressure/io`.
    IoSystem,
    /// The work slice's `memory.pressure`.
    WorkMemory,
    /// The work slice's `cpu.pressure`.
    WorkCpu,
    /// `memory.pressure` of `app.slice` and of `session.slice`.
    UserMemory,
    /// `cpu.pressure` of `app.slice` and of `session.slice`.
    UserCpu,
}

/// One trigger of the controller: the file, the stall that fires it and the stall's size, µs of the 2 s window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Watch {
    pub file: WatchFile,
    pub kind: Stall,
    pub stall_us: u64,
}

/// The kernel's trigger text: `<some|full> <STALL_US> <window µs>`, with the one window of [`PSI_WINDOW_US`].
pub fn trigger_spec(kind: Stall, stall_us: u64) -> String {
    let word = match kind {
        Stall::Some => "some",
        Stall::Full => "full",
    };
    format!("{word} {stall_us} {PSI_WINDOW_US}")
}

/// A PSI trigger on a pressure file: [`PsiTrigger::wait`] wakes when the stall the spec names happens.
#[derive(Debug)]
pub struct PsiTrigger {
    file: fs::File,
}

/// Arms a trigger on PATH (`/proc/pressure/memory`, a cgroup's `memory.pressure`): KIND with a stall of STALL_US in
/// the window of [`PSI_WINDOW_US`]. An error when the file does not open or the kernel refuses the trigger.
pub fn psi_trigger(
    b: &saman::Blocking,
    path: &Path,
    kind: Stall,
    stall_us: u64,
) -> io::Result<PsiTrigger> {
    use std::io::Write;
    let mut file = eitri::open_existing(b, std::path::Path::new(&path))?;
    let mut bytes = trigger_spec(kind, stall_us).into_bytes();
    bytes.push(0);
    file.write_all(&bytes)?;
    Ok(PsiTrigger { file })
}

/// The triggers that watch what the file SYSTEM (`/proc/pressure/memory`) watches: one on SYSTEM; where the kernel
/// refuses it, one on each of FALLBACKS (cgroup files) in its place. Empty: none arms.
pub fn arm_or_fallback(
    b: &saman::Blocking,
    system: &Path,
    fallbacks: &[PathBuf],
    kind: Stall,
    stall_us: u64,
) -> Vec<PsiTrigger> {
    match psi_trigger(b, system, kind, stall_us) {
        Ok(t) => vec![t],
        Err(_) => fallbacks
            .iter()
            .filter_map(|p| psi_trigger(b, p, kind, stall_us).ok())
            .collect(),
    }
}

impl PsiTrigger {
    /// Waits up to TIMEOUT for the trigger to fire: true when it did. An error when the file went away (its cgroup
    /// was removed).
    pub fn wait(&self, timeout: Duration) -> io::Result<bool> {
        wait_any(std::slice::from_ref(self), Some(timeout))
    }
}

/// Waits for one of TRIGGERS to fire, up to TIMEOUT (none: until one does): true when one did. An error when one
/// file went away (its cgroup was removed).
pub fn wait_any(triggers: &[PsiTrigger], timeout: Option<Duration>) -> io::Result<bool> {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    let mut fds: Vec<PollFd<'_>> = triggers
        .iter()
        .map(|t| PollFd::new(&t.file, PollFlags::PRI))
        .collect();
    let t = timeout.map(|d| Timespec {
        tv_sec: d.as_secs() as _,
        tv_nsec: d.subsec_nanos() as _,
    });
    let n = poll(&mut fds, t.as_ref())?;
    let mut fired = false;
    for f in &fds {
        let r = f.revents();
        if r.contains(PollFlags::ERR) || r.contains(PollFlags::NVAL) {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the pressure file went away",
            ));
        }
        fired |= r.contains(PollFlags::PRI);
    }
    Ok(n > 0 && fired)
}

/// The power supplies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Power {
    pub battery: bool,
    pub on_ac: bool,
}

/// The power supplies under SYS_ROOT (`/sys`): whether one is a battery, and whether the machine is on mains power
/// (true with no supply at all, as a desktop is). A supply whose `scope` is `Device` powers a device, not the machine (a
/// wireless mouse's battery): it counts as neither.
pub fn power_at(b: &saman::Blocking, sys_root: &std::path::Path) -> Power {
    let mut p = Power {
        battery: false,
        on_ac: true,
    };
    let mut mains_online = false;
    let Ok(dir) = eitri::fs::read_dir(b, sys_root.join("class/power_supply")) else {
        return p;
    };
    for e in dir.flatten() {
        let read = |f: &str| {
            // `class/power_supply/NAME` is a link into the device tree
            eitri::read_under_string(
                std::path::Path::new(&sys_root),
                std::path::Path::new(&e.path().join(f)),
                eitri::SMALL_FILE,
            )
            .map(|s| s.trim().to_string())
        };
        if read("scope").is_ok_and(|s| s == "Device") {
            continue;
        }
        match read("type").as_deref() {
            Ok("Battery") => p.battery = true,
            Ok("Mains") | Ok("USB") => mains_online |= read("online").is_ok_and(|s| s == "1"),
            _ => {}
        }
    }
    // with a battery, mains power counts only when a supply says it is online
    p.on_ac = !p.battery || mains_online;
    p
}

/// The runner folder's filesystem, in whole GB.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Disk {
    pub free_gb: u64,
    pub size_gb: u64,
}

/// `/etc/os-release` as `ID VERSION_ID` (`fedora 45`); `linux` when it says nothing.
pub fn os_release(text: &str) -> String {
    let get = |k: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(k)?.strip_prefix('='))
            .map(|v| v.trim().trim_matches('"').to_string())
            .filter(|v| !v.is_empty())
    };
    match (get("ID"), get("VERSION_ID")) {
        (Some(id), Some(v)) => format!("{id} {v}"),
        (Some(id), None) => id,
        _ => "linux".to_string(),
    }
}

/// The kernel's Landlock ABI version; 0 without Landlock (and on a Mac, which builds this module for job-exec's types).
#[cfg(not(target_os = "linux"))]
pub fn landlock_abi() -> u32 {
    0
}

/// The kernel's Landlock ABI version; 0 without Landlock.
#[cfg(target_os = "linux")]
pub fn landlock_abi() -> u32 {
    // landlock_create_ruleset(NULL, 0, LANDLOCK_CREATE_RULESET_VERSION) answers the ABI version
    let r = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<libc::c_void>(),
            0usize,
            1u32,
        )
    };
    if r > 0 { r as u32 } else { 0 }
}

/// The facts read from files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileFacts {
    pub arch: String,
    pub os: String,
    pub cores: u32,
    pub mem_mib: u64,
    pub disk_free_gb: u64,
    pub landlock_abi: u32,
    pub graphical: bool,
    pub battery: bool,
    pub swap_max_settable: bool,
    /// The host's interfaces ([`super::netfacts`]).
    pub net: Vec<hofr::net::NetFact>,
    /// What the runner folder's file system can do for a second build folder (the output pool's own probe says it).
    pub share: ShareFacts,
}

/// What the contract's tools answered on a host.
#[derive(Clone, Debug)]
pub struct Observed {
    /// `systemctl --user show -p Version --value`: the user manager's version, or why there is none.
    pub systemd_user: Result<String, String>,
    /// `podman info --format json`.
    pub podman_info: Result<serde_json::Value, String>,
    /// `git --version`.
    pub git: Result<String, String>,
    /// `loginctl show-user U -P Linger` said `yes`.
    pub linger: bool,
    pub cpuset_by_systemd: bool,
    pub files: FileFacts,
    /// The login's SELinux context (`/proc/self/attr/current`), none without SELinux.
    pub selinux: Option<String>,
    /// The login's uid: root is never a runner.
    pub uid: u32,
    /// The tools ([`SYSTEMCTL`], [`PODMAN`], [`GIT`]) that did not answer in time: their items are not known to be
    /// lacking, and `judge` marks them [`Missing::late`].
    pub late: Vec<&'static str>,
    /// The runner's key facts, as the recorder writes them (the caller's: the recorder is not the host layer's).
    pub key_facts: BTreeMap<String, String>,
}

/// The controllers the caps need delegated: `--memory`, `--pids-limit`, `--cpus`.
pub const CONTROLLERS: [&str; 3] = ["memory", "pids", "cpu"];

/// The contract on what a host answered: its facts, or every item it lacks with the fix for each.
/// Whether GROUPS (`id -Gn`: the login's group names) make it an administrator: wheel, sudo or admin, whose members
/// reach root through sudo with their password.
pub fn is_admin(groups: &str) -> bool {
    groups
        .split_whitespace()
        .any(|g| matches!(g, "wheel" | "sudo" | "admin"))
}

/// The login's group names (`id -Gn`), empty when `id` fails.
pub fn own_groups(b: &saman::Blocking) -> String {
    run::limited(b, Path::new("id"), &["-Gn"], &[], TOOL_LIMIT)
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// The login's name (`id -un`), empty when `id` fails.
pub fn own_name(b: &saman::Blocking) -> String {
    run::limited(b, Path::new("id"), &["-un"], &[], TOOL_LIMIT)
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

pub fn judge(o: &Observed) -> Result<Facts, Vec<Missing>> {
    let mut missing = vec![];
    // what the host lacks: it answered, and the answer is no
    let mut miss = |what: String, fix: &str| {
        missing.push(Missing {
            what,
            fix: fix.to_string(),
            late: false,
        })
    };
    // an item whose tool did not answer in time: the host is not known to lack it
    let mut unanswered: Vec<Missing> = vec![];
    let mut late = |what: String, fix: &str| {
        unanswered.push(Missing {
            what,
            fix: fix.to_string(),
            late: true,
        })
    };
    if o.uid == 0 {
        miss(
            "a login other than root for the runner".into(),
            "add the runner as an ordinary user (`user@host`): jobs never run as root",
        );
    }
    if let Some(ctx) = &o.selinux
        && super::confined::is_user_t(ctx)
    {
        miss(
            format!(
                "a login that may run rootless podman (this one is the confined SELinux user user_u, {ctx}: podman needs newuidmap, which the stock policy denies user_t)"
            ),
            "map the login to another SELinux user (`semanage login -m -s staff_u LOGIN`, then log in again), or give it a subuid and subgid range and a local policy module that lets user_t run newuidmap",
        );
    }
    if let Err(e) = &o.systemd_user {
        let what = format!("a systemd user manager ({e})");
        let fix = "log in on the machine as this user, or run `loginctl enable-linger` there so the manager runs without a login";
        if o.late.contains(&SYSTEMCTL) {
            late(what, fix);
        } else {
            miss(what, fix);
        }
    }
    let mut podman_version = String::new();
    match &o.podman_info {
        Err(e) => {
            let what = format!("rootless podman 5 or newer ({e})");
            let fix = "install podman 5 or newer (`dnf install podman`, `apt install podman`) and check that `podman info` works as this user";
            if o.late.contains(&PODMAN) {
                late(what, fix);
            } else {
                miss(what, fix);
            }
        }
        Ok(info) => {
            let host = &info["host"];
            podman_version = info["version"]["Version"]
                .as_str()
                .unwrap_or("")
                .to_string();
            let major = podman_version
                .split('.')
                .next()
                .and_then(|m| m.parse::<u32>().ok())
                .unwrap_or(0);
            if major < 5 {
                miss(
                    format!(
                        "rootless podman 5 or newer (found {})",
                        if podman_version.is_empty() {
                            "no version"
                        } else {
                            &podman_version
                        }
                    ),
                    "upgrade podman to 5 or newer",
                );
            }
            if host["security"]["rootless"].as_bool() != Some(true) {
                miss(
                    "podman running rootless".into(),
                    "connect as an ordinary user, never as root",
                );
            }
            let version = host["cgroupVersion"].as_str().unwrap_or("unknown");
            if version != "v2" {
                miss(
                    format!("cgroup v2 (podman reports {version})"),
                    "boot with the unified cgroup hierarchy (`systemd.unified_cgroup_hierarchy=1`), the default on current distributions",
                );
            }
            let manager = host["cgroupManager"].as_str().unwrap_or("unknown");
            if manager != "systemd" {
                miss(
                    format!(
                        "podman on the systemd cgroup manager (it uses {manager}, which drops a rootless container's caps)"
                    ),
                    "set `cgroup_manager = \"systemd\"` under `[engine]` in ~/.config/containers/containers.conf, with a user manager running (`loginctl enable-linger`)",
                );
            }
            let have: Vec<&str> = host["cgroupControllers"]
                .as_array()
                .map(|a| a.iter().filter_map(|c| c.as_str()).collect())
                .unwrap_or_default();
            let lack: Vec<&str> = CONTROLLERS
                .iter()
                .copied()
                .filter(|c| !have.contains(c))
                .collect();
            if !lack.is_empty() {
                miss(
                    format!(
                        "the cgroup controllers {} delegated to this user",
                        lack.join(", ")
                    ),
                    "add /etc/systemd/system/user@.service.d/delegate.conf with `[Service]` and `Delegate=memory pids cpu cpuset io`, run `systemctl daemon-reload`, then log in again",
                );
            }
        }
    }
    if let Err(e) = &o.git {
        let what = format!("git ({e})");
        let fix = "install git (`dnf install git`, `apt install git`)";
        if o.late.contains(&GIT) {
            late(what, fix);
        } else {
            miss(what, fix);
        }
    }
    missing.extend(unanswered);
    if !missing.is_empty() {
        return Err(missing);
    }
    let f = &o.files;
    Ok(Facts {
        arch: f.arch.clone(),
        os: f.os.clone(),
        cores: f.cores,
        mem_mib: f.mem_mib,
        disk_free_gb: f.disk_free_gb,
        podman_version,
        linger: o.linger,
        landlock_abi: f.landlock_abi,
        graphical: f.graphical,
        battery: f.battery,
        swap_max_settable: f.swap_max_settable,
        cpuset_by_systemd: o.cpuset_by_systemd,
        net: f.net.clone(),
        share: f.share,
        key_facts: o.key_facts.clone(),
        // set by `probe`, which runs the bundle's `drgnx-view`
        view: false,
        view_digest: String::new(),
    })
}

/// How long the contract's tools may take, each.
const TOOL_LIMIT: Duration = Duration::from_secs(30);

/// The tools of the contract, as [`Observed::late`] names them.
pub const SYSTEMCTL: &str = "systemctl";
pub const PODMAN: &str = "podman";
pub const GIT: &str = "git";

/// What the tool TOOL printed (OUT), or why it did not: its stderr, or that it could not run. A tool that did not answer
/// in time (killed at its bound) is added to LATE: it is not known to fail, only not to have answered.
pub fn answered(
    tool: &'static str,
    out: villa::Result<run::Output>,
    late: &mut Vec<&'static str>,
) -> villa::Result<String> {
    let out = out.inspect_err(|e| {
        if e.kind() == villa::Kind::Timeout {
            late.push(tool);
        }
    })?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(villa::Error::unavailable(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ))
    }
}

/// Runs the contract on this host with PODMAN: [`judge`] over what the tools answer. SHARE and KEY_FACTS are what the
/// runner found itself: its pool's probe of the runner folder, and its recorder's facts. The facts name no per-unit view:
/// the runner adds its own.
pub fn contract(
    b: &saman::Blocking,
    probe: &Probe,
    podman: &Path,
    share: ShareFacts,
    key_facts: BTreeMap<String, String>,
) -> Result<Facts, Vec<Missing>> {
    let mut late = vec![];
    let systemd_user =
        run::systemctl_ok(b, &["show", "--property=Version", "--value"]).map_err(|e| {
            if e.kind() == villa::Kind::Timeout {
                late.push(SYSTEMCTL);
            }
            e.message().to_string()
        });
    let podman_info = answered(
        PODMAN,
        run::limited(b, podman, &["info", "--format", "json"], &[], TOOL_LIMIT),
        &mut late,
    )
    .and_then(|s| {
        serde_json::from_str(&s)
            .map_err(|e| villa::Error::invalid(format!("podman info is not JSON: {e}")))
    })
    .map_err(|e| e.message().to_string());
    let git = answered(
        GIT,
        run::limited(b, Path::new("git"), &["--version"], &[], TOOL_LIMIT),
        &mut late,
    )
    .map_err(|e| e.message().to_string());
    let uid = rustix::process::getuid().as_raw().to_string();
    let linger = answered(
        "loginctl",
        run::limited(
            b,
            Path::new("loginctl"),
            &["show-user", &uid, "--property=Linger", "--value"],
            &[],
            TOOL_LIMIT,
        ),
        &mut late,
    )
    .is_ok_and(|s| s == "yes");
    let cpuset_by_systemd = systemd_user.is_ok() && probe.cpuset_by_systemd(b).unwrap_or(false);
    judge(&Observed {
        uid: rustix::process::getuid().as_raw(),
        systemd_user,
        podman_info,
        git,
        linger,
        cpuset_by_systemd,
        files: probe.file_facts(b, share),
        selinux: super::confined::context(b),
        late,
        key_facts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use forseti::MachineRole;

    mod io_stat;
    mod need;
    mod trigger;

    fn info(
        version: &str,
        rootless: bool,
        cg: &str,
        manager: &str,
        controllers: &[&str],
    ) -> serde_json::Value {
        serde_json::json!({
            "host": {"cgroupVersion": cg, "cgroupManager": manager, "cgroupControllers": controllers,
                     "security": {"rootless": rootless}},
            "version": {"Version": version}
        })
    }

    fn observed(podman: Result<serde_json::Value, String>) -> Observed {
        Observed {
            systemd_user: Ok("262".into()),
            podman_info: podman,
            git: Ok("git version 2.51.0".into()),
            linger: true,
            cpuset_by_systemd: true,
            selinux: None,
            uid: 1000,
            late: vec![],
            key_facts: Default::default(),
            files: FileFacts {
                arch: "x86_64".into(),
                os: "fedora 45".into(),
                cores: 8,
                ..Default::default()
            },
        }
    }

    // [D] pure (the false bench of 2026-12-09, "podman took longer than 30s"): a tool that did not answer in time is
    // named as late, a tool that answered with a failure is not, and an answer is its stdout
    #[test]
    fn a_tool_that_did_not_answer_in_time_is_late_and_one_that_failed_is_not() {
        let mut late = vec![];
        let slow = villa::Error::timeout("podman took longer than 30s");
        let e = answered(PODMAN, Err(slow), &mut late).unwrap_err();
        assert!(e.message().contains("took longer than 30s"), "{e:?}");
        assert_eq!(late, vec![PODMAN]);
        let broke = villa::Error::unavailable("no such file");
        assert!(answered(GIT, Err(broke), &mut late).is_err());
        assert_eq!(late, vec![PODMAN], "a failure is not a late answer");
    }

    // [D] pure: an item whose tool was late is marked late, never a lack; the tools that answered keep theirs
    #[test]
    fn a_late_podman_info_is_a_late_item_and_a_real_lack_is_not() {
        let mut o = observed(Err("podman took longer than 30s".into()));
        o.late = vec![PODMAN];
        let m = judge(&o).unwrap_err();
        assert_eq!(m.len(), 1, "{m:?}");
        assert!(m[0].what.contains("took longer than 30s"), "{m:?}");
        assert!(m[0].late, "{m:?}");
        // the same words from a podman that answered an error are a lack
        o.late = vec![];
        let m = judge(&o).unwrap_err();
        assert!(!m[0].late, "{m:?}");
    }

    /// [D] Root is refused (no allowance takes it); an administrator's login (wheel, sudo) is taken as any other, and
    /// says so in its features.
    #[test]
    fn root_is_refused_and_an_admin_is_taken() {
        let good = info("5.6.1", true, "v2", "systemd", &["cpu", "memory", "pids"]);
        let mut o = observed(Ok(good));
        assert!(judge(&o).is_ok());
        o.uid = 0;
        let m = judge(&o).unwrap_err();
        assert_eq!(m.len(), 1, "{m:?}");
        assert!(m[0].what.contains("root"), "{m:?}");
        assert!(!m[0].fix.contains("--allow"), "{m:?}");
        assert!(is_admin("dev wheel docker"));
        assert!(is_admin("u sudo"));
        assert!(!is_admin("u users docker"));
        assert!(!is_admin(""));
    }

    /// [D] A login confined as SELinux user_u (user_t) is refused by the contract with the cause and an admin's fix,
    /// even where podman answers; staff_u and a host without SELinux are not.
    #[test]
    fn a_user_u_login_fails_the_contract_with_the_cause() {
        let good = info("5.6.1", true, "v2", "systemd", &["cpu", "memory", "pids"]);
        let mut o = observed(Ok(good));
        o.selinux = Some("user_u:user_r:user_t:s0".into());
        let m = judge(&o).unwrap_err();
        assert_eq!(m.len(), 1, "{m:?}");
        assert!(
            m[0].what.contains("user_u") && m[0].what.contains("newuidmap"),
            "{m:?}"
        );
        assert!(
            m[0].fix.contains("semanage login") && m[0].fix.contains("subuid"),
            "{m:?}"
        );
        o.selinux = Some("staff_u:staff_r:staff_t:s0-s0:c0.c1023".into());
        assert!(judge(&o).is_ok());
        o.selinux = None;
        assert!(judge(&o).is_ok());
    }

    /// [D] A host that meets the contract reports its facts; one that lacks items gets every one of them, each with
    /// its fix, in one answer.
    #[test]
    fn contract_lists_every_missing_item_with_its_fix() {
        let good = info(
            "5.6.1",
            true,
            "v2",
            "systemd",
            &["cpuset", "cpu", "io", "memory", "pids"],
        );
        let f = judge(&observed(Ok(good))).unwrap();
        assert_eq!(
            (
                f.podman_version.as_str(),
                f.linger,
                f.cores,
                f.cpuset_by_systemd
            ),
            ("5.6.1", true, 8, true)
        );

        let mut o = observed(Ok(info(
            "4.9.4",
            false,
            "v1",
            "cgroupfs",
            &["cpu", "memory"],
        )));
        o.systemd_user = Err("Failed to connect to bus".into());
        o.git = Err("No such file or directory".into());
        let m = judge(&o).unwrap_err();
        let whats: Vec<&str> = m.iter().map(|m| m.what.as_str()).collect();
        for (want, fix) in [
            ("a systemd user manager", "enable-linger"),
            ("rootless podman 5 or newer (found 4.9.4)", "upgrade podman"),
            ("podman running rootless", "ordinary user"),
            ("cgroup v2", "unified_cgroup_hierarchy"),
            ("podman on the systemd cgroup manager", "cgroup_manager"),
            (
                "the cgroup controllers pids delegated",
                "Delegate=memory pids cpu",
            ),
            ("git", "install git"),
        ] {
            let item = m
                .iter()
                .find(|m| m.what.starts_with(want))
                .unwrap_or_else(|| panic!("{want}: {whats:?}"));
            assert!(item.fix.contains(fix), "{want}: {}", item.fix);
        }
        assert_eq!(m.len(), 7, "{whats:?}");

        // no podman at all: one item for it, with the install fix
        let m = judge(&observed(Err("podman: No such file or directory".into()))).unwrap_err();
        assert_eq!(m.len(), 1);
        assert!(
            m[0].what.contains("No such file") && m[0].fix.contains("install podman"),
            "{m:?}"
        );
        // linger is a fact, never a refusal: without it jobs end with the link, and the runner list says so
        let mut o = observed(Ok(info("5.0.0", true, "v2", "systemd", &CONTROLLERS)));
        o.linger = false;
        assert!(!judge(&o).unwrap().linger);
    }

    /// [D] The kernel's formats.
    #[test]
    fn files_parse_in_the_kernels_format() {
        let p = parse_pressure("some avg10=1.50 avg60=0.20 avg300=0.00 total=12345\nfull avg10=0.75 avg60=0.10 avg300=0.00 total=99\n").unwrap();
        assert_eq!(
            (p.some.avg10, p.some.total, p.full.unwrap().avg10),
            (1.5, 12345, 0.75)
        );
        assert!(
            parse_pressure("some avg10=0.00 avg60=0.00 avg300=0.00 total=0\n")
                .unwrap()
                .full
                .is_none()
        );
        assert!(parse_pressure("garbage").is_err());
        let m = parse_meminfo(
            "MemTotal:       32768000 kB\nMemFree:  1 kB\nMemAvailable:   16384000 kB\n",
        );
        assert_eq!(
            m,
            Mem {
                total_mib: 32000,
                available_mib: 16000
            }
        );
        assert_eq!(
            parse_cpu_list("0-3,8,10-11\n").unwrap(),
            [0, 1, 2, 3, 8, 10, 11]
        );
        assert!(parse_cpu_list("3-1").is_err());
        assert_eq!(
            slice_path("drgnx-runner-work-a3f.slice"),
            Path::new(
                "drgnx.slice/drgnx-runner.slice/drgnx-runner-work.slice/drgnx-runner-work-a3f.slice"
            )
        );
        assert_eq!(slice_path("app.slice"), Path::new("app.slice"));
        assert_eq!(
            manager_cgroup(
                "0::/user.slice/user-1000.slice/user@1000.service/app.slice/x.service\n",
                1000
            ),
            Path::new("user.slice/user-1000.slice/user@1000.service")
        );
        assert_eq!(
            manager_cgroup("0::/user.slice/user-1000.slice/session-3.scope\n", 1000),
            Path::new("user.slice/user-1000.slice/user@1000.service")
        );
        assert_eq!(
            os_release("NAME=\"Fedora Linux\"\nID=fedora\nVERSION_ID=45\n"),
            "fedora 45"
        );
        assert_eq!(os_release(""), "linux");
    }

    /// [D] A cgroup's files, and the power supplies, from fixture trees.
    #[test]
    fn cgroup_and_power_read_from_fixtures() {
        saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let cg = d.path().join("cg");
        eitri::fs::create_dir_all(b, &cg).unwrap();
        for (f, s) in [
            ("memory.current", "3145728\n"),
            ("memory.stat", "anon 1048576\nfile 1048576\n"),
            ("memory.peak", "4194304\n"),
            (
                "memory.events",
                "low 0\nhigh 2\nmax 1\noom 1\noom_kill 1\noom_group_kill 1\n",
            ),
            ("cpu.stat", "usage_usec 2500000\nuser_usec 2000000\n"),
            (
                "io.stat",
                "8:0 rbytes=1000 wbytes=24 rios=1 wios=1 dbytes=7 dios=1\n8:16 rbytes=100 wbytes=900 rios=2 wios=3 dbytes=0 dios=0\n",
            ),
            (
                "memory.pressure",
                "some avg10=0.00 avg60=0.00 avg300=0.00 total=0\nfull avg10=60.00 avg60=0.00 avg300=0.00 total=5\n",
            ),
        ] {
            eitri::replace_file(b, std::path::Path::new(&cg.join(f)), AsRef::<[u8]>::as_ref(&s))
                .unwrap();
        }
        let s = CgroupStat::read(b, &cg).unwrap();
        assert_eq!(
            (
                s.current,
                s.file,
                s.peak,
                s.oom_kill,
                s.oom_group_kill,
                s.cpu_usec
            ),
            (3145728, 1048576, 4194304, 1, 1, 2500000)
        );
        assert_eq!(s.need_mib(), 2);
        assert_eq!(s.memory_pressure.full.unwrap().avg10, 60.0);
        // io.stat: read and written bytes of both disks (discards are no progress)
        assert_eq!((s.io.read, s.io.written), (1100, 924));

        let probe = |sys: &Path| Probe {
            name: "m".into(),
            proc_root: d.path().join("proc"),
            sys_root: sys.to_path_buf(),
            manager: d.path().join("mgr"),
            runtime_dir: d.path().join("run"),
            folder: d.path().to_path_buf(),
            slice_root: "t".into(),
        };
        let supply = |sys: &Path, name: &str, kind: &str, online: Option<&str>| {
            let p = sys.join("class/power_supply").join(name);
            eitri::fs::create_dir_all(b, &p).unwrap();
            eitri::replace_file(b,
                std::path::Path::new(&p.join("type")),
                format!("{kind}\n").as_bytes(),
            )
            .unwrap();
            if let Some(o) = online {
                eitri::replace_file(b,
                    std::path::Path::new(&p.join("online")),
                    format!("{o}\n").as_bytes(),
                )
                .unwrap();
            }
        };
        let desktop = d.path().join("sys-desktop");
        eitri::fs::create_dir_all(b, &desktop).unwrap();
        assert_eq!(
            probe(&desktop).power(b),
            Power {
                battery: false,
                on_ac: true
            }
        );
        let laptop = d.path().join("sys-laptop");
        supply(&laptop, "BAT0", "Battery", None);
        supply(&laptop, "AC", "Mains", Some("0"));
        assert_eq!(
            probe(&laptop).power(b),
            Power {
                battery: true,
                on_ac: false
            }
        );
        eitri::replace_file(b,
            std::path::Path::new(&laptop.join("class/power_supply/AC/online")),
            "1\n".as_bytes(),
        )
        .unwrap();
        assert_eq!(
            probe(&laptop).power(b),
            Power {
                battery: true,
                on_ac: true
            }
        );

        // the machine state: memory, boot, power; no pressure (the look's alone): a host with no pressure files still
        // gives its machine
        let pr = d.path().join("proc");
        eitri::fs::create_dir_all(b, pr.join("sys/kernel/random")).unwrap();
        eitri::replace_file(b,
            std::path::Path::new(&pr.join("meminfo")),
            "MemTotal: 8388608 kB\nMemAvailable: 4194304 kB\n".as_bytes(),
        )
        .unwrap();
        eitri::replace_file(b,
            std::path::Path::new(&pr.join("sys/kernel/random/boot_id")),
            "b1\n".as_bytes(),
        )
        .unwrap();
        let p = probe(&laptop);
        for role in [MachineRole::Dedicated, MachineRole::Shared] {
            let m = p.machine(b, 1000, &Limits::for_role(role, 8192, 4)).unwrap();
            assert_eq!(
                (
                    m.mem_total_mib,
                    m.mem_available_mib,
                    m.boot_id.as_str(),
                    m.now,
                    m.on_ac
                ),
                (8192, 4096, "b1", 1000, true)
            );
            assert!(m.running.is_empty());
        }
    }).unwrap();
    }

    // [D] pure (a fixture /dev and /sys): `kvm` for /dev/kvm, `gpu` for a render node of a real driver or NVIDIA's
    // control device with a card; a vgem or vkms node, NVIDIA's control device alone, or nothing gives none
    /// The power that supplies give, each a name and its files in a stand-in `/sys`.
    fn power_of(b: &saman::Blocking, supplies: &[(&str, &[(&str, &str)])]) -> Power {
        let sys = tempfile::tempdir().unwrap();
        for (name, files) in supplies {
            let dir = sys.path().join("class/power_supply").join(name);
            eitri::fs::create_dir_all(b, &dir).unwrap();
            for (file, text) in *files {
                eitri::fs::write(b, dir.join(file), format!("{text}\n")).unwrap();
            }
        }
        power_at(b, sys.path())
    }

    /// The battery of a wireless mouse, as the desktop's kernel shows it (measured 2026-12-23).
    const MOUSE: (&str, &[(&str, &str)]) = (
        "hidpp_battery_0",
        &[("type", "Battery"), ("scope", "Device"), ("online", "0")],
    );

    const MAINS_POWER: Power = Power {
        battery: false,
        on_ac: true,
    };

    const ON_BATTERY: Power = Power {
        battery: true,
        on_ac: false,
    };

    // [D] (the fleet's canary of 2026-12-23): the battery of a device is not the machine's, so a desktop with a wireless
    // mouse is on mains power
    #[test]
    fn a_devices_battery_is_not_the_machines() {
        saman::entry(|b| assert_eq!(power_of(b, &[MOUSE]), MAINS_POWER)).unwrap();
    }

    // [D]: nor is a device's supply the machine's mains: a laptop on battery stays so beside a mouse in its charger
    #[test]
    fn a_devices_supply_is_not_the_machines_mains() {
        saman::entry(|b| {
            let own: (&str, &[(&str, &str)]) =
                ("BAT0", &[("type", "Battery"), ("scope", "System")]);
            let charger: (&str, &[(&str, &str)]) = (
                "mouse_charger",
                &[("type", "USB"), ("scope", "Device"), ("online", "1")],
            );
            assert_eq!(power_of(b, &[MOUSE, own, charger]), ON_BATTERY);
        })
        .unwrap();
    }

    // [D]: a battery that says no scope, or `System`, is the machine's (most laptops have no `scope` file)
    #[test]
    fn a_battery_with_no_scope_is_the_machines() {
        saman::entry(|b| {
            assert_eq!(
                power_of(b, &[MOUSE, ("BAT0", &[("type", "Battery")])]),
                ON_BATTERY
            );
            assert_eq!(
                power_of(b, &[("BAT0", &[("type", "Battery"), ("scope", "System")])]),
                ON_BATTERY
            );
        })
        .unwrap();
    }

    /// [D] (perf-exclusive.sh) A user slice without the cpuset controller refuses an island with the reason and the
    /// fix; one with it is fine.
    #[test]
    fn an_island_without_cpuset_is_refused() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let mgr = d.path().join("mgr");
            eitri::fs::create_dir_all(b, &mgr).unwrap();
            let p = Probe {
                name: "m".into(),
                proc_root: d.path().join("proc"),
                sys_root: d.path().join("sys"),
                manager: mgr.clone(),
                runtime_dir: d.path().join("run"),
                folder: d.path().to_path_buf(),
                slice_root: "t".into(),
            };
            eitri::replace_file(
                b,
                std::path::Path::new(&mgr.join("cgroup.controllers")),
                "cpu memory pids io\n".as_bytes(),
            )
            .unwrap();
            let e = p.island_cpuset(b).unwrap_err().to_string();
            assert!(
                e.contains("cpuset") && e.contains("Delegate=") && e.contains("whole machine"),
                "{e}"
            );
            eitri::replace_file(
                b,
                std::path::Path::new(&mgr.join("cgroup.controllers")),
                "cpuset cpu io memory pids\n".as_bytes(),
            )
            .unwrap();
            p.island_cpuset(b).unwrap();
            // a manager that can't be read is no cpuset either
            eitri::fs::remove_file(b, mgr.join("cgroup.controllers")).unwrap();
            assert!(p.island_cpuset(b).is_err());
        })
        .unwrap();
    }

    #[test]
    fn devices_are_the_gpu_and_kvm_this_user_can_open() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (dev, sys) = (d.path().join("dev"), d.path().join("sys"));
            eitri::fs::create_dir_all(b, dev.join("dri")).unwrap();
            let p = Probe {
                name: "m".into(),
                proc_root: d.path().join("proc"),
                sys_root: sys.clone(),
                manager: d.path().join("mgr"),
                runtime_dir: d.path().join("run"),
                folder: d.path().to_path_buf(),
                slice_root: "t".into(),
            };
            let node =
                |path: &Path| eitri::replace_file(b, std::path::Path::new(&path), b"").unwrap();
            let driver = |n: &str, name: &str| {
                let at = sys.join("class/drm").join(n).join("device");
                eitri::fs::create_dir_all(b, &at).unwrap();
                eitri::fs::symlink(b, format!("../../../bus/drivers/{name}"), at.join("driver"))
                    .unwrap();
            };
            assert!(p.devices(b, &dev).is_empty());
            assert!(p.devices(b, &d.path().join("missing")).is_empty());
            node(&dev.join("dri/card0"));
            node(&dev.join("dri/renderD128"));
            driver("renderD128", "vgem");
            node(&dev.join("nvidiactl"));
            assert!(
                p.devices(b, &dev).is_empty(),
                "vgem, a card node, nvidiactl alone"
            );
            node(&dev.join("nvidia-uvm"));
            assert!(p.devices(b, &dev).is_empty(), "nvidia-uvm is no card");
            node(&dev.join("nvidia0"));
            assert_eq!(p.devices(b, &dev), ["gpu"]);
            eitri::fs::remove_file(b, dev.join("nvidia0")).unwrap();
            node(&dev.join("dri/renderD129"));
            driver("renderD129", "amdgpu");
            assert_eq!(p.devices(b, &dev), ["gpu"]);
            node(&dev.join("kvm"));
            assert_eq!(p.devices(b, &dev), ["gpu", "kvm"]);
            for n in ["dri/renderD129", "nvidiactl"] {
                eitri::fs::remove_file(b, dev.join(n)).unwrap();
            }
            assert_eq!(p.devices(b, &dev), ["kvm"]);
            node(&dev.join("udmabuf"));
            assert_eq!(p.devices(b, &dev), ["kvm", "udmabuf"]);
            node(&dev.join("fuse"));
            assert_eq!(p.devices(b, &dev), ["kvm", "udmabuf", "fuse"]);
            eitri::fs::remove_file(b, dev.join("fuse")).unwrap();
            assert_eq!(p.render_node(b, &dev), None);
            node(&dev.join("dri/renderD130"));
            driver("renderD130", "i915");
            assert_eq!(
                p.render_node(b, &dev).as_deref(),
                Some("/dev/dri/renderD130")
            );
        })
        .unwrap();
    }
}

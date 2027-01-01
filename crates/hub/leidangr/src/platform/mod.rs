//! What the jobs ask of the operating system (`docs/develop/standards/platform.md`): the units and slices that hold a
//! job, the reads of this machine and the small differences below. Where a system has no such thing the answer is "none".

use std::path::{Path, PathBuf};

use crate::runners::local::Admission;
use crate::runners::queue::Queue;

/// The kernel's process tree, where there is one.
pub(crate) const PROC: &str = "/proc";
/// The longest path of a Unix socket.
pub(crate) const SOCKET_PATH_MAX: usize = if cfg!(target_os = "macos") { 103 } else { 107 };
/// Whether a job's memory can be capped (macOS has no such cap).
pub(crate) const CAPS_JOB_MEMORY: bool = cfg!(not(target_os = "macos"));
/// Whether podman runs on this machine itself, so a rootful one is refused (on macOS it runs in its own machine).
#[cfg(test)]
pub(crate) const PODMAN_IS_NATIVE: bool = cfg!(not(target_os = "macos"));

/// What the local runner reads of its machine for the live count.
#[cfg(target_os = "linux")]
pub(crate) struct LocalProbe(Option<jord::linux::probe::Probe>);
#[cfg(not(target_os = "linux"))]
pub(crate) struct LocalProbe;

#[cfg(target_os = "linux")]
impl LocalProbe {
    /// The probe that reads for FOLDER (the hub's job folder); none under a fixed count.
    pub(crate) fn new(b: &saman::Blocking, admission: Admission, folder: &Path) -> LocalProbe {
        LocalProbe(match admission {
            Admission::Live => {
                match jord::linux::probe::Probe::system(b, "local", "drgnx-hub", folder) {
                    Ok(p) => Some(p),
                    Err(e) => {
                        tracing::warn!("runners: this machine's probe (its slot count): {e}");
                        None
                    }
                }
            }
            Admission::Fixed(_) => None,
        })
    }

    /// The CPUs a job may use; none when the probe cannot say.
    pub(crate) fn cpus(&self, b: &saman::Blocking) -> Option<usize> {
        match self.0.as_ref().map(|p| p.cpus_usable(b)) {
            Some(Ok(cpus)) => Some(cpus.len()),
            _ => None,
        }
    }
}

#[cfg(not(target_os = "linux"))]
impl LocalProbe {
    pub(crate) fn new(_b: &saman::Blocking, _admission: Admission, _folder: &Path) -> LocalProbe {
        LocalProbe
    }

    pub(crate) fn cpus(&self, _b: &saman::Blocking) -> Option<usize> {
        None
    }
}

/// What a job here uses, in MiB: its SLICE's non-reclaimable memory (`anon + kernel + shmem`, never the page cache: the
/// one definition, [`jord::linux::probe::CgroupStat::need_bytes`]), under the user manager's cgroup MANAGER; none
/// when the slice can't be read (design §0.3 R2).
#[cfg(target_os = "linux")]
pub(crate) fn slice_used_mib(b: &saman::Blocking, manager: &Path, slice: &str) -> Option<u64> {
    let dir = manager.join(jord::linux::probe::slice_path(slice));
    let s = jord::linux::probe::CgroupStat::read(b, &dir).ok()?;
    Some(s.need_mib())
}

/// The queue counts the use of the hub's own jobs ([`Queue::read_local_use`]): each job's slice under this process's user
/// manager.
pub(crate) fn read_local_use(queue: &Queue, b: &saman::Blocking) {
    #[cfg(target_os = "linux")]
    {
        let manager = own_manager(b);
        queue.read_local_use(Box::new(move |b, id| {
            slice_used_mib(b, &manager, &crate::exec::unit::job_slice_name(id))
        }));
    }
    #[cfg(not(target_os = "linux"))]
    let _no_slices_here = (queue, b);
}

/// The cgroup folder of this process's user manager.
#[cfg(target_os = "linux")]
fn own_manager(b: &saman::Blocking) -> PathBuf {
    let uid = rustix::process::getuid().as_raw();
    let own = eitri::fs::read_to_string(b, "/proc/self/cgroup").unwrap_or_default();
    Path::new("/sys/fs/cgroup").join(jord::linux::probe::manager_cgroup(&own, uid))
}

/// The cgroup folder of local job ID's slice (`drgnx-job-<id>.slice`) under this process's user manager.
#[cfg(target_os = "linux")]
fn job_slice_dir(b: &saman::Blocking, id: &str) -> PathBuf {
    own_manager(b).join(jord::linux::probe::slice_path(
        &crate::exec::unit::job_slice_name(id),
    ))
}

/// The folder of job ID's slice, for its guard.
pub(crate) async fn guard_slice_dir(id: String) -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        let job = id.clone();
        crate::clock::blocking(move |b| job_slice_dir(b, &job))
            .await
            .inspect_err(|e| tracing::warn!("exec: job {id}: its slice was not found: {e}"))
            .ok()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _no_slices_here = id;
        None
    }
}

/// Job ID's SLICE holds no more than MEMORY: its limit is the job's, whatever runs in it.
pub(crate) async fn limit_slice(id: &str, slice: &str, memory: String) {
    #[cfg(target_os = "linux")]
    {
        let s = slice.to_string();
        let set = crate::clock::blocking(move |b| {
            jord::linux::slices::set(b, &s, &[("MemoryMax", memory)])
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r.map_err(|e| e.to_string()));
        if let Err(e) = set {
            tracing::warn!("job {id}: its slice's memory limit not set ({e}); its scope's holds");
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _no_slices_here = (id, slice, memory);
}

/// The job's SLICE goes with the job (what is left in it, and the limit set on it).
pub(crate) async fn forget_slice(slice: String) {
    #[cfg(target_os = "linux")]
    annall::done(
        crate::clock::blocking(move |b| jord::linux::slices::forget(b, &slice)).await,
        "crate::clock::blocking",
    );
    #[cfg(not(target_os = "linux"))]
    let _no_slices_here = slice;
}

/// The unit of job ID frozen (FROZEN) or let go on; a failure is told.
pub(crate) fn freeze_unit(b: &saman::Blocking, id: &str, frozen: bool) {
    #[cfg(target_os = "linux")]
    {
        let unit = crate::exec::unit::unit_name(id);
        if let Err(e) = jord::linux::unit::freeze(b, &unit, frozen) {
            let verb = if frozen { "frozen" } else { "thawed" };
            tracing::warn!("job {id}: the unit is not {verb}: {e}");
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _only_on_linux = (b, id, frozen);
}

/// The process that leads job ID's scope, found by the scope's fixed name ([`crate::exec::unit::unit_name`]) in the
/// job's slice, with its start time; none when the scope does not live (its cgroup goes with its last process) or no
/// user systemd runs here.
#[cfg(target_os = "linux")]
pub fn scope_leader(b: &saman::Blocking, id: &str) -> Option<(i32, u64)> {
    use crate::exec::unit::{leader_in, systemd_user, unit_name};
    if !systemd_user(b) {
        return None;
    }
    let scope = job_slice_dir(b, id).join(format!("{}.scope", unit_name(id)));
    leader_in(b, &scope)
}

/// See the Linux one: no scope elsewhere.
#[cfg(not(target_os = "linux"))]
pub fn scope_leader(_b: &saman::Blocking, _id: &str) -> Option<(i32, u64)> {
    None
}

/// Waits for the end of the process PID that started at START_TIME by the kernel's event; false where there is none to
/// wait for (the caller looks instead).
pub(crate) async fn gone_by_event(pid: i32, start_time: u64) -> bool {
    #[cfg(target_os = "linux")]
    if let Some(fd) = rustix::process::Pid::from_raw(pid)
        .and_then(|p| rustix::process::pidfd_open(p, rustix::process::PidfdFlags::empty()).ok())
    {
        // checked once the descriptor is held, so a reused pid is never waited on
        if !crate::exec::unit::runs_async(pid, start_time).await {
            return true;
        }
        // SAFETY: `fd` is an open pidfd that the `AsyncFd` now owns for as long as it lives.
        let registered = unsafe {
            tokio::io::unix::AsyncFd::register_with_interest(fd, tokio::io::Interest::READABLE)
        };
        if let Ok(a) = registered {
            annall::done(a.readable().await, "mod");
            return true;
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _no_pidfd_here = (pid, start_time);
    false
}

/// The file that tells this process's memory (tests).
#[cfg(test)]
pub(crate) fn own_status() -> PathBuf {
    Path::new(PROC)
        .join(std::process::id().to_string())
        .join("status")
}

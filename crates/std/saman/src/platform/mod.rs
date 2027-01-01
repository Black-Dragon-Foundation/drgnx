//! What the stall judge and the task dump ask of the system: a thread's id and files in the kernel, the process's
//! mappings, its cgroup and whether a walk of a stack takes a lock.

pub mod evidence;
pub(crate) mod kept;

/// Whether the system has the kernel's files that the judge reads (Linux's `/proc`).
pub(crate) const PROC: bool = cfg!(target_os = "linux");

/// The kernel's id of this thread: `/proc/thread-self` links to `<pid>/task/<tid>`.
#[cfg(target_os = "linux")]
pub(crate) fn tid() -> i64 {
    std::fs::read_link("/proc/thread-self")
        .ok()
        .and_then(|p| p.file_name()?.to_str()?.parse().ok())
        .unwrap_or(0)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn tid() -> i64 {
    0
}

/// This process's mappings now; none off Linux.
pub fn maps_now() -> Option<Vec<crate::stall::Mapping>> {
    if !PROC {
        return None;
    }
    use std::io::Read;
    let mut text = String::new();
    // procfs, not a disk (see `proc_read`)
    std::fs::File::open("/proc/self/maps")
        .ok()?
        .read_to_string(&mut text)
        .ok()?;
    Some(crate::stall::parse_maps(&text))
}

/// The kernel's file F of thread TID (`/proc/self/task/TID/F`); none off Linux or when the thread has ended.
pub(crate) fn proc_read(tid: i64, f: &str) -> Option<String> {
    if !PROC {
        return None;
    }
    // procfs, not a disk: a file of the kernel's, read through the handle (saman is below eitri, which owns file reads)
    use std::io::Read;
    let mut text = String::new();
    std::fs::File::open(format!("/proc/self/task/{tid}/{f}"))
        .ok()?
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

/// The folder of the process's own cgroup (v2) from `/proc/self/cgroup`: `0::/path` is `/sys/fs/cgroup/path`; none for a
/// cgroup v1 host or a file that names none.
pub fn cgroup_dir(proc_cgroup: &str) -> Option<String> {
    let path = proc_cgroup.lines().find_map(|l| l.strip_prefix("0::"))?;
    let path = path.trim();
    Some(if path == "/" || path.is_empty() {
        "/sys/fs/cgroup".to_owned()
    } else {
        format!("/sys/fs/cgroup{path}")
    })
}

/// Whether the walk of a stack takes no lock here: glibc 2.35 and later, whose `_dl_find_object` finds the unwind table of
/// an address with none (the unwinder's own lock is for tables that a program registers, and this one registers none).
pub fn walks_without_a_lock() -> bool {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // SAFETY: gnu_get_libc_version returns a static NUL-ended string.
        let text = unsafe { std::ffi::CStr::from_ptr(libc::gnu_get_libc_version()) };
        let text = text.to_string_lossy();
        let mut parts = text.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
        let (major, minor) = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
        (major, minor) >= (2, 35)
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_own_cgroup_folder_is_read_from_proc_self_cgroup() {
        assert_eq!(
            cgroup_dir("0::/user.slice/app.scope\n").as_deref(),
            Some("/sys/fs/cgroup/user.slice/app.scope")
        );
        // in a container with its own cgroup namespace the hub's folder is the root of the mount
        assert_eq!(cgroup_dir("0::/\n").as_deref(), Some("/sys/fs/cgroup"));
        assert_eq!(cgroup_dir("12:cpu:/x\n"), None);
    }
}

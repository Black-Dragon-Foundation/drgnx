//! A PSI trigger on the runner's own cgroup (runners repair, batch 8): the kernel wakes a poll when memory stalls
//! cross a threshold in a window, so `ready` follows pressure and no timer reads it. The cgroup is the one the runner
//! runs in; where it is not delegated to the runner (the file does not open for writing) there is no trigger, and the
//! loop keeps its timer for `ready`, with one log line that says so.

use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

/// The stall the trigger waits for: `some` tasks stalled 150 ms in a 1 s window.
const TRIGGER: &[u8] = b"some 150000 1000000\0";

/// The cgroup v2 directory of this process, from `/proc/self/cgroup` TEXT (`0::/path`).
fn cgroup_dir(text: &str) -> Option<String> {
    let path = text.lines().find_map(|l| l.strip_prefix("0::"))?;
    Some(format!("/sys/fs/cgroup{path}"))
}

/// Opens FILE for reading and writing, the trigger's way (no `O_CREAT`).
fn open_rw(file: &str) -> Option<OwnedFd> {
    let c = CString::new(file).ok()?;
    // SAFETY: C is a valid NUL-terminated path; the result is checked before it is owned.
    let fd = unsafe {
        libc::open(
            c.as_ptr(),
            libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    // SAFETY: FD is a fresh descriptor that nothing else owns.
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Arms the trigger on the cgroup of TEXT's process and starts the thread that calls WAKE at each event. False: the
/// cgroup is not delegated, or the thread did not start; nothing runs then.
pub(super) fn arm(cgroup_text: &str, wake: Box<dyn Fn() -> bool + Send>) -> bool {
    let Some(dir) = cgroup_dir(cgroup_text) else {
        return false;
    };
    let Some(fd) = open_rw(&format!("{dir}/memory.pressure")) else {
        return false;
    };
    // SAFETY: TRIGGER is a NUL-terminated buffer of the given length; FD is open.
    let wrote = unsafe { libc::write(fd.as_raw_fd(), TRIGGER.as_ptr().cast(), TRIGGER.len()) };
    if wrote < 0 {
        return false;
    }
    saman::spawn_thread("sleipnir-psi", move |_b| {
        loop {
            let mut p = libc::pollfd {
                fd: fd.as_raw_fd(),
                events: libc::POLLPRI,
                revents: 0,
            };
            // SAFETY: P is one valid pollfd; -1 waits for the kernel's event.
            let n = unsafe { libc::poll(&mut p, 1, -1) };
            if n < 0 {
                if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return;
            }
            if p.revents & libc::POLLERR != 0 {
                return;
            }
            if p.revents & libc::POLLPRI != 0 && !wake() {
                return;
            }
        }
    })
    .is_ok()
}

#[cfg(test)]
mod tests {
    use super::cgroup_dir;

    /// [U] The runner's cgroup is read from the unified line.
    #[test]
    fn the_cgroup_dir_is_the_unified_line() {
        assert_eq!(
            cgroup_dir("0::/user.slice/u.service\n").as_deref(),
            Some("/sys/fs/cgroup/user.slice/u.service")
        );
        assert_eq!(cgroup_dir("1:cpu:/x\n"), None);
    }
}

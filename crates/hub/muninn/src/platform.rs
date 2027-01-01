//! What the operating system decides for the search and its workers (`docs/develop/standards/platform.md`): the kernel's
//! trees, which resources a sandboxed worker can be capped in and stood still in, the battery and the load, and the
//! kernel's announcements of a change of the devices or the power.

use crate::search::host_watch::HostEvent;
use crate::search::power::{pmset_on_battery, sysfs_on_battery};
use std::path::Path;

/// Where the kernel tells about the processes (a system without it has no such folder).
pub(crate) const PROC: &str = "/proc";
/// The root of sysfs.
pub(crate) const SYS: &str = "/sys";
/// `max_user_watches`: the user's budget of folder watches.
pub(crate) const MAX_USER_WATCHES: &str = "/proc/sys/fs/inotify/max_user_watches";

/// Whether a sandbox can cap a process's resources (macOS refuses the field: Seatbelt has no such limit to set).
pub(crate) const CAPS_RESOURCES: bool = cfg!(target_os = "linux");
/// Whether the sandbox runs the helper under its own path inside (else this program is granted and run as it is).
pub(crate) const HELPER_INSIDE: bool = cfg!(target_os = "linux");
/// Whether a fetched grammar's worker can be stopped between two requests.
pub(crate) const WORKER_STOPS: bool = cfg!(target_os = "linux");

/// `ru_maxrss` in bytes: a Mac counts bytes, Linux counts KiB.
pub(crate) fn maxrss_bytes(max: u64) -> u64 {
    if cfg!(target_os = "macos") {
        max
    } else {
        max << 10
    }
}

/// On battery, by this system's rule. ROOT is the sysfs root. On macOS only [`SYS`] means the machine (`pmset`): any
/// other ROOT is a test's stand-in sysfs (`--test-power-root`), read by the sysfs rule there too, so the battery rows
/// hold on a Mac as on Linux. Both rules read files or run `pmset`, so the caller shows the token.
pub(crate) fn on_battery(b: &saman::Blocking, root: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        if root != Path::new(SYS) {
            return sysfs_on_battery(b, root);
        }
        crate::proc::Command::new("pmset")
            .args(["-g", "ps"])
            .output(b)
            .is_ok_and(|o| pmset_on_battery(&String::from_utf8_lossy(&o.stdout)))
    }
    #[cfg(not(target_os = "macos"))]
    {
        // the sysfs rule reads files: the token is shown for it, though its reads take none yet
        _ = (b, pmset_on_battery);
        sysfs_on_battery(b, root)
    }
}

/// The 1-minute load average and the online CPUs of the machine that ROOT stands for; none when unknown. The sysfs root
/// [`SYS`] is the machine itself; another ROOT is a test's stand-in.
pub(crate) fn load(
    b: &saman::Blocking,
    root: &Path,
    first_load: fn(&str) -> Option<f64>,
    cpu_count: fn(&str) -> Option<u32>,
) -> Option<(f64, u32)> {
    #[cfg(target_os = "macos")]
    if root == Path::new(SYS) {
        let o = crate::proc::Command::new("sysctl")
            .args(["-n", "vm.loadavg", "hw.logicalcpu"])
            .output(b)
            .ok()?;
        // `{ 1.23 1.10 1.00 }` then the CPUs
        let text = String::from_utf8_lossy(&o.stdout).into_owned();
        let mut lines = text.lines();
        let avg = lines.next()?.trim().trim_start_matches('{');
        return Some((first_load(avg)?, lines.next()?.trim().parse().ok()?));
    }
    let avg = if root == Path::new(SYS) {
        eitri::fs::read_to_string(b, "/proc/loadavg").ok()?
    } else {
        eitri::fs::read_to_string(b, root.join("loadavg")).ok()?
    };
    let online = eitri::fs::read_to_string(b, root.join("devices/system/cpu/online")).ok()?;
    Some((first_load(&avg)?, cpu_count(&online)?))
}

/// A running watch of the host: its thread ends at [`HostWatch::stop`].
#[cfg(target_os = "linux")]
pub struct HostWatch {
    wake: std::sync::Arc<std::os::fd::OwnedFd>,
    thread: std::thread::JoinHandle<()>,
}

#[cfg(target_os = "linux")]
impl HostWatch {
    /// Starts the watch: CHANGED is called on the thread once per kind of change in a burst of kernel messages. None
    /// when the socket, the eventfd or the thread cannot be made (a sandbox with no uevent socket): the machine is then
    /// read at each ask only. The thread is named NAME (at most 15 bytes: the kernel's limit). No interval: the thread
    /// waits in `poll` on the socket and on an eventfd that the stop writes.
    pub fn start(name: &str, changed: impl Fn(HostEvent) + Send + 'static) -> Option<HostWatch> {
        use crate::search::host_watch::events_of;
        use rustix::net::{AddressFamily, RecvFlags, SocketType, bind, netlink, recv, socket};
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        let fd = socket(
            AddressFamily::NETLINK,
            SocketType::DGRAM,
            Some(netlink::KOBJECT_UEVENT),
        )
        .ok()?;
        // group 1: the kernel's own messages (udev's re-sent ones are group 2)
        bind(&fd, &netlink::SocketAddrNetlink::new(0, 1)).ok()?;
        // SAFETY: eventfd(2) takes no pointer; the descriptor it returns (when not negative) is ours alone.
        let wake_fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC) };
        if wake_fd < 0 {
            return None;
        }
        // SAFETY: `wake_fd` is a fresh descriptor that nothing else owns.
        let wake = std::sync::Arc::new(unsafe { OwnedFd::from_raw_fd(wake_fd) });
        let waiting = wake.clone();
        let thread = saman::spawn_thread(name, move |_b| {
            let mut buf = vec![0u8; 16 * 1024];
            loop {
                let mut fds = [
                    libc::pollfd {
                        fd: fd.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: waiting.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                // SAFETY: FDS is two live `pollfd`s, and both descriptors stay open for the call (this thread holds them).
                let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
                if n < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    return;
                }
                if fds[1].revents != 0 {
                    return;
                }
                if fds[0].revents == 0 {
                    continue;
                }
                let mut seen: Vec<HostEvent> = Vec::new();
                let mut take = |n: usize, buf: &[u8]| {
                    for e in events_of([&buf[..n]]) {
                        if !seen.contains(&e) {
                            seen.push(e);
                        }
                    }
                };
                match recv(&fd, &mut buf, RecvFlags::empty()) {
                    Ok((n, _)) => take(n.min(buf.len()), &buf),
                    Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => continue,
                    Err(_) => return,
                }
                // what is queued now is the same burst: one call per kind
                while let Ok((n, _)) = recv(&fd, &mut buf, RecvFlags::DONTWAIT) {
                    take(n.min(buf.len()), &buf);
                }
                for e in seen {
                    changed(e);
                }
            }
        })
        .ok()?;
        Some(HostWatch { wake, thread })
    }

    /// Ends the thread and waits for it.
    pub fn stop(self, b: &saman::Blocking) {
        use std::os::fd::AsRawFd;
        let one = 1u64.to_ne_bytes();
        // SAFETY: write(2) of eight live bytes to the eventfd, which `wake` keeps open (the thread's copy too).
        unsafe { libc::write(self.wake.as_raw_fd(), one.as_ptr().cast(), one.len()) };
        annall::done(saman::join(b, self.thread), "host-watch");
    }
}

/// No uevents off Linux: the macOS watch is the platform's own (Metal's device observer, IOKit's power notices).
#[cfg(not(target_os = "linux"))]
pub struct HostWatch;

#[cfg(not(target_os = "linux"))]
impl HostWatch {
    pub fn start(_name: &str, _changed: impl Fn(HostEvent) + Send + 'static) -> Option<HostWatch> {
        None
    }

    pub fn stop(self, _b: &saman::Blocking) {}
}

/// Stops and continues the one process of a worker below ROOT, the sandbox's first: each process of the sandbox has
/// one child, and the worker itself refuses to start any before it loads the library, so it is the leaf and holds every
/// thread of the library. It is found once, at the first call (after the worker said that it is ready), and held by a
/// descriptor of the process, so that a signal reaches no other.
#[cfg(target_os = "linux")]
pub(crate) fn stops_the_leaf_of(root: i32) -> hrafn::chunk::worker::Still {
    use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
    let mut worker: Option<OwnedFd> = None;
    Box::new(move |b, still| {
        let fd = match &mut worker {
            Some(fd) => fd,
            none => {
                let pid = leaf_below(b, root)?;
                // SAFETY: pidfd_open(2) reads no memory of this process.
                let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
                let Ok(fd @ 0..) = i32::try_from(fd) else {
                    let e = std::io::Error::last_os_error();
                    return Err(format!("the worker cannot be held: {e}"));
                };
                // SAFETY: a descriptor that was opened just now and has no other owner.
                none.insert(unsafe { OwnedFd::from_raw_fd(fd) })
            }
        };
        let signal = if still { libc::SIGSTOP } else { libc::SIGCONT };
        // SAFETY: pidfd_send_signal(2) on an owned descriptor, with no siginfo.
        let sent = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                fd.as_raw_fd(),
                signal,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        if sent != 0 {
            let e = std::io::Error::last_os_error();
            return Err(format!("the worker cannot be stopped or continued: {e}"));
        }
        Ok(())
    })
}

/// Elsewhere there is no sandbox that runs a fetched grammar, so there is no worker to stop.
#[cfg(not(target_os = "linux"))]
pub(crate) fn stops_the_leaf_of(_root: i32) -> hrafn::chunk::worker::Still {
    Box::new(|_, _| Err("a worker of colours does not stand still here".to_owned()))
}

/// The last process of the chain of single children that starts at ROOT.
#[cfg(target_os = "linux")]
fn leaf_below(b: &saman::Blocking, root: i32) -> Result<i32, String> {
    let fail = |e: std::io::Error| format!("the worker's process was not found: {e}");
    let mut pid = root;
    // the sandbox puts two or three processes before the worker
    for _ in 0..8 {
        let mut below = Vec::new();
        for task in eitri::fs::read_dir(b, format!("/proc/{pid}/task")).map_err(fail)? {
            let list = task.map_err(fail)?.path().join("children");
            let list = eitri::fs::read_to_string(b, list).map_err(fail)?;
            below.extend(
                list.split_whitespace()
                    .filter_map(|p| p.parse::<i32>().ok()),
            );
        }
        match below[..] {
            [] => return Ok(pid),
            [one] => pid = one,
            _ => return Err("the worker has started a process".to_owned()),
        }
    }
    Err("the worker's process was not found".to_owned())
}

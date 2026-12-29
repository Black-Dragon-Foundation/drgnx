//! The one reader of the kernel's announcements of a change of the host's links, addresses and routes, for the runner
//! (`serve`) and for the hub (kanna's host-address watch, which starts it too; runner networking design §8): a
//! netlink route socket on the link, address and route groups, read by one thread that calls its owner's function once
//! per change (a burst of messages is one call). No interval: the thread waits in `poll` on the socket and on an
//! eventfd the stop writes, so the stop ends it at once.

use rustix::net::{AddressFamily, RecvFlags, SocketType, bind, netlink, recv, socket};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;

/// A running watch: its thread ends at [`NetWatch::stop`].
pub struct NetWatch {
    wake: Arc<OwnedFd>,
    thread: std::thread::JoinHandle<()>,
}

impl NetWatch {
    /// Starts the watch: CHANGED is called on the thread once per change the kernel announces. None when the socket, the
    /// eventfd or the thread cannot be made (the host then reports its network at each probe only).
    /// The thread is named NAME (at most 15 bytes: the kernel's limit).
    pub fn start(
        name: &str,
        changed: impl Fn(&saman::Blocking) + Send + 'static,
    ) -> Option<NetWatch> {
        let fd = socket(AddressFamily::NETLINK, SocketType::RAW, None).ok()?;
        // links up and down, addresses and routes of both families
        let groups = (libc::RTMGRP_LINK
            | libc::RTMGRP_IPV4_IFADDR
            | libc::RTMGRP_IPV6_IFADDR
            | libc::RTMGRP_IPV4_ROUTE
            | libc::RTMGRP_IPV6_ROUTE) as u32;
        bind(&fd, &netlink::SocketAddrNetlink::new(0, groups)).ok()?;
        // SAFETY: eventfd(2) takes no pointer; the descriptor it returns (when not negative) is ours alone.
        let wake_fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC) };
        if wake_fd < 0 {
            return None;
        }
        // SAFETY: `wake_fd` is a fresh descriptor that nothing else owns.
        let wake = Arc::new(unsafe { OwnedFd::from_raw_fd(wake_fd) });
        let waiting = wake.clone();
        let thread = saman::spawn_thread(name, move |b| {
            let mut buf = [0u8; 8192];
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
                if fds[0].revents != 0 {
                    match recv(&fd, &mut buf, RecvFlags::empty()) {
                        Ok(_) => {
                            // one change is several messages: what is queued now is read, then one call
                            while recv(&fd, &mut buf, RecvFlags::DONTWAIT).is_ok() {}
                            changed(b);
                        }
                        Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => {}
                        Err(_) => return,
                    }
                }
            }
        })
        .ok()?;
        Some(NetWatch { wake, thread })
    }

    /// Ends the thread and waits for it.
    pub fn stop(self, b: &saman::Blocking) {
        let one = 1u64.to_ne_bytes();
        // SAFETY: write(2) of eight live bytes to the eventfd, which `wake` keeps open (the thread's copy too).
        unsafe { libc::write(self.wake.as_raw_fd(), one.as_ptr().cast(), one.len()) };
        annall::done(saman::join(b, self.thread), "net-watch");
        drop(self.wake);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] this host: a started watch ends at its stop (the eventfd wakes its `poll`), not at the next change of the network
    #[test]
    fn a_started_watch_ends_at_its_stop() {
        saman::entry(|b| {
            // a sandbox with no route socket has nothing to watch: no watch, nothing to stop
            if let Some(w) = NetWatch::start("net-watch-test", |_| {}) {
                w.stop(b);
            }
        })
        .unwrap();
    }
}

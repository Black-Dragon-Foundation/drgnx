//! Install the filter on the calling thread (and so on everything it execs and starts from now on), and return the
//! listener fd. Under an outer njosn listener the call is answered by the outer (docs/develop/njosn.md, "Nesting"); the
//! fd is then a socket that [`crate::Listener::start`] reads.

use std::io;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};

use crate::program::{InstallOptions, native, program};

/// Install the listener's filter after `no_new_privs`, and return the listener fd, close-on-exec. `EBUSY`: a listener
/// that this crate cannot serve is already above this thread.
pub fn install(o: &InstallOptions) -> io::Result<OwnedFd> {
    let arch = native().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "no filter for this architecture",
        )
    })?;
    let prog: Vec<libc::sock_filter> = program(arch, o.calls)
        .iter()
        .map(|i| libc::sock_filter {
            code: i.code,
            jt: i.jt,
            jf: i.jf,
            k: i.k,
        })
        .collect();
    rustix::thread::set_no_new_privs(true).map_err(io::Error::from)?;
    let fprog = libc::sock_fprog {
        len: prog.len() as u16,
        filter: prog.as_ptr() as *mut _,
    };
    let mut flags = libc::SECCOMP_FILTER_FLAG_NEW_LISTENER;
    if o.wait_killable {
        flags |= libc::SECCOMP_FILTER_FLAG_WAIT_KILLABLE_RECV;
    }
    if o.restart_before_recv {
        flags |= crate::RESTART_BEFORE_RECV_FLAG;
    }
    // SAFETY: a valid program that outlives the call; no_new_privs is set.
    let r = unsafe {
        libc::syscall(
            libc::SYS_seccomp,
            libc::SECCOMP_SET_MODE_FILTER,
            flags,
            &fprog as *const libc::sock_fprog,
        )
    };
    if r < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the kernel (or the outer listener) just made this fd for us.
    let fd = unsafe { OwnedFd::from_raw_fd(r as RawFd) };
    // the kernel makes it close-on-exec; say so again, so no exec can carry it
    rustix::io::fcntl_setfd(&fd, rustix::io::FdFlags::CLOEXEC).map_err(io::Error::from)?;
    Ok(fd)
}

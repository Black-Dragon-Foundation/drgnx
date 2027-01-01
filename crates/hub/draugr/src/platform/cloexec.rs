//! Every descriptor from a number up marked close-on-exec, by the fastest way a system has.

use std::os::fd::RawFd;

/// Marks every descriptor from `first` up close-on-exec. Linux and Android (the same kernel call):
/// `close_range(first, ~0, CLOSE_RANGE_CLOEXEC)`; a kernel before 5.11 refuses it and the loop does the work.
/// No allocation, so it may run between a fork and an exec (the escape harness's runs without a sandbox use it too).
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn cloexec_from(first: RawFd) {
    const CLOSE_RANGE_CLOEXEC: libc::c_uint = 1 << 2;
    // SAFETY: a raw system call with integer arguments.
    let r = unsafe {
        libc::syscall(
            libc::SYS_close_range,
            first as libc::c_uint,
            libc::c_uint::MAX,
            CLOSE_RANGE_CLOEXEC,
        )
    };
    if r != 0 {
        cloexec_loop(first);
    }
}

/// Marks every descriptor from `first` up close-on-exec. macOS and the rest: no `close_range` with a close-on-exec
/// flag, so the loop. (Android is the branch above.)
#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub fn cloexec_from(first: RawFd) {
    cloexec_loop(first);
}

/// `fcntl(F_SETFD, FD_CLOEXEC)` on every number from `first` to the descriptor limit (a closed number answers
/// `EBADF`). An unlimited limit is taken as 2^20, Linux's default `nr_open`.
fn cloexec_loop(first: RawFd) {
    let mut lim = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit(2) writes into `lim`.
    let end = if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) } == 0 {
        lim.rlim_cur.min(1 << 20) as RawFd
    } else {
        1 << 20
    };
    for fd in first..end {
        // SAFETY: fcntl(2) with an integer argument; FD_CLOEXEC is the only descriptor flag.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
}

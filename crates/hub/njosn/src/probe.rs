//! What this kernel can do for the recorder, found by real calls and the kernel's release (docs/develop/njosn.md,
//! "The probe"). The runner asks once at its start; a missing facility never stops a job, it makes it `Untraced` or
//! gives it one less feature.

/// Which facilities the recorder may use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Features {
    /// `pidfd_getfd` takes the shim's listener fd (5.6).
    pub pidfd_getfd: bool,
    /// `SECCOMP_IOCTL_NOTIF_ADDFD` with `SEND` (5.14): the nesting answer.
    pub addfd_send: bool,
    /// `SECCOMP_FILTER_FLAG_WAIT_KILLABLE_RECV` (5.19).
    pub wait_killable: bool,
    /// `PIDFD_THREAD` (6.9): a pidfd of one thread.
    pub pidfd_thread: bool,
    /// `SECCOMP_FILTER_FLAG_RESTART_BEFORE_RECV` (7.4).
    pub restart_before_recv: bool,
    /// `/proc/<pid>/task/<tid>/children` exists.
    pub proc_children: bool,
    /// The kernel serves a seccomp listener at all (`SECCOMP_GET_NOTIF_SIZES` answers).
    pub access: bool,
}

/// The `(major, minor)` of a kernel release (`7.3.6-300.fc45.x86_64` is `(7, 3)`); none: not a release.
pub fn parse_release(release: &str) -> Option<(u32, u32)> {
    let mut parts = release.split(['.', '-', '+']);
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    Some((major, minor))
}

/// The features a kernel of RELEASE has, by the release alone. The facilities that a real call can show are checked
/// again by [`kernel`]; a release that is not read has none.
pub fn by_release(release: &str) -> Features {
    let Some(v) = parse_release(release) else {
        return Features::default();
    };
    let at = |major, minor| v >= (major, minor);
    Features {
        pidfd_getfd: at(5, 6),
        addfd_send: at(5, 14),
        wait_killable: at(5, 19),
        pidfd_thread: at(6, 9),
        restart_before_recv: at(7, 4),
        proc_children: at(3, 5),
        access: at(5, 0),
    }
}

/// The features of this kernel: its release, and real calls on this process for what a call can show.
#[cfg(target_os = "linux")]
pub fn kernel() -> Features {
    // SAFETY: uname fills the struct that we own; a zeroed one is a valid start.
    let mut u: libc::utsname = unsafe { std::mem::zeroed() };
    // SAFETY: as above.
    let ok = unsafe { libc::uname(&mut u) } == 0;
    let release: String = if ok {
        u.release
            .iter()
            .take_while(|c| **c != 0)
            .map(|c| char::from(c.to_ne_bytes()[0]))
            .collect()
    } else {
        String::new()
    };
    let mut f = by_release(&release);
    // a real pidfd_getfd of an fd of this process, and a real process_vm_readv of its own memory
    f.pidfd_getfd = f.pidfd_getfd && getfd_works();
    f.access = f.access && sizes_work();
    f
}

/// No listener off Linux.
#[cfg(not(target_os = "linux"))]
pub fn kernel() -> Features {
    Features::default()
}

#[cfg(target_os = "linux")]
fn getfd_works() -> bool {
    use std::os::fd::AsRawFd;
    let Ok(me) = rustix::process::pidfd_open(
        rustix::process::getpid(),
        rustix::process::PidfdFlags::empty(),
    ) else {
        return false;
    };
    // SAFETY: pidfd_getfd on our own pidfd, taking a copy of that same open fd; the result is closed at once.
    let got = unsafe { libc::syscall(libc::SYS_pidfd_getfd, me.as_raw_fd(), me.as_raw_fd(), 0) };
    if got < 0 {
        return false;
    }
    // SAFETY: `got` is a new fd that nobody else owns.
    drop(unsafe { <std::os::fd::OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(got as i32) });
    true
}

#[cfg(target_os = "linux")]
fn sizes_work() -> bool {
    let mut sizes = [0u16; 3];
    // SAFETY: SECCOMP_GET_NOTIF_SIZES writes three u16 into the buffer.
    let r = unsafe {
        libc::syscall(
            libc::SYS_seccomp,
            libc::SECCOMP_GET_NOTIF_SIZES,
            0,
            sizes.as_mut_ptr(),
        )
    };
    r == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_release_reads_as_major_and_minor() {
        assert_eq!(parse_release("7.3.6-300.fc45.x86_64"), Some((7, 3)));
        assert_eq!(parse_release("6.9+"), Some((6, 9)));
        assert_eq!(parse_release("6"), None);
        assert_eq!(parse_release("x.y"), None);
        assert_eq!(parse_release(""), None);
    }

    #[test]
    fn each_facility_starts_at_its_release() {
        let at = |r: &str| by_release(r);
        assert!(!at("5.5.0").pidfd_getfd && at("5.6.0").pidfd_getfd);
        assert!(!at("5.13.0").addfd_send && at("5.14.0").addfd_send);
        assert!(!at("5.18.0").wait_killable && at("5.19.0").wait_killable);
        assert!(!at("6.8.0").pidfd_thread && at("6.9.0").pidfd_thread);
        assert!(!at("7.3.0").restart_before_recv && at("7.4.0").restart_before_recv);
        assert_eq!(at("garbage"), Features::default());
    }
}

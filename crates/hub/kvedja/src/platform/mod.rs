//! What the CLI asks of the system: a signal to one process, the end of a unit, the supervisor of a hub and the two
//! commands that only one system has.

use std::path::{Path, PathBuf};

#[cfg(target_os = "linux")]
pub mod unit_end;

/// macOS starts the hub with launchd.
pub(crate) const LAUNCHD: bool = cfg!(target_os = "macos");

/// Android has no supervisor of a hub: systemd and launchd are desktop facts (a service is later work).
pub(crate) const NO_SUPERVISOR: bool = cfg!(target_os = "android");

/// Whether a connect to a hub whose queue is full waits: on Linux; macOS refuses it at once.
#[cfg(test)]
pub(crate) const A_FULL_QUEUE_HOLDS: bool = cfg!(target_os = "linux");

/// The unit whose end rings a wait (systemd is Linux's).
#[derive(Default)]
pub(crate) struct Units {
    #[cfg(target_os = "linux")]
    unit: Option<unit_end::UnitEnd>,
}

#[cfg(target_os = "linux")]
impl Units {
    /// The end of UNIT rings WAIT from now on.
    pub(crate) fn hear(
        &mut self,
        b: &saman::Blocking,
        unit: &str,
        wait: Option<&jord::linux::jobwait::Wait>,
        within: std::time::Duration,
    ) -> villa::Result<()> {
        if self.unit.as_ref().is_some_and(|u| u.hears(unit)) {
            return Ok(());
        }
        let Some(wait) = wait else {
            return Err(villa::Error::unavailable("this system has no wait to ring"));
        };
        self.unit = None;
        self.unit = Some(unit_end::UnitEnd::hear(b, unit, wait.ringer(), within)?);
        Ok(())
    }
}

#[cfg(not(target_os = "linux"))]
impl Units {
    pub(crate) fn hear(
        &mut self,
        _b: &saman::Blocking,
        unit: &str,
        _wait: Option<&jord::linux::jobwait::Wait>,
        _within: std::time::Duration,
    ) -> villa::Result<()> {
        Err(villa::Error::unavailable(format!(
            "no event tells here of the end of the unit {unit}"
        )))
    }
}

/// `agy-guard serve`: the socket, the program and the wrappers it may run under.
pub(crate) type Serve<'a> = (&'a Path, &'a Path, &'a [PathBuf]);

/// `agy-guard`, which is Linux's (the Secret Service): SERVE, else the check.
#[cfg(target_os = "linux")]
pub(crate) fn agy_guard(b: &saman::Blocking, serve: Option<Serve<'_>>) -> villa::Result<()> {
    let Some((socket, program, wrappers)) = serve else {
        annall::out_line(skyggna::agyguard::process::check());
        return Ok(());
    };
    skyggna::agyguard::process::run(b, socket, program, wrappers)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn agy_guard(_: &saman::Blocking, _: Option<Serve<'_>>) -> villa::Result<()> {
    Err(villa::Error::invalid("agy-guard is Linux only"))
}

/// `private-view`, which is Linux's: a mount.
#[cfg(target_os = "linux")]
pub(crate) fn private_view(b: &saman::Blocking, root: &Path, at: &Path) -> villa::Result<()> {
    skyggna::private_view::run(b, root, at)
}

/// No mount here: a chat on a Mac hides private files by its sandbox profile.
#[cfg(not(target_os = "linux"))]
pub(crate) fn private_view(_: &saman::Blocking, _: &Path, _: &Path) -> villa::Result<()> {
    Err(villa::Error::invalid("private-view is Linux only"))
}

/// SIGNAL to the process P, which CHECK says is still the one meant: through a pidfd on Linux, so the signal reaches that
/// process or none.
#[cfg(target_os = "linux")]
pub(crate) fn signal(
    p: libc::pid_t,
    signal: libc::c_int,
    check: impl FnOnce() -> villa::Result<()>,
) -> villa::Result<()> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    // SAFETY: pidfd_open(2) takes a pid and flags and returns a descriptor or -1.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, p, 0) };
    if fd < 0 {
        return Err(villa::Error::unavailable(format!(
            "pid {p}: {}",
            std::io::Error::last_os_error()
        )));
    }
    // SAFETY: the descriptor was just made here and is owned by no one else.
    let fd = unsafe { OwnedFd::from_raw_fd(i32::try_from(fd).unwrap_or(-1)) };
    check()?;
    // SAFETY: pidfd_send_signal(2) with a live pidfd, a signal number, no siginfo and no flags.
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
        return Err(villa::Error::unavailable(format!(
            "signal to pid {p}: {}",
            std::io::Error::last_os_error()
        )));
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn signal(
    p: libc::pid_t,
    signal: libc::c_int,
    check: impl FnOnce() -> villa::Result<()>,
) -> villa::Result<()> {
    check()?;
    // SAFETY: kill(2) of a process whose start time was just compared (the residual window `stop` states too).
    if unsafe { libc::kill(p, signal) } != 0 {
        return Err(villa::Error::unavailable(format!(
            "signal to pid {p}: {}",
            std::io::Error::last_os_error()
        )));
    }
    Ok(())
}

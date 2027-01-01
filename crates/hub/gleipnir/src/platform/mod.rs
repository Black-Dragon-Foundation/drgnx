//! What is the system's of the sandbox: the backends and their layers, and the system paths and calls that the rest of
//! the crate names.

pub mod backend;
pub mod bwrap;
pub mod check;
pub mod inner;
pub mod landlock;
pub mod probe;
pub mod seccomp;
pub mod trace;
#[cfg(target_os = "linux")]
pub mod view;

/// System paths no source may be, contain or lie inside, whatever the caller's context says.
pub const SYSTEM_CLOSED: &[&str] = &[
    "/proc",
    "/sys",
    "/dev",
    "/run/user",
    "/tmp/.X11-unix",
    "/tmp/.ICE-unix",
];

/// Ask for SIGTERM when the parent thread exits (Linux and Android: a Linux prctl). Elsewhere (macOS) nothing: the caller
/// has its check and its poll.
pub(crate) fn term_with_parent() -> Result<(), String> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    rustix::process::set_parent_process_death_signal(Some(rustix::process::Signal::TERM))
        .map_err(|e| format!("PR_SET_PDEATHSIG: {e}"))?;
    Ok(())
}

/// Whether the kernel says the state of a process here (`/proc`).
#[cfg(test)]
pub(crate) const HAS_PROCESS_STATE: bool = cfg!(any(target_os = "linux", target_os = "android"));

/// The state letter of process PID.
#[cfg(test)]
pub(crate) fn state_of(b: &saman::Blocking, pid: u32) -> Option<char> {
    let s = eitri::read_string(
        b,
        std::path::Path::new(&format!("/proc/{pid}/stat")),
        1 << 16,
    )
    .ok()?;
    s.rsplit(')').next()?.trim().chars().next()
}

/// The kernel's settings, and a folder inside them: closed to every sandbox.
#[cfg(test)]
pub(crate) const KERNEL_SETTINGS: &str = "/proc/sys";
#[cfg(test)]
pub(crate) const KERNEL_SETTINGS_INSIDE: &str = "/proc/sys/kernel";

/// [`SYSTEM_CLOSED`] as the test of the lists spells it.
#[cfg(test)]
pub(crate) const SYSTEM_CLOSED_SPELLED: &str =
    "/proc /sys /dev /run/user /tmp/.X11-unix /tmp/.ICE-unix";

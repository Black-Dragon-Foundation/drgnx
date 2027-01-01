//! The small differences between the systems that the rows of `it` meet.

use std::path::PathBuf;

/// Whether the kernel tells of a process's threads, start and images under `/proc`.
pub const LINUX: bool = cfg!(target_os = "linux");

/// The image PID runs.
#[cfg(target_os = "linux")]
pub fn image_of(b: &saman::Blocking, pid: u32) -> PathBuf {
    eitri::fs::read_link(b, crate::support::platform::proc(format!("{pid}/exe"))).unwrap()
}

/// The image PID runs: macOS has no `/proc`, so `proc_pidpath`.
#[cfg(not(target_os = "linux"))]
pub fn image_of(_b: &saman::Blocking, pid: u32) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is valid for the length passed.
    let n = unsafe { libc::proc_pidpath(pid as i32, buf.as_mut_ptr().cast(), buf.len() as u32) };
    assert!(
        n > 0,
        "proc_pidpath({pid}): {}",
        std::io::Error::last_os_error()
    );
    buf.truncate(n as usize);
    std::ffi::OsString::from_vec(buf).into()
}

//! What the binary asks of the system itself.

/// The process starts no other from now on, before it loads a stranger's library, so it is the only one that holds it.
#[cfg(target_os = "linux")]
pub fn refuse_new_processes() -> Result<(), gleipnir::seccomp::SeccompError> {
    gleipnir::seccomp::refuse_new_processes()
}

/// Where a system has no such filter there is no sandbox, and no fetched grammar runs.
#[cfg(not(target_os = "linux"))]
pub fn refuse_new_processes() -> Result<(), std::convert::Infallible> {
    Ok(())
}

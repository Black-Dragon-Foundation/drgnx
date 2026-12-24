//! Live moves on a running container: the controller's freeze pauses it ([`pause`]) and lets it go ([`unpause`]), and a
//! kill ends it through its cgroup ([`kill_job`]). A job's memory limit never changes after its start (the pool's guard).

use super::run;
use std::path::{Path, PathBuf};

#[track_caller]
fn podman(b: &saman::Blocking, args: &[&str]) -> villa::Result<String> {
    let out = run::limited(b, Path::new("podman"), args, &[], run::SYSTEMCTL_LIMIT)?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(villa::Error::io(format!(
            "podman {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

/// The cgroup directory of container NAME, from its process's `/proc/<pid>/cgroup`.
pub fn container_cgroup(b: &saman::Blocking, name: &str) -> villa::Result<PathBuf> {
    let pid = podman(b, &["inspect", "--format", "{{.State.Pid}}", name])?;
    let pid: u32 = pid
        .parse()
        .ok()
        .filter(|p| *p > 0)
        .ok_or_else(|| villa::Error::unavailable(format!("{name} is not running")))?;
    let text = eitri::read_string(
        b,
        std::path::Path::new(&format!("/proc/{pid}/cgroup")),
        eitri::SMALL_FILE,
    )
    .map_err(|e| villa::Error::io(format!("{name}'s cgroup: {e}")))?;
    let rel = text
        .lines()
        .find_map(|l| l.strip_prefix("0::"))
        .ok_or_else(|| {
            villa::Error::unavailable(format!("{name}'s process has no cgroup v2 line"))
        })?;
    Ok(Path::new("/sys/fs/cgroup").join(rel.trim().trim_start_matches('/')))
}

/// The two cgroup writes of a kill. The pool names them (`serve::pool::KILL`), the one owner of the property names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KillWrites {
    /// The limit file of the job's slice, and the value that takes the limit off.
    pub free: (&'static str, &'static str),
    /// The file of a cgroup that ends every process in it with a write of `1`.
    pub end: &'static str,
}

/// Ends the job whose slice is at SLICE_DIR: its limit goes first ([`free_slice`]), then every process of its containers.
/// Whether it found a container.
pub fn kill_job(b: &saman::Blocking, slice_dir: &Path, w: &KillWrites) -> villa::Result<bool> {
    if let Err(e) = free_slice(b, slice_dir, w) {
        annall::eline!("sleipnir: {e}");
    }
    kill_scopes(b, slice_dir, w.end)
}

/// Takes the memory limit off the slice at SLICE_DIR. job-exec, podman's client and its monitor are in the same slice as
/// the container: under a limit that is less than they use, the kernel holds them too, and the verdict comes minutes late.
/// A write of the file, not a systemd property: the kill waits for no other program, and it leaves no drop-in of a slice
/// that is gone by then.
pub fn free_slice(b: &saman::Blocking, slice_dir: &Path, w: &KillWrites) -> villa::Result<()> {
    let (file, value) = w.free;
    let file = slice_dir.join(file);
    match eitri::write_in_place(b, &file, value.as_bytes()) {
        Ok(()) => Ok(()),
        // the job ended before the write
        Err(_) if !eitri::fs::present(b, &file) => Ok(()),
        Err(e) => Err(villa::Error::io(format!("{}: {e}", file.display()))),
    }
}

/// Kills every process of the containers in the slice at SLICE_DIR, with a `1` in FILE of each container's scope (the
/// kernel's own kill of a whole cgroup). Podman makes the scopes `libpod-<id>.scope` there; its monitor's
/// (`libpod-conmon-<id>.scope`) and the job's own unit are left alone. Whether it found a container.
fn kill_scopes(b: &saman::Blocking, slice_dir: &Path, file: &str) -> villa::Result<bool> {
    let entries = match eitri::fs::read_dir(b, slice_dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(villa::Error::io(format!("{}: {e}", slice_dir.display()))),
    };
    let mut found = false;
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !name.starts_with("libpod-")
            || name.starts_with("libpod-conmon-")
            || !name.ends_with(".scope")
        {
            continue;
        }
        let file = e.path().join(file);
        match eitri::write_in_place(b, &file, b"1") {
            Ok(()) => found = true,
            // the container ended before the write
            Err(_) if !eitri::fs::present(b, &file) => {}
            Err(e) => return Err(villa::Error::io(format!("{}: {e}", file.display()))),
        }
    }
    Ok(found)
}

/// Pauses container NAME (`podman pause`: the cgroup freezer).
pub fn pause(b: &saman::Blocking, name: &str) -> villa::Result<()> {
    podman(b, &["pause", name]).map(|_| ())
}

/// Lets container NAME run again.
pub fn unpause(b: &saman::Blocking, name: &str) -> villa::Result<()> {
    podman(b, &["unpause", name]).map(|_| ())
}

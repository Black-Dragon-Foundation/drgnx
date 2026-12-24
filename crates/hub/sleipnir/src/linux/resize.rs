//! Live moves on a running container: the controller's freeze pauses it ([`pause`]) and lets it go ([`unpause`]). A
//! job's memory limit never changes after its start (the pool's guard).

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

/// Kills every process of the containers in the slice at SLICE_DIR, with a `1` in FILE of each container's scope (the
/// kernel's own kill of a whole cgroup). Whether it found a container.
pub fn kill_scopes(b: &saman::Blocking, slice_dir: &Path, file: &str) -> villa::Result<bool> {
    // red: finds none
    Ok(eitri::fs::present(b, slice_dir.join(file)) && file.is_empty())
}

/// Pauses container NAME (`podman pause`: the cgroup freezer).
pub fn pause(b: &saman::Blocking, name: &str) -> villa::Result<()> {
    podman(b, &["pause", name]).map(|_| ())
}

/// Lets container NAME run again.
pub fn unpause(b: &saman::Blocking, name: &str) -> villa::Result<()> {
    podman(b, &["unpause", name]).map(|_| ())
}

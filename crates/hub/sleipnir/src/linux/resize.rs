//! Live moves on a running job that never throttle it: running P4–P5 jobs yield CPU while P1–P2 jobs wait for it
//! ([`weights`]); a long build pauses at the ladder's pressure level on a dedicated machine ([`pause`]). A job's memory
//! limit never changes after its start (the pool's guard); the weights here are only the figures, the pool writes them.

use super::run;
use forseti::Priority;
use std::path::{Path, PathBuf};

/// The CPU weight of a running P4–P5 job while P1–P2 jobs wait for CPU.
pub const WEIGHT_YIELD: u32 = 20;
/// Every other job's CPU weight: systemd's default.
pub const WEIGHT_NORMAL: u32 = 100;

/// The CPU weight of each running job (its slice or unit, its priority): [`WEIGHT_YIELD`] for P4–P5 while P1–P2
/// jobs wait for CPU (WAITING_P12), [`WEIGHT_NORMAL`] otherwise, so a weight comes back once they no longer wait.
pub fn weights(running: &[(String, Priority)], waiting_p12: bool) -> Vec<(String, u32)> {
    running
        .iter()
        .map(|(unit, p)| {
            let yields = waiting_p12 && matches!(p, Priority::P4 | Priority::P5);
            (
                unit.clone(),
                if yields { WEIGHT_YIELD } else { WEIGHT_NORMAL },
            )
        })
        .collect()
}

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

/// Pauses container NAME (`podman pause`: the cgroup freezer).
pub fn pause(b: &saman::Blocking, name: &str) -> villa::Result<()> {
    podman(b, &["pause", name]).map(|_| ())
}

/// Lets container NAME run again.
pub fn unpause(b: &saman::Blocking, name: &str) -> villa::Result<()> {
    podman(b, &["unpause", name]).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [D] pure. While P1–P2 jobs wait for CPU, the running P4–P5 jobs drop to weight 20 and the others keep 100;
    /// once nothing of P1–P2 waits, every one is back at 100.
    #[test]
    fn weights_drop_while_p12_wait_and_restore() {
        let running: Vec<(String, Priority)> = [
            ("w-a.slice", Priority::P1),
            ("w-b.slice", Priority::P3),
            ("w-c.slice", Priority::P4),
            ("w-d.slice", Priority::P5),
        ]
        .iter()
        .map(|(u, p)| (u.to_string(), *p))
        .collect();
        let w = |waiting| -> Vec<u32> { weights(&running, waiting).iter().map(|x| x.1).collect() };
        assert_eq!(w(true), [100, 100, 20, 20]);
        assert_eq!(w(false), [100, 100, 100, 100]);
        assert_eq!(
            weights(&running, true)
                .iter()
                .map(|x| x.0.as_str())
                .collect::<Vec<_>>(),
            ["w-a.slice", "w-b.slice", "w-c.slice", "w-d.slice"]
        );
        assert!(weights(&[], true).is_empty());
    }
}

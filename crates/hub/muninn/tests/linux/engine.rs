//! The mock engine's servers that run now, as the Linux kernel lists processes.

use super::*;

/// RIG's servers that run now (not its `--list-devices` probes), from `/proc`.
pub(super) fn servers_of(b: &saman::Blocking, rig: &Rig) -> u64 {
    let log = rig.log.display().to_string();
    let Ok(dir) = eitri::fs::read_dir(b, "/proc") else {
        return 0;
    };
    dir.filter_map(Result::ok)
        .filter_map(|d| eitri::fs::read(b, d.path().join("cmdline")).ok())
        .map(|c| String::from_utf8_lossy(&c).replace('\0', " "))
        .filter(|c| c.contains(&log) && !c.contains("--list-devices"))
        .count() as u64
}

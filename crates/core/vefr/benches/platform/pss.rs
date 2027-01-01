//! The proportional memory of this process (Linux); 0 where the system does not say it.

use std::path::Path;

pub(crate) fn pss_bytes() -> f64 {
    let rollup = format!("/proc/{}/smaps_rollup", std::process::id());
    let s = eitri::read_under_string(Path::new("/proc"), Path::new(&rollup), 1 << 20)
        .unwrap_or_default();
    s.lines()
        .find_map(|l| l.strip_prefix("Pss:"))
        .and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<f64>().ok())
        .map_or(0.0, |kb| kb * 1024.0)
}

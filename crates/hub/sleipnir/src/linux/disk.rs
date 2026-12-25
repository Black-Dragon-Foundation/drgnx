//! A job's disk watch (the job helper's on Linux, job-exec's on a Mac): every [`EVERY`] it reads the runner folder's
//! free space; below the stop floor `S` (the disk policy's `stop-floor`, [`stop_floor`]) the job that grew most since
//! its start is stopped with `kill_reason("infra: disk")`. A job over the result of a build is stopped only below half of
//! `S` and after every other job ([`forseti::disk::hold::to_stop`]): its end is what frees that result.
//!
//! Each running job's helper does the same sum over the runner's `jobs/` folder: a job's growth is its attempt
//! folder's size now less its size when its helper started (`disk-start`), and what it wrote in its own parts of the
//! results of builds, over the attempts that have a start record and no `result.json`. Only the helper of the job that grew most acts, so one job is stopped per reading, and every
//! helper agrees which (ties go to the first folder by name).

use crate::jobs::result::RESULT;
use crate::linux::jobexec::{self, KILL_REASON};
use forseti::classify::infra;
use forseti::disk::hold;
use jord::linux::probe::Probe;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How often the watch reads the disk.
pub const EVERY: Duration = Duration::from_secs(10);
/// The attempt folder's size when its helper started, in bytes.
pub const DISK_START: &str = "disk-start";
/// The name, in the job's folder, of what the disk watch read when it stopped the job for a full disk ([`hold::Full`]): its
/// result carries it, so the hub knows the need of its next run.
pub const DISK_FULL: &str = "disk-full.json";

/// The bytes of the regular files under DIR, never following a link.
pub fn size(b: &saman::Blocking, dir: &Path) -> u64 {
    let Ok(rd) = eitri::fs::read_dir(b, dir) else {
        return 0;
    };
    let mut n = 0;
    for e in rd.flatten() {
        let Ok(m) = eitri::fs::symlink_metadata(b, e.path()) else {
            continue;
        };
        if m.is_dir() {
            n += size(b, &e.path());
        } else if m.is_file() {
            n += m.len();
        }
    }
    n
}

/// How much the running attempt in DIR grew since its helper started; none for an attempt that has no start record
/// or has ended.
pub fn growth(b: &saman::Blocking, dir: &Path) -> Option<u64> {
    if eitri::fs::present(b, dir.join(RESULT)) {
        return None;
    }
    let start: u64 = eitri::read_string(
        b,
        std::path::Path::new(&dir.join(DISK_START)),
        eitri::SMALL_FILE,
    )
    .ok()?
    .trim()
    .parse()
    .ok()?;
    Some(size(b, dir).saturating_sub(start))
}

/// The running attempt in DIR grew past its own cap (`disk_gib`, [`jord::linux::overlay::DISK_CAP`]): what it wrote in
/// its tree's layer, its `/tmp` on disk and its log, all under its folder.
pub fn over_cap(b: &saman::Blocking, dir: &Path) -> bool {
    match (jord::linux::overlay::disk_cap(b, dir), growth(b, dir)) {
        (Some(cap), Some(grew)) => grew > cap,
        _ => false,
    }
}

/// Whether the attempt in DIR may use the lower half of the stop floor ([`hold::low`]), by its record. One whose record
/// cannot be read may not.
fn low(b: &saman::Blocking, dir: &Path) -> bool {
    let text = eitri::fs::read(b, dir.join(jobexec::META)).unwrap_or_default();
    let mut meta: serde_json::Value = serde_json::from_slice(&text).unwrap_or_default();
    serde_json::from_value(meta["spec"].take()).is_ok_and(|spec| hold::low(&spec))
}

/// The running attempt under `<root>/jobs/` that the disk with FREE bytes left and the stop floor STOP stops now.
pub fn to_stop(b2: &saman::Blocking, root: &Path, free: u64, stop: u64) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = eitri::fs::read_dir(b2, root.join("jobs"))
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| eitri::fs::is_dir(b2, p))
        .collect();
    dirs.sort();
    let mut jobs = vec![];
    for d in dirs {
        if let Some(own) = growth(b2, &d) {
            let attempt = d.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            let by = own + crate::sync::results::written(b2, root, attempt);
            let low = low(b2, &d);
            jobs.push((d, hold::Grown { by, low }));
        }
    }
    let grown: Vec<hold::Grown> = jobs.iter().map(|(_, g)| *g).collect();
    let at = hold::to_stop(free, stop, &grown)?;
    Some(jobs.swap_remove(at).0)
}

/// The free bytes of the runner folder's filesystem and its stop floor `S` ([`stop_floor`]), as PROBE reads them (a test
/// build's facts file included).
fn free_and_floor(b: &saman::Blocking, probe: &Probe) -> io::Result<(u64, u64)> {
    const GB: u64 = 1_000_000_000;
    let d = probe.disk_seen(b)?;
    let floor = stop_floor(b, &probe.folder, d.size_gb.saturating_mul(GB));
    Ok((d.free_gb.saturating_mul(GB), floor))
}

/// The stop floor `S` of the runner folder ROOT on a disk of TOTAL bytes: the register's policy (the hub's), else the
/// built-in one for that disk.
pub fn stop_floor(b: &saman::Blocking, root: &Path, total: u64) -> u64 {
    let profile = forseti::MachineRole::Dedicated;
    match crate::sync::register::Register::open(b, root) {
        Ok(reg) => reg.policy_or_builtin(total, profile).stop_floor,
        Err(_) => {
            forseti::disk::policy::resolve(total, profile, &Default::default(), Default::default())
                .0
                .stop_floor
        }
    }
}

/// One reading: when DIR's job is the one to stop ([`to_stop`]), it is stopped (its reason first, then its container). The
/// line for its log when it stopped DIR's job.
pub fn check(
    b: &saman::Blocking,
    probe: &Probe,
    root: &Path,
    dir: &Path,
    container: Option<&str>,
) -> Option<String> {
    if eitri::fs::present(b, dir.join(KILL_REASON)) {
        return None;
    }
    // over its own cap the job is stopped whatever the disk's free space; below the floor, the one that grew most
    let (reason, line) = if over_cap(b, dir) {
        (
            format!("infra: {}: over the job's disk_gib", infra::DISK),
            "this job wrote more than its disk_gib: stopped (infra: disk)".to_string(),
        )
    } else {
        let (free, floor) = free_and_floor(b, probe).ok()?;
        if free >= floor {
            return None;
        }
        let most = to_stop(b, root, free, floor)?;
        if eitri::fs::canonicalize(b, &most).ok() != eitri::fs::canonicalize(b, dir).ok() {
            return None;
        }
        let attempt = dir.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let wrote = growth(b, dir).unwrap_or(0) + crate::sync::results::written(b, root, attempt);
        let full = hold::Full {
            free_mib: free >> 20,
            stop_mib: hold::floor_of(floor, low(b, dir)) >> 20,
            wrote_mib: wrote.div_ceil(1 << 20),
        };
        let text = serde_json::json!(full).to_string();
        if let Err(e) = eitri::replace_file(b, &dir.join(DISK_FULL), text.as_bytes()) {
            tracing::warn!(error = %e, "the disk watch could not record what it read");
        }
        let gb = |n: u64| n as f64 / 1e9;
        let under = match low(b, dir) {
            true => "half of the stop floor, and no build is left to stop",
            false => "the stop floor",
        };
        (
            format!("infra: {}", infra::DISK),
            format!(
                "the disk has {:.1} GB free, under {under} ({:.1} GB): this job wrote most and is stopped (infra: disk)",
                gb(free),
                gb(floor)
            ),
        )
    };
    // the job is going down either way: a reason or a kill that did not take is only worth a line
    if let Err(e) = jobexec::kill_reason(b, dir, &reason) {
        tracing::warn!(error = %e, "the disk watch could not record its reason");
    }
    if let Some(name) = container
        && let Err(e) = jord::linux::run::limited(
            b,
            Path::new("podman"),
            &["kill", name],
            &[],
            jord::linux::run::SYSTEMCTL_LIMIT,
        )
    {
        tracing::warn!(error = %e, "the disk watch could not kill the container");
    }
    Some(line)
}

#[cfg(target_os = "linux")]
/// Starts the watch of the job in DIR under the runner folder ROOT: its start size recorded now, a reading every
/// [`EVERY`].
pub fn watch(b2: &saman::Blocking, root: PathBuf, dir: PathBuf, container: Option<String>) {
    if let Err(e) = eitri::replace_file(
        b2,
        std::path::Path::new(&dir.join(DISK_START)),
        AsRef::<[u8]>::as_ref(&size(b2, &dir).to_string()),
    ) {
        tracing::warn!(error = %e, "the disk watch could not record its start size");
    }
    let watch = saman::spawn_thread("sleipnir-disk-watch", move |b| {
        let Ok(probe) = Probe::system(b, "", "drgnx-runner", &root) else {
            return;
        };
        loop {
            stund::sleep_blocking(EVERY);
            if let Some(line) = check(b, &probe, &root, &dir, container.as_deref()) {
                crate::helper::say(b, &dir, &line);
            }
        }
    });
    if let Err(e) = watch {
        tracing::warn!(error = %e, "the disk watch did not start");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [D] The attempt that grew most since its start is the one picked; ended attempts and ones without a start
    /// record don't count.
    #[test]
    fn the_job_that_grew_most_is_picked() {
        saman::entry(|b2| {
            let t = tempfile::tempdir().unwrap();
            let jobs = t.path().join("jobs");
            let mk = |n: &str, start: Option<u64>, add: usize| {
                let d = jobs.join(n);
                eitri::fs::create_dir_all(b2, d.join("target")).unwrap();
                eitri::replace_file(
                    b2,
                    std::path::Path::new(&d.join("target/out")),
                    AsRef::<[u8]>::as_ref(&vec![1u8; add]),
                )
                .unwrap();
                if let Some(s) = start {
                    eitri::replace_file(
                        b2,
                        std::path::Path::new(&d.join(DISK_START)),
                        AsRef::<[u8]>::as_ref(&s.to_string()),
                    )
                    .unwrap();
                }
                d
            };
            let a = mk("a1.1", Some(0), 1000);
            let b = mk("b2.1", Some(0), 5000);
            mk("c3.1", None, 90_000);
            let ended = mk("d4.1", Some(0), 80_000);
            eitri::replace_file(
                b2,
                std::path::Path::new(&ended.join(RESULT)),
                "{}".as_bytes(),
            )
            .unwrap();
            // b's start record counts against it; the record itself is in its size
            assert_eq!(growth(b2, &a), Some(1000 + 1));
            assert_eq!(to_stop(b2, t.path(), 0, 9), Some(b.clone()));
            eitri::replace_file(
                b2,
                std::path::Path::new(&b.join(DISK_START)),
                "4000".as_bytes(),
            )
            .unwrap();
            assert_eq!(to_stop(b2, t.path(), 0, 9), Some(b));
            eitri::replace_file(
                b2,
                std::path::Path::new(&jobs.join("b2.1").join(DISK_START)),
                "4999".as_bytes(),
            )
            .unwrap();
            assert_eq!(to_stop(b2, t.path(), 0, 9), Some(a));
        })
        .unwrap();
    }

    /// [D] (a stage's own tree layer is under its attempt folder) an attempt grown past its `disk_gib` is over its cap;
    /// one under it, or with no cap, is not
    #[test]
    fn an_attempt_past_its_disk_gib_is_over_its_cap() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let d = t.path().join("a1.1");
            eitri::fs::create_dir_all(b, d.join("tree.upper")).unwrap();
            eitri::replace_file(b, std::path::Path::new(&d.join(DISK_START)), "0".as_bytes())
                .unwrap();
            eitri::replace_file(
                b,
                std::path::Path::new(&d.join("tree.upper/big")),
                AsRef::<[u8]>::as_ref(&vec![1u8; 4096]),
            )
            .unwrap();
            assert!(!over_cap(b, &d), "no cap");
            eitri::replace_file(
                b,
                std::path::Path::new(&d.join(jord::linux::overlay::DISK_CAP)),
                "100000".as_bytes(),
            )
            .unwrap();
            assert!(!over_cap(b, &d), "under its cap");
            eitri::replace_file(
                b,
                std::path::Path::new(&d.join(jord::linux::overlay::DISK_CAP)),
                "1000".as_bytes(),
            )
            .unwrap();
            assert!(over_cap(b, &d), "past its cap");
        })
        .unwrap();
    }

    /// [D] tmpfs root (runner disk spec §5.2): the watch's stop floor is the policy's `S`: the hub's when the register
    /// holds one, else the built-in one for the disk (2 % of a 500 GB disk: 10 GB)
    #[test]
    fn the_stop_watch_reads_s_from_the_policy() {
        saman::entry(|b| {
            const GB: u64 = 1_000_000_000;
            let t = tempfile::tempdir().unwrap();
            let builtin = |total| {
                forseti::disk::policy::resolve(
                    total,
                    forseti::MachineRole::Dedicated,
                    &Default::default(),
                    Default::default(),
                )
                .0
            };
            assert_eq!(stop_floor(b, t.path(), 500 * GB), 10 * GB);
            assert_eq!(
                stop_floor(b, t.path(), 500 * GB),
                builtin(500 * GB).stop_floor
            );
            let mut reg = crate::sync::register::Register::open(b, t.path()).unwrap();
            let hubs = forseti::disk::policy::DiskPolicy {
                stop_floor: 33 * GB,
                ..builtin(500 * GB)
            };
            reg.set_policy(b, &hubs).unwrap();
            assert_eq!(stop_floor(b, t.path(), 500 * GB), 33 * GB);
        })
        .unwrap();
    }

    /// [D] §4.8: below the stop floor (20 GB free; the runner folder's facts file sets the disk) the job that grew most
    /// is stopped with `infra: disk`, the others are not; at 21 GB free nothing is stopped.
    #[test]
    fn below_the_stop_floor_the_job_that_grew_most_is_stopped_as_infra_disk() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            let probe = Probe {
                name: "runner".into(),
                proc_root: root.join("proc"),
                sys_root: root.join("sys"),
                manager: root.join("manager"),
                runtime_dir: root.join("run"),
                folder: root.to_path_buf(),
                slice_root: "t".into(),
            };
            let mk = |n: &str, add: usize| {
                let d = root.join("jobs").join(n);
                eitri::fs::create_dir_all(b, &d).unwrap();
                eitri::replace_file(b, std::path::Path::new(&d.join(DISK_START)), "0".as_bytes())
                    .unwrap();
                eitri::replace_file(
                    b,
                    std::path::Path::new(&d.join("out")),
                    AsRef::<[u8]>::as_ref(&vec![1u8; add]),
                )
                .unwrap();
                d
            };
            let small = mk("a1.1", 10);
            let big = mk("b2.1", 9000);
            let free = |gb: u64| {
                eitri::replace_file(
                    b,
                    std::path::Path::new(&root.join(jord::linux::probe::TEST_MACHINE)),
                    format!(r#"{{"disk_free_gb": {gb}, "disk_total_gb": 1000}}"#).as_bytes(),
                )
                .unwrap()
            };
            free(21);
            assert_eq!(check(b, &probe, root, &big, None), None, "above the floor");
            assert!(!eitri::fs::present(b, big.join(KILL_REASON)));
            free(19);
            assert_eq!(
                check(b, &probe, root, &small, None),
                None,
                "not the one that grew most"
            );
            assert!(check(b, &probe, root, &big, None).is_some());
            let reason = eitri::read_string(
                b,
                std::path::Path::new(&big.join(KILL_REASON)),
                eitri::SMALL_FILE,
            )
            .unwrap();
            assert_eq!(reason.trim(), format!("infra: {}", infra::DISK));
            assert!(!eitri::fs::present(b, small.join(KILL_REASON)));
        })
        .unwrap();
    }

    /// [D] A build and the tests over a result, with the free space between half of the floor (20 GB) and the floor: the
    /// build is stopped, by what it wrote in its part, and the tests go on to their end. Under half they are stopped too,
    /// and the line says so.
    #[test]
    fn between_half_the_floor_and_the_floor_only_a_build_is_stopped() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = t.path();
            let probe = Probe {
                name: "runner".into(),
                proc_root: root.join("proc"),
                sys_root: root.join("sys"),
                manager: root.join("manager"),
                runtime_dir: root.join("run"),
                folder: root.to_path_buf(),
                slice_root: "t".into(),
            };
            let put = |at: PathBuf, text: &[u8]| {
                eitri::fs::create_dir_all(b, at.parent().unwrap()).unwrap();
                eitri::replace_file(b, &at, text).unwrap();
            };
            let mk = |n: &str, from: Option<&str>, wrote: usize| {
                let d = root.join("jobs").join(n);
                put(d.join(DISK_START), b"0");
                let mut spec = crate::serve::tests_spec();
                spec.derived.start_from = from.map(|job| forseti::StartFrom {
                    job: job.into(),
                    key: "k".into(),
                    may_build: false,
                    fresh_only: None,
                });
                let meta = serde_json::json!({ "spec": spec }).to_string();
                put(d.join(jobexec::META), meta.as_bytes());
                put(
                    root.join(format!("parts/{n}.target/files/out")),
                    &vec![1u8; wrote],
                );
                d
            };
            let build = mk("b1.1", None, 500);
            let other = mk("b2.1", None, 100);
            let tests = mk("t1.1", Some("b0"), 9000);
            let free = |gb: u64| {
                put(
                    root.join(jord::linux::probe::TEST_MACHINE),
                    format!(r#"{{"disk_free_gb": {gb}, "disk_total_gb": 1000}}"#).as_bytes(),
                )
            };
            let looks = |dir: &Path| check(b, &probe, root, dir, None);
            free(15);
            assert_eq!(looks(&tests), None);
            assert_eq!(looks(&other), None, "the other build wrote more");
            assert!(looks(&build).is_some());
            let full = eitri::fs::read(b, build.join(DISK_FULL)).unwrap();
            let full: hold::Full = serde_json::from_slice(&full).unwrap();
            assert_eq!(full.free_mib, 15_000_000_000 >> 20);
            assert_eq!(full.stop_mib, 20_000_000_000 >> 20);
            assert!(full.wrote_mib >= 1, "{full:?}");
            for d in [&build, &other] {
                put(d.join(RESULT), b"{}");
            }
            assert_eq!(looks(&tests), None, "it goes on, though it wrote most");
            free(9);
            let line = looks(&tests).expect("under half");
            assert!(
                line.contains("9.0 GB free, under half of the stop floor"),
                "{line}"
            );
        })
        .unwrap();
    }
}

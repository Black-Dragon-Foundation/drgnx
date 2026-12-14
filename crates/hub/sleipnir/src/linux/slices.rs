//! The slice tree under the user's systemd: `<root>.slice` holds all our work (one knob caps it), `<root>-work.slice`
//! the jobs, and each job its own `<root>-work-<id>.slice` with its job-exec service and its containers side by side.
//!
//! ```text
//! <root>.slice                 MemoryHigh / MemoryMax (the cap); workstation: CPUWeight=20 IOWeight=20
//!   <root>-work.slice          AllowedCPUs
//!     <root>-work-<id>.slice   one job: accounting, stop, kill
//!       <unit>.service         job-exec (OOM score 900), with the podman client and conmon
//!       libpod-<ctr>.scope     its containers (OOM score 1000, memory.oom.group=1), by --cgroup-parent
//! ```
//!
//! Properties change only through `set-property --runtime`, so nothing outlives a reboot. A user manager started
//! before cpuset was delegated accepts `AllowedCPUs` and never writes `cpuset.cpus`; for such a host
//! ([`super::probe::Probe::cpuset_by_systemd`] false) [`set_cpus`] writes the delegated files itself.

use super::run;
use forseti::Profile;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// A slice root, a job id: plain words, so the slice names nest as systemd reads them.
fn plain(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Makes `<root>.slice` and `<root>-work.slice` (starting the child starts its parent), with the workstation's weights
/// on the root so the person at the machine comes first on CPU and IO.
pub fn ensure_tree(b: &saman::Blocking, root: &str, profile: Profile) -> villa::Result<()> {
    if !plain(root) {
        return Err(villa::Error::invalid(format!(
            "the slice root {root:?} is not a plain name"
        )));
    }
    run::systemctl_ok(b, &["start", &format!("{root}-work.slice")])?;
    // the kernel counts a child's `memory.low` only up to its parent's: the parents protect whatever their jobs reserve
    for parent in [format!("{root}.slice"), format!("{root}-work.slice")] {
        set(b, &parent, &[("MemoryLow", "infinity".into())])?;
    }
    if profile == Profile::Workstation {
        set(
            b,
            &format!("{root}.slice"),
            &[("CPUWeight", "20".into()), ("IOWeight", "20".into())],
        )?;
    }
    Ok(())
}

/// Sets PROPS on UNIT for this boot only (`set-property --runtime`).
pub fn set(b: &saman::Blocking, unit: &str, props: &[(&str, String)]) -> villa::Result<()> {
    let mut args = vec![
        "set-property".to_string(),
        "--runtime".into(),
        unit.to_string(),
    ];
    args.extend(props.iter().map(|(k, v)| format!("{k}={v}")));
    run::systemctl_ok(b, &args).map(|_| ())
}

/// The slice of job ID under ROOT: `<root>-work-<id>.slice`.
pub fn job_slice(root: &str, id: &str) -> villa::Result<String> {
    if !plain(root) || id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(villa::Error::invalid(format!(
            "a job slice needs a plain root and an id of letters and digits: {root:?} {id:?}"
        )));
    }
    Ok(format!("{root}-work-{id}.slice"))
}

/// Stops SLICE and everything in it (its services and its containers' scopes), without waiting.
pub fn stop(b: &saman::Blocking, slice: &str) -> villa::Result<()> {
    run::systemctl_ok(b, &["stop", "--no-block", slice]).map(|_| ())
}

/// A job slice's memory properties from its grant (design §3 #3): `MemoryMax` kills at CAP (MiB); `MemoryHigh` is off.
/// A job never sits throttled below its cap (proof run 10j2: the slice stood at its `MemoryHigh`, a fifth over the
/// reservation, with anon memory only and no swap, so the kernel throttled it for good: it never reached `memory.max`, never
/// ended, and its pressure stopped the whole runner). A job that needs more than its cap gets the kernel's own end, which
/// the job's verdict reads as `oom` (a larger requeue); one that uses more than it reserved is the ladder's to weigh.
/// `MemoryLow` is the job's reservation (RESERVE_MIB): the kernel takes memory from other programs' cgroups, and from
/// our jobs' above their reservations, before it takes any from a job within its reservation.
pub fn job_props(cap_mib: u64, reserve_mib: u64) -> [(&'static str, String); 3] {
    [
        ("MemoryHigh", "infinity".to_string()),
        ("MemoryMax", format!("{cap_mib}M")),
        ("MemoryLow", format!("{reserve_mib}M")),
    ]
}

/// Sets `memory.oom.group` to 1 on SLICE (under the user manager's cgroup MANAGER): when the kernel's OOM killer acts in
/// the job's slice, it ends the whole job, the unit's processes and its containers, never one process of it, and the job
/// ends `oom` with its reason. The container scopes set it on their own; a host-exec unit does not.
pub fn oom_group(b: &saman::Blocking, manager: &Path, slice: &str) -> villa::Result<()> {
    let file = manager
        .join(super::probe::slice_path(slice))
        .join("memory.oom.group");
    eitri::write_in_place(b, Path::new(&file), b"1\n")
        .map_err(|e| villa::Error::io(format!("{}: {e}", file.display())))
}

/// Starts SLICE (its cgroup exists from then on) and sets its OOM group ([`oom_group`]).
pub fn start_whole_kill(b: &saman::Blocking, manager: &Path, slice: &str) -> villa::Result<()> {
    run::systemctl_ok(b, &["start", slice])?;
    oom_group(b, manager, slice)
}

/// A job's SLICE once the job ended: stopped, and the properties [`set`] gave it dropped (`revert` removes the
/// runtime drop-ins, which would otherwise pile up until the next boot, one per job).
pub fn forget(b: &saman::Blocking, slice: &str) -> villa::Result<()> {
    stop(b, slice)?;
    revert(b, slice)
}

/// Drops the properties [`set`] gave SLICE (its runtime drop-ins).
pub fn revert(b: &saman::Blocking, slice: &str) -> villa::Result<()> {
    run::systemctl_ok(b, &["revert", slice]).map(|_| ())
}

/// Pins SLICE (under the user manager's cgroup MANAGER) to CPUS (a kernel CPU list; empty: every CPU again). Every
/// running and new container under it follows at once. BY_SYSTEMD says whether systemd applies `AllowedCPUs` here;
/// when it does not, the property is still set (it takes over after a re-exec) and the delegated files are written
/// directly: `+cpuset` into each ancestor's `cgroup.subtree_control` from the manager down, then the slice's
/// `cpuset.cpus`. systemd keeps a direct write when it realizes the tree again.
pub fn set_cpus(
    b: &saman::Blocking,
    manager: &Path,
    slice: &str,
    cpus: &str,
    by_systemd: bool,
) -> villa::Result<()> {
    set(b, slice, &[("AllowedCPUs", cpus.to_string())])?;
    if by_systemd {
        return Ok(());
    }
    direct_cpus(b, manager, slice, cpus)
}

/// The direct write of [`set_cpus`].
pub fn direct_cpus(
    b: &saman::Blocking,
    manager: &Path,
    slice: &str,
    cpus: &str,
) -> villa::Result<()> {
    let path = super::probe::slice_path(slice);
    let mut dir = manager.to_path_buf();
    for part in path.components() {
        let control = dir.join("cgroup.subtree_control");
        let has = eitri::read_string(b, std::path::Path::new(&control), eitri::SMALL_FILE)
            .map_err(|e| villa::Error::io(format!("{}: {e}", control.display())))?;
        if !has.split_whitespace().any(|c| c == "cpuset") {
            eitri::write_in_place(b, std::path::Path::new(&control), "+cpuset".as_bytes())
                .map_err(|e| {
                    villa::Error::io(format!("enabling cpuset in {}: {e}", control.display()))
                })?;
        }
        dir.push(part);
    }
    let file = dir.join("cpuset.cpus");
    eitri::write_in_place(
        b,
        std::path::Path::new(&file),
        format!("{cpus}\n").as_bytes(),
    )
    .map_err(|e| villa::Error::io(format!("{}: {e}", file.display())))
}

/// The timing slice under ROOT, `<root>-timing.slice`, for ISLAND (a kernel CPU list: the runner profile's `island`).
/// A timing job's own slice is `<root>-timing-<id>.slice` ([`timing_job_slice`]), so it runs on the island while the
/// work slice runs on the rest (design §5.6).
pub fn timing_slice(root: &str, island: &str) -> villa::Result<String> {
    if !plain(root) {
        return Err(villa::Error::invalid(format!(
            "the slice root {root:?} is not a plain name"
        )));
    }
    cpus_of(island)?;
    Ok(format!("{root}-timing.slice"))
}

/// The slice of timing job ID under ROOT: `<root>-timing-<id>.slice`.
pub fn timing_job_slice(root: &str, id: &str) -> villa::Result<String> {
    job_slice(root, id).map(|_| format!("{root}-timing-{id}.slice"))
}

/// CPUS as a kernel CPU list, ranges joined (`6-11,18-23`).
pub fn cpu_list(cpus: &[u32]) -> String {
    let mut sorted = cpus.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut parts: Vec<String> = vec![];
    let mut i = 0;
    while i < sorted.len() {
        let mut j = i;
        while j + 1 < sorted.len() && sorted[j + 1] == sorted[j] + 1 {
            j += 1;
        }
        parts.push(if i == j {
            sorted[i].to_string()
        } else {
            format!("{}-{}", sorted[i], sorted[j])
        });
        i = j + 1;
    }
    parts.join(",")
}

/// The CPUs of LIST (a kernel CPU list), or why it is none.
fn cpus_of(list: &str) -> villa::Result<Vec<u32>> {
    super::probe::parse_cpu_list(list)
        .ok()
        .filter(|c| !c.is_empty())
        .ok_or_else(|| {
            villa::Error::invalid(format!("{list:?} is not a CPU list (such as 0-5,12-17)"))
        })
}

/// What the timing slice became: an isolated partition (no scheduler balancing across it), a root partition, or a
/// plain member that only has `AllowedCPUs` (a user manager's delegated subtree has no partition root above it: the
/// expected case, design §0.3 R4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Partition {
    Isolated,
    Root,
    Member,
}

/// Makes SLICE (under the user manager's cgroup MANAGER) an isolated partition, else a root one, else leaves it a
/// member; a fallback is said once per runner (SAID).
pub fn set_partition(
    b: &saman::Blocking,
    manager: &Path,
    slice: &str,
    said: &AtomicBool,
) -> Partition {
    let file = manager
        .join(super::probe::slice_path(slice))
        .join("cpuset.cpus.partition");
    // the kernel takes a write it can't honour and reads back "<mode> invalid (why)"
    let takes = |mode: &str| {
        eitri::write_in_place(b, std::path::Path::new(&file), AsRef::<[u8]>::as_ref(&mode)).is_ok()
            && eitri::read_string(b, std::path::Path::new(&file), eitri::SMALL_FILE)
                .is_ok_and(|s| s.trim_start().starts_with(mode) && !s.contains("invalid"))
    };
    let p = if takes("isolated") {
        Partition::Isolated
    } else if takes("root") {
        Partition::Root
    } else {
        // a kernel that took neither mode may refuse this too; the slice is a member either way
        drop(eitri::write_in_place(
            b,
            std::path::Path::new(&file),
            "member".as_bytes(),
        ));
        Partition::Member
    };
    if p != Partition::Isolated && !said.swap(true, Ordering::Relaxed) {
        annall::eline!(
            "sleipnir: the timing slice {slice} is a {} partition, not isolated: the island has its CPUs, and the 
             scheduler may still balance across it",
            if p == Partition::Root { "root" } else { "plain member (AllowedCPUs only)" }
        );
    }
    p
}

/// Whether ISLAND (a CPU list) is whole L3 groups as CPU_DIR (`/sys/devices/system/cpu`) reads them: every CPU of an
/// L3 group it touches is in it, so the island never shares a cache with the work.
pub fn island_whole_l3(b: &saman::Blocking, cpu_dir: &Path, island: &str) -> villa::Result<()> {
    let want = cpus_of(island)?;
    for cpu in &want {
        let file = cpu_dir.join(format!("cpu{cpu}/cache/index3/shared_cpu_list"));
        let text =
            eitri::read_string(b, std::path::Path::new(&file), eitri::SMALL_FILE).map_err(|e| {
                villa::Error::io(format!(
                    "the island's CPU {cpu}: its L3 group ({}): {e}",
                    file.display()
                ))
            })?;
        let group = cpus_of(text.trim())?;
        if let Some(out) = group.iter().find(|c| !want.contains(c)) {
            return Err(villa::Error::invalid(format!(
                "the island {island} splits the L3 group {} (CPU {out} is outside it): an island is whole L3 groups",
                text.trim()
            )));
        }
    }
    Ok(())
}

/// The island on or off: on (ISLAND, REST), the timing slice gets the island's CPUs (and its partition, said once
/// through SAID) and the work slice the rest, so every running work job moves at once; off, the work slice gets
/// every CPU again. BY_SYSTEMD as [`set_cpus`].
pub fn island_on(
    b: &saman::Blocking,
    manager: &Path,
    root: &str,
    on: Option<(&str, &str)>,
    by_systemd: bool,
    said: &AtomicBool,
) -> villa::Result<Option<Partition>> {
    let work = format!("{root}-work.slice");
    let Some((island, rest)) = on else {
        return set_cpus(b, manager, &work, "", by_systemd).map(|()| None);
    };
    let timing = timing_slice(root, island)?;
    run::systemctl_ok(b, &["start", &timing])?;
    // work first, so the island is free before the timing job starts on it
    set_cpus(b, manager, &work, rest, by_systemd)?;
    set_cpus(b, manager, &timing, island, by_systemd)?;
    Ok(Some(set_partition(b, manager, &timing, said)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [D] pure (design §3 #3; proof run 10j2: a job stood throttled at `MemoryHigh` for good, with anon memory only) A
    /// runner job's slice is killed at its cap and never throttled below it: `MemoryHigh` is off, whatever the job reserved.
    #[test]
    fn a_job_slice_has_max_at_cap_and_no_high_below_it() {
        assert_eq!(
            job_props(6144, 4096),
            [
                ("MemoryHigh", "infinity".to_string()),
                ("MemoryMax", "6144M".to_string()),
                ("MemoryLow", "4096M".to_string())
            ]
        );
    }

    /// [D] The job slice's OOM group is written to its own cgroup file, on a fixture tree.
    #[test]
    fn a_job_slice_ends_whole_when_the_kernels_oom_acts() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let m = d.path();
            let work = m.join("t.slice/t-work.slice");
            eitri::fs::create_dir_all(b, &work).unwrap();
            let file = work.join("memory.oom.group");
            // a cgroup's control files are there from the start: the write only changes one in place
            eitri::replace_file(b, std::path::Path::new(&file), "0\n".as_bytes()).unwrap();
            oom_group(b, m, "t-work.slice").unwrap();
            assert_eq!(
                eitri::read_string(b, std::path::Path::new(&file), eitri::SMALL_FILE).unwrap(),
                "1\n"
            );
        })
        .unwrap();
    }

    /// [D] pure (design §5.6, a fixture sysfs of a 7900X: CCD0 is CPUs 0-5 and 12-17): an island is whole L3 groups,
    /// else `runner check` refuses it and names the group it splits
    #[test]
    fn an_island_that_splits_an_l3_is_refused() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            for cpu in 0..24u32 {
                let l3 = if cpu % 12 < 6 {
                    "0-5,12-17"
                } else {
                    "6-11,18-23"
                };
                let dir = d.path().join(format!("cpu{cpu}/cache/index3"));
                eitri::fs::create_dir_all(b, &dir).unwrap();
                eitri::replace_file(
                    b,
                    std::path::Path::new(&dir.join("shared_cpu_list")),
                    format!("{l3}\n").as_bytes(),
                )
                .unwrap();
            }
            island_whole_l3(b, d.path(), "0-5,12-17").unwrap();
            island_whole_l3(b, d.path(), "6-11,18-23").unwrap();
            let e = island_whole_l3(b, d.path(), "0-5").unwrap_err();
            assert!(e.message().contains("0-5,12-17"), "{e}");
            assert!(island_whole_l3(b, d.path(), "0-6,12-17").is_err());
            assert!(island_whole_l3(b, d.path(), "0-5,12-x").is_err());
            assert!(
                island_whole_l3(b, d.path(), "30").is_err(),
                "a CPU the machine hasn't"
            );
            assert_eq!(
                timing_slice("drgnx-runner", "0-5,12-17").unwrap(),
                "drgnx-runner-timing.slice"
            );
            assert!(timing_slice("drgnx-runner", "0-5;rm").is_err());
            assert_eq!(
                timing_job_slice("drgnx-runner", "a3f").unwrap(),
                "drgnx-runner-timing-a3f.slice"
            );
            assert_eq!(
                cpu_list(&[6, 7, 8, 9, 10, 11, 18, 19, 20, 21, 22, 23]),
                "6-11,18-23"
            );
            assert_eq!(cpu_list(&[0, 2, 3]), "0,2-3");
        })
        .unwrap();
    }

    /// [D] pure (design §0.3 R4, a fixture cgroup tree): the timing slice becomes an isolated partition where the
    /// kernel takes it; where it takes neither isolated nor root (here: the file can't be written), it stays a member
    /// with `AllowedCPUs` only, and the runner says so once
    #[test]
    fn partition_falls_back_and_says_once() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let said = AtomicBool::new(false);
            let at = |s: &str| d.path().join(super::super::probe::slice_path(s));
            eitri::fs::create_dir_all(b, at("t-timing.slice")).unwrap();
            eitri::replace_file(
                b,
                std::path::Path::new(&at("t-timing.slice").join("cpuset.cpus.partition")),
                "member\n".as_bytes(),
            )
            .unwrap();
            assert_eq!(
                set_partition(b, d.path(), "t-timing.slice", &said),
                Partition::Isolated
            );
            assert!(!said.load(Ordering::Relaxed));
            // a directory where the file is: no write takes
            eitri::fs::create_dir_all(b, at("u-timing.slice").join("cpuset.cpus.partition"))
                .unwrap();
            assert_eq!(
                set_partition(b, d.path(), "u-timing.slice", &said),
                Partition::Member
            );
            assert!(said.load(Ordering::Relaxed), "said");
            assert_eq!(
                set_partition(b, d.path(), "u-timing.slice", &said),
                Partition::Member
            );
        })
        .unwrap();
    }

    /// [D] The direct write enables cpuset down to the slice's parent and writes its cpus, on a fixture tree.
    #[test]
    fn the_direct_cpuset_write_enables_the_path() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let m = d.path();
            let work = m.join("t.slice/t-work.slice");
            eitri::fs::create_dir_all(b, &work).unwrap();
            eitri::replace_file(
                b,
                std::path::Path::new(&m.join("cgroup.subtree_control")),
                "cpuset cpu io memory pids\n".as_bytes(),
            )
            .unwrap();
            eitri::replace_file(
                b,
                std::path::Path::new(&m.join("t.slice/cgroup.subtree_control")),
                "cpu memory pids\n".as_bytes(),
            )
            .unwrap();
            // a cgroup's control files are there from the start: the write only changes one in place
            eitri::replace_file(
                b,
                std::path::Path::new(&work.join("cpuset.cpus")),
                "".as_bytes(),
            )
            .unwrap();
            direct_cpus(b, m, "t-work.slice", "2-3").unwrap();
            // a real cgroup file takes "+cpuset" as an edit; the fixture file just holds what was written
            assert_eq!(
                eitri::read_string(
                    b,
                    std::path::Path::new(&m.join("t.slice/cgroup.subtree_control")),
                    eitri::SMALL_FILE
                )
                .unwrap(),
                "+cpuset"
            );
            assert_eq!(
                eitri::read_string(
                    b,
                    std::path::Path::new(&m.join("cgroup.subtree_control")),
                    eitri::SMALL_FILE
                )
                .unwrap(),
                "cpuset cpu io memory pids\n"
            );
            assert_eq!(
                eitri::read_string(
                    b,
                    std::path::Path::new(&work.join("cpuset.cpus")),
                    eitri::SMALL_FILE
                )
                .unwrap(),
                "2-3\n"
            );
            assert_eq!(
                job_slice("drgnx-runner", "a3f").unwrap(),
                "drgnx-runner-work-a3f.slice"
            );
            for (r, i) in [
                ("", "a"),
                ("x", "a-b"),
                ("-x", "a"),
                ("x y", "a"),
                ("x", ""),
            ] {
                assert!(job_slice(r, i).is_err(), "{r:?} {i:?}");
            }
        })
        .unwrap();
    }
}

//! What a job needs, read from its cgroup's files.
//!
//! test-pattern: [D] a fixture cgroup folder in a temp dir, read by `CgroupStat::read`.

use super::super::CgroupStat;

const MIB: u64 = 1024 * 1024;

/// [D] (audit F12) The kernel gives back the reclaimable part of its slab under pressure, so a job does not need it:
/// `need = anon + shmem + (kernel − slab_reclaimable)`, and the page cache (`file`) is never in it.
#[test]
fn slab_reclaimable_is_not_need() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        for (f, text) in [
            ("memory.current", format!("{}\n", 9_000 * MIB)),
            (
                "memory.stat",
                format!(
                    "anon {}\nfile {}\nshmem {}\nkernel {}\nslab_reclaimable {}\n",
                    100 * MIB,
                    9_000 * MIB,
                    10 * MIB,
                    50 * MIB,
                    40 * MIB
                ),
            ),
            (
                "memory.events",
                "low 0\nhigh 0\nmax 0\noom 3\noom_kill 2\n".into(),
            ),
        ] {
            eitri::fs::write(b, d.path().join(f), text).unwrap();
        }
        let s = CgroupStat::read(b, d.path()).unwrap();
        assert_eq!(s.need_mib(), 120, "{s:?}");
        assert_eq!((s.oom, s.oom_kill), (3, 2), "the two counters stay apart");
    })
    .unwrap();
}

/// [D] (5.2.1) A job that a pause pushed to swap still needs that memory: the peak its history row learns counts it, and
/// the need that stands in the way of others now does not.
#[test]
fn the_learned_need_counts_what_is_in_swap() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        fixture_slice(b, d.path(), 3000);
        let swap = format!("{}\n", 2000 * MIB);
        eitri::fs::write(b, d.path().join("memory.swap.current"), swap).unwrap();
        let s = CgroupStat::read(b, d.path()).unwrap();
        assert_eq!(s.need_mib(), 3000);
        assert_eq!(s.need_with_swap_bytes(), 5000 * MIB);
    })
    .unwrap();
}

fn fixture_slice(b: &saman::Blocking, dir: &std::path::Path, anon_mib: u64) {
    eitri::fs::create_dir_all(b, dir).unwrap();
    for (f, text) in [
        ("memory.current", format!("{}\n", anon_mib * MIB)),
        (
            "memory.stat",
            format!(
                "anon {}\nfile 0\nshmem 0\nkernel 0\nslab_reclaimable 0\n",
                anon_mib * MIB
            ),
        ),
        (
            "memory.events",
            "low 0\nhigh 0\nmax 0\noom 0\noom_kill 0\n".into(),
        ),
    ] {
        eitri::fs::write(b, dir.join(f), text).unwrap();
    }
}

/// [D] The user's session needs what `app.slice` and `session.slice` need, added: a browser in one and a shell in the other.
#[test]
fn user_session_need_sums_app_and_session() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        fixture_slice(b, &d.path().join("app.slice"), 3000);
        fixture_slice(b, &d.path().join("session.slice"), 500);
        let p = super::super::Probe {
            name: "t".into(),
            proc_root: d.path().join("proc"),
            sys_root: d.path().join("sys"),
            manager: d.path().to_path_buf(),
            runtime_dir: d.path().join("run"),
            folder: d.path().join("folder"),
            slice_root: "drgnx-runner".into(),
        };
        assert_eq!(p.user_session_need_mib(b), 3500);
        // a slice that is not there needs nothing
        eitri::fs::remove_dir_all(b, d.path().join("session.slice")).unwrap();
        assert_eq!(p.user_session_need_mib(b), 3000);
    })
    .unwrap();
}

/// [D] zram and swap files show in `SwapTotal` like a partition; swap that is full or absent has no room.
#[test]
fn zram_counts_as_swap() {
    use super::super::parse_swap;
    let zram = parse_swap("MemTotal: 1 kB\nSwapTotal:    8388608 kB\nSwapFree:     8000000 kB\n");
    assert_eq!((zram.total_mib, zram.free_mib), (8192, 7812));
    for (text, what) in [
        ("SwapTotal: 4194304 kB\nSwapFree: 0 kB\n", "full"),
        ("SwapTotal: 0 kB\nSwapFree: 0 kB\n", "none"),
        ("MemTotal: 1 kB\n", "no lines"),
    ] {
        assert_eq!(parse_swap(text).free_mib, 0, "{what}");
    }
}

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

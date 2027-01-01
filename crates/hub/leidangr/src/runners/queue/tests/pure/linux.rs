//! What a job here counts, read from a cgroup tree as Linux writes one.

use super::*;

// [D] pure (a cgroup tree in a folder, as `slices.rs`'s rows): a job here counts what its slice uses (design §0.3
// R2, C1): `memory.current` 3 GiB less 0.5 GiB of page cache is 2,560 MiB, read at each tick
#[test]
fn a_local_job_counts_what_its_slice_uses() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let manager = dir.path().join("cg");
        let slice = crate::exec::unit::job_slice_name("x1");
        let at = manager.join(jord::linux::probe::slice_path(&slice));
        eitri::fs::create_dir_all(b, &at).unwrap();
        eitri::fs::write(b, at.join("memory.current"), format!("{}\n", 3u64 << 30)).unwrap();
        eitri::fs::write(
            b,
            at.join("memory.stat"),
            format!("anon 1\nfile {}\n", 512u64 << 20),
        )
        .unwrap();
        let (q, _rx) = test_queue(b, dir.path(), None, false);
        q.read_local_use(Box::new(move |b, id| {
            crate::platform::slice_used_mib(b, &manager, &crate::exec::unit::job_slice_name(id))
        }));
        q.submit_on_owner(here_job("x1", Priority::P3, 4096), 100);
        assert_eq!(q.tick(100).starts, vec!["x1".to_string()]);
        q.tick(101);
        assert_eq!(here(&q, "x1").current_mib, 2560);
    })
    .unwrap();
}

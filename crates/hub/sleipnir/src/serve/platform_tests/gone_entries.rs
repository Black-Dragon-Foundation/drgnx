//! Register entries of folders that are not there (a runner folder moved to a disk with no pool). test-pattern: [D]
//! `serve` against the fake platform.

use super::*;

/// Pool folder RELs of an output that a moved runner folder did not take along: registered with BYTES each, no folder.
fn ghost_pool(b: &saman::Blocking, d: &Path, n: usize, bytes: u64) -> Vec<String> {
    let mut reg = Register::open(b, &d.join("root")).unwrap();
    (1..=n)
        .map(|i| {
            let rel = format!("pool/p/private/gate/tc/path/{i}");
            let item = DiskItem {
                id: rel.clone(),
                kind: ItemKind::Output,
                owner: "p".into(),
                machine: String::new(),
                bytes,
                last_used: 0,
                created: 0,
                name: Some("target".into()),
                budget_bytes: None,
                shared: 0,
                family: None,
                sizing: Default::default(),
                trust: forseti::JobTrust::Private,
            };
            reg.add(b, item, Path::new(&rel)).unwrap();
            rel
        })
        .collect()
}

/// [D] (the desktop runner, 2026-12-19: the runner folder moved to a new disk with no pool) Register entries of pool
/// folders that are not there never count for the quota: a pass takes none of the real items for their bytes, and the
/// entries leave the register.
#[test]
fn a_pass_does_not_remove_real_items_for_the_bytes_of_folders_that_are_gone() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        put(b, d.path(), "artifacts/a", ItemKind::Artifact, 0);
        put(b, d.path(), "artifacts/b", ItemKind::Artifact, 1);
        let (mut s, _out, calls, _) = serve(b, d.path());
        // after the start: the pass itself must drop them
        // 4 GB that the plan may not take (pinned) over two 1 GB artifacts, quota 5 GB:
        // a plan that counts the ghost takes the older artifact
        let ghosts = ghost_pool(b, d.path(), 1, 4 * GB);
        saman::lock(&calls).quota_gb = Some(5);
        hello(b, &mut s);
        s.handle(
            b,
            Frame::Pins {
                pins: forseti::disk::Pins {
                    pinned: ghosts.iter().cloned().collect(),
                    ..Default::default()
                },
            },
        );
        assert!(s.guard_pass_now() == Next::Go);
        let root = d.path().join("root");
        assert!(eitri::fs::present(b, root.join("artifacts/a")));
        assert!(eitri::fs::present(b, root.join("artifacts/b")));
        let reg = Register::open(b, &root).unwrap();
        for g in &ghosts {
            assert!(reg.get(g).is_none(), "{g} stayed in the register");
        }
    })
    .unwrap();
}

/// [D] The runner's start reads the register against its folder: an idle runner has no free-space timer, so entries
/// of folders that are gone leave at the start, with no pass.
#[test]
fn a_start_drops_the_entries_of_folders_that_are_gone() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        put(b, d.path(), "artifacts/a", ItemKind::Artifact, 0);
        let ghosts = ghost_pool(b, d.path(), 2, 100 * GB);
        let (_s, _out, _calls, _) = serve(b, d.path());
        let reg = Register::open(b, &d.path().join("root")).unwrap();
        assert!(reg.get("artifacts/a").is_some());
        for g in &ghosts {
            assert!(reg.get(g).is_none(), "{g} stayed in the register");
        }
    })
    .unwrap();
}

/// [D] The limit counts what the disk gave: two folders of 4 GB in the count that take 3 GB on the disk stay under a quota of 5 GB,
/// and the report says both numbers. When the disk gave 7 GB, one goes.
#[test]
fn the_quota_counts_the_bytes_that_the_disk_gave() {
    for (used, left) in [(3, 2), (7, 1)] {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            put_of(b, d.path(), "artifacts/a", ItemKind::Artifact, 0, 4 * GB);
            put_of(b, d.path(), "artifacts/b", ItemKind::Artifact, 1, 4 * GB);
            let (mut s, out, calls, _) = serve(b, d.path());
            {
                let mut calls = saman::lock(&calls);
                (calls.quota_gb, calls.disk_used) = (Some(5), Some(used * GB));
            }
            hello(b, &mut s);
            let said = out.take().into_iter().find_map(|f| match f {
                Frame::Disk(r) => Some((r.ours, r.counted)),
                _ => None,
            });
            assert_eq!(said, Some((used * GB, Some(8 * GB))));
            assert!(s.guard_pass_now() == Next::Go);
            let reg = Register::open(b, &d.path().join("root")).unwrap();
            let there = ["artifacts/a", "artifacts/b"].map(|id| reg.get(id).is_some());
            assert_eq!(
                there.iter().filter(|t| **t).count(),
                left,
                "{used} GB on the disk"
            );
        })
        .unwrap();
    }
}

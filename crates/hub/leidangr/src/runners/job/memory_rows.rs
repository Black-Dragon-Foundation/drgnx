//! The jobs service's rows of the memory check (docs/develop/standards/memory-given-back.md): a large work, again and
//! again, and the memory that stays.

use super::phase::Stop;
use super::testkit::*;
use super::transition::Event;
use raun::memory::Leaves;

/// The checks of one round, and the artifacts that each uses.
const CHECKS: usize = 150;
const ARTIFACTS: usize = 300;
/// What an ended check may hold, written and not measured: its packed record and facts (3 KiB, measured 2026-12-25) and
/// its own artifact list, packed (at most 24 bytes for an entry).
const ENDED: u64 = 3 * 1024 + 24 * ARTIFACTS as u64;

/// A list that no other check of the test has: about 40 KiB as JSON.
fn own_list(check: usize) -> Vec<forseti::ArtifactUse> {
    (0..ARTIFACTS)
        .map(|i| {
            serde_json::from_value(serde_json::json!({
                "name": format!("check{check}-art{i}"), "kind": "image", "use_": "image",
                "key": format!("{i:064x}"),
            }))
            .unwrap()
        })
        .collect()
}

// many ended checks, each with an artifact list of its own
#[test]
fn many_ended_checks_give_their_memory_back() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        let owners = draugr::heap::Owners::default();
        let _lists = owners.owner("artifact lists", || Some(super::artifact_list_bytes()));
        let _records = owners.owner("job records", || Some(super::job_record_bytes()));
        let leaves = Leaves::Bytes((raun::memory::ROUNDS * CHECKS) as u64 * ENDED);
        raun::memory::given_back(b, &owners, leaves, |round| {
            for i in 0..CHECKS {
                let n = round * CHECKS + i;
                let id = format!("x{n:05}");
                let mut j = job(&id, &[]);
                j.spec.artifacts = own_list(n).into();
                s.enter(j, None, &ctx(100)).unwrap();
                let stop = Stop {
                    by: "you".into(),
                    at: 101,
                };
                s.apply(&id, Event::Stop(stop), &ctx(101)).unwrap();
            }
            s.seal();
            s.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
        });
    })
    .unwrap();
}

// the log of a check, 6 MiB, read in parts as `jobs log` does
#[test]
fn a_check_with_a_large_log_gives_its_memory_back() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let owners = draugr::heap::Owners::default();
        raun::memory::given_back(b, &owners, Leaves::Nothing, |round| {
            let path = dir.path().join(format!("log{round}"));
            let line = format!("round {round}: {}\n", "x".repeat(200));
            eitri::fs::write(b, &path, line.repeat(30_000)).unwrap();
            let lines = crate::exec::slice_of(b, &path, 0, usize::MAX);
            assert_eq!(lines.len(), 30_000);
        });
    })
    .unwrap();
}

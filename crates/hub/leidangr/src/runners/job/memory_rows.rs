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

// the names of the service's report: ended jobs raise `job records` and their prune lowers it; the file listing of the
// jobs that have not ended is `job queue`, once for the jobs that share it
#[test]
fn the_queue_names_its_records() {
    use super::{job_queue_bytes, job_record_bytes};
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        let (records, queue) = (job_record_bytes(), job_queue_bytes());
        let files: Vec<_> = (0..1_000)
            .map(|n| forseti::passkey::TreeFile::new(format!("u/f{n}"), 0o100_644, "b".repeat(40)))
            .collect();
        let files = std::sync::Arc::new(files);
        let stop = |at| {
            Event::Stop(Stop {
                by: "you".into(),
                at,
            })
        };
        let mut one = 0;
        for n in 0..1_000 {
            let id = format!("x{n:05}");
            let mut j = job(&id, &[]);
            j.place.pack = Some(crate::runners::check::PackJob {
                units: Some(crate::runners::unitcache::UnitCache {
                    files: Some(files.clone()),
                    ..Default::default()
                }),
                ..Default::default()
            });
            s.enter(j, None, &ctx(100)).unwrap();
            if n == 0 {
                one = job_queue_bytes() - queue;
            }
        }
        assert!(one >= 1_000 * 40, "a listing of 1,000 files: {one}");
        assert_eq!(job_queue_bytes() - queue, one, "the jobs share one listing");
        assert_eq!(job_record_bytes(), records, "no job has ended");
        for n in 0..1_000 {
            s.apply(&format!("x{n:05}"), stop(101), &ctx(101)).unwrap();
        }
        assert_eq!(job_queue_bytes(), queue, "every job has ended");
        let ended = job_record_bytes() - records;
        assert!(ended >= 1_000 * 100, "1,000 packed records: {ended}");
        assert_eq!(s.prune(200).unwrap(), 1_000);
        assert_eq!(job_record_bytes(), records, "the pruned jobs hold nothing");
    })
    .unwrap();
}

// A list reads no more than it shows: the test rows of a check and the artifact lists of a job are most of their text,
// and a list of some hundred of them kept that much in the service's free memory. Each is taken out of the file here, so
// a list that reads it cannot answer.
#[test]
fn the_lists_read_neither_test_rows_nor_artifact_lists() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = store(b, dir.path());
        let mut j = job("x1", &[]);
        // enough entries that the list is a value of its own in `job_blob`
        j.spec.artifacts = (0..100)
            .map(|n| {
                serde_json::from_value(serde_json::json!({
                    "name": format!("zz-an-artifact-{n}"), "kind": "image", "use_": "image",
                    "key": "0".repeat(64),
                }))
                .unwrap()
            })
            .collect::<Vec<_>>()
            .into();
        s.enter(j, None, &ctx(100)).unwrap();
        let rec = crate::runners::checks::CheckRec {
            check: "c1".into(),
            project: Default::default(),
            tree: "t".into(),
            commit: None,
            worktree: None,
            tag: None,
            role: Default::default(),
            stages: vec![crate::runners::checks::StageRec {
                stage: "test".into(),
                job: "x1".into(),
                command: None,
                filter: None,
                needs: vec![],
            }],
            artifacts: vec![],
            submitter: String::new(),
            pipeline: vec![],
            refused: None,
        };
        drop(s.open_check(&rec, &Default::default(), &ctx(100)));
        let row =
            serde_json::from_value(serde_json::json!({"name": "zz_a_row", "verdict": "pass"}))
                .unwrap();
        s.put_tests("x1", 1, 0, &[row]).unwrap();
        let stop = Stop {
            by: "you".into(),
            at: 101,
        };
        s.apply("x1", Event::Stop(stop), &ctx(101)).unwrap();
        s.seal();
        s.flush(b, forseti::sizing::StoreBounds::default().ask_bound());
        drop(s);

        let c = urdr::open_scratch(&dir.path().join("jobs.db")).unwrap();
        // the store's writer thread lets go of the file a moment after the drop
        c.busy_timeout(std::time::Duration::from_secs(30)).unwrap();
        let gone = c
            .execute(
                "delete from job_blob where body like '%zz_a_row%' or body like '%zz-an-artifact%'",
                (),
            )
            .unwrap();
        assert!(
            gone >= 2,
            "the rows and the list are each a value of their own: {gone}"
        );
        let listed = super::check::listing_in(&c, 10).unwrap();
        assert_eq!(listed.len(), 1, "the check is listed");
        assert!(listed[0].stages[0].end.is_some(), "with its stage's end");
        let job = super::check::job_bare_of(&c, "x1").unwrap().unwrap();
        assert!(job.spec.artifacts.is_empty());
        assert!(job.phase.ended().is_some());
    })
    .unwrap();
}

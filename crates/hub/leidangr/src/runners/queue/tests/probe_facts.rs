//! A runner's machine facts are the queue's alone (the runner faults of 2026-12-20, faults 2 and 4): none until its
//! first probe, the probe's facts after it, the free disk of its last `state` frame (newer than the probe's), and a new
//! link keeps the last facts until its own probe. test-pattern: [D] pure, the queue fed by hand on the virtual clock.

use super::says::set_disk;
use super::*;

/// What the queue knows now of runner NAME's machine.
fn facts(q: &Queue, name: &str) -> RunnerFacts {
    let name = name.to_string();
    q.core(move |st| Queue::runner_facts_in(st, &name))
        .expect("the runner is the queue's")
}

// [D] pure (the runner faults of 2026-12-20: `runner list` said 90 GB free of a disk with 120.8 GB, and no fs-matrix,
// from the facts of `runner add`, while the queue had the live ones)
#[test]
fn a_runners_facts_come_from_its_probe_and_state_and_outlive_a_new_link() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            assert_eq!(facts(&q, "r1").probe, None, "not probed yet");
            frame(
                &q,
                "r1",
                Frame::ProbeResult {
                    facts: Some(sleipnir::proto::Facts {
                        cores: 24,
                        mem_mib: 65536,
                        disk_free_gb: 120,
                        ..Default::default()
                    }),
                    missing: vec![],
                    limits: None,
                    features: vec!["fs-matrix".into()],
                    mem_available_mib: 8192,
                },
                100,
            );
            let got = facts(&q, "r1");
            let probe = got.probe.clone().expect("probed");
            assert_eq!((probe.cores, probe.mem_mib, probe.at), (24, 65536, 100));
            assert_eq!(
                got.disk_free_gb,
                Some(120),
                "the probe's disk, no state said one"
            );
            assert_eq!(got.features, vec!["fs-matrix".to_string()]);
            // the runner's next machine read says its disk: newer than the probe's
            set_disk("r1", 200_000, 0);
            read_room(&q, "r1", 8000, false, 102);
            assert_eq!(facts(&q, "r1").disk_free_gb, Some(209));
            // a new link keeps the last probe's facts, with their time, until its own probe
            add_unproven(&q, "r1", 600);
            let kept = facts(&q, "r1");
            assert_eq!(kept.probe, got.probe, "the last facts kept");
            assert_eq!(kept.features, vec!["fs-matrix".to_string()]);
        })
    })
    .unwrap();
}

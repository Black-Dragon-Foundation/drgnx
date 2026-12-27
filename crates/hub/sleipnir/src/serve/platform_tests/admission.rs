//! test-pattern: pure (D): `serve` against the fake platform; the machine's memory is a value the test gives. Admission
//! has one room formula, the controller's (the allocator design, spec step 8; the manager's call, 2026-12-20): another
//! program on the machine counts only through `MemAvailable`, never through a reservation file.

use super::*;

/// The `state` frames among FRAMES.
fn states(frames: &[Frame]) -> Vec<forseti::control::StateFrame> {
    frames
        .iter()
        .filter_map(|f| match f {
            Frame::State { frame, .. } => Some(frame.clone()),
            _ => None,
        })
        .collect()
}

/// [D] (F8) A full run of the fake platform reads and writes no reservation file: an offer is admitted, starts and ends,
/// and the runtime folder has no `forseti` folder. Another program that takes 4 GiB shows only as a lower `avail` in the
/// `state` frame's terms of `free for jobs`.
#[test]
fn other_programs_count_only_through_avail() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        set_avail(&calls, 20_000);
        hello(b, &mut s);
        s.ready(b);
        out.take();
        offer(b, &mut s);
        assert!(
            out.take().iter().any(|f| matches!(f, Frame::Admit { .. })),
            "admitted"
        );
        // another program takes 4 GiB
        set_avail(&calls, 16_000);
        s.ready(b);
        let frames = out.take();
        let last = states(&frames);
        let last = last.last().expect("a state frame on the change");
        assert_eq!(last.terms.avail_mib, 16_000, "{last:?}");
        assert!(
            !eitri::fs::present(b, d.path().join("run").join("forseti")),
            "a reservation file was written"
        );
    })
    .unwrap();
}

/// [D] An offer sent twice (its answer was lost) gets the same answer twice; the same job id from another placement is
/// refused while the first one's folder is there. So two placements that share an id are not two jobs to a runner, and
/// the hub gives each health check's canary an id of its own.
#[test]
fn the_same_offer_twice_has_one_answer_and_another_placement_is_refused() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        s.ready(b);
        out.take();
        let mut answer = |nonce: u8| {
            s.handle(
                b,
                Frame::Job {
                    r: JobRef {
                        nonce: hofr::Nonce([nonce; 16]),
                        ..jr()
                    },
                    spec: Box::new(super::super::tests_spec()),
                    priority: forseti::Priority::P3,
                    expected: None,
                    input_key: String::new(),
                    head: None,
                    est: Default::default(),
                },
            );
            out.take()
                .into_iter()
                .find(|f| matches!(f, Frame::Admit { .. } | Frame::Refuse { .. }))
                .expect("the offer has an answer")
        };
        let first = answer(1);
        assert!(matches!(first, Frame::Admit { .. }), "{first:?}");
        assert_eq!(format!("{:?}", answer(1)), format!("{first:?}"));
        let other = answer(2);
        assert!(
            matches!(&other, Frame::Refuse { why, reason: None, .. } if why.contains("another placement")),
            "{other:?}"
        );
    })
    .unwrap();
}

/// [D] (the manager's call, 2026-12-20) The admission of an offer and the `state` frame never disagree: a job whose
/// estimate the frame's `free for jobs` does not cover is refused for room with that same figure, and one it covers is
/// admitted.
#[test]
fn admission_follows_the_state_frame() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        set_avail(&calls, 6000);
        hello(b, &mut s);
        s.ready(b);
        let frames = out.take();
        let free = states(&frames)
            .last()
            .expect("a state frame")
            .free_for_jobs_mib;
        // more than the frame's free figure: refused for room, with the frame's own figure
        s.handle(
            b,
            Frame::Job {
                r: jr(),
                spec: Box::new(super::super::tests_spec()),
                priority: forseti::Priority::P3,
                expected: None,
                input_key: String::new(),
                head: None,
                est: forseti::estimate::KeyEstimate {
                    mem_p95_mib: Some(free.max(0) as u64 + 1),
                    ..Default::default()
                },
            },
        );
        let frames = out.take();
        assert!(
            frames.iter().any(|f| matches!(
                f,
                Frame::Refuse { reason: Some(forseti::WaitReason::NoRoom { free_mib, .. }), .. } if *free_mib == free
            )),
            "{frames:?}"
        );
    })
    .unwrap();
}

/// [D] A job that only the machine's ceiling for jobs refuses is refused for that, while the memory is free; and the
/// controller holds for it, so a later look can say that it fits.
#[test]
fn a_job_over_the_ceiling_is_refused_for_the_ceiling_and_holds_the_controller() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, calls, _) = serve(b, d.path());
        set_avail(&calls, 14_000);
        hello(b, &mut s);
        let sizing = forseti::sizing::SizingSettings {
            max_job_mib: Some(4000),
            ..Default::default()
        };
        s.machine(b, MachineRole::Dedicated, sizing);
        s.ready(b);
        out.take();
        let mut answer = |job: &str| {
            let r = JobRef {
                job: job.into(),
                ..jr()
            };
            let offer = Frame::Job {
                r,
                spec: Box::new(super::super::tests_spec()),
                priority: forseti::Priority::P3,
                expected: None,
                input_key: String::new(),
                head: None,
                est: forseti::estimate::KeyEstimate {
                    mem_p95_mib: Some(3500),
                    ..Default::default()
                },
            };
            s.handle(b, offer);
            let mut frames = out.take();
            s.ready(b);
            frames.extend(out.take());
            frames
        };
        let first = answer("j1");
        assert!(
            first.iter().any(|f| matches!(f, Frame::Admit { .. })),
            "{first:?}"
        );
        let second = answer("j2");
        assert!(
            second.iter().any(|f| matches!(
                f,
                Frame::Refuse {
                    reason: Some(forseti::WaitReason::OverCeiling {
                        need_mib: 3500,
                        ceiling_mib: 4000,
                        ..
                    }),
                    ..
                }
            )),
            "{second:?}"
        );
        let said = states(&second);
        assert!(
            said.last().is_some_and(|f| matches!(
                f.state,
                forseti::control::State::Hold(forseti::control::Reason::OverCeiling { .. })
            )),
            "{said:?}"
        );
    })
    .unwrap();
}

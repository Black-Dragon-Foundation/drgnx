//! Offers that reach the runner in one burst (the concurrency audit, C3 and C4).
//!
//! test-pattern: [D] `serve` driven by hand, with the loop's events (a call's end comes back as an event).

use super::*;

/// The frames `out` holds after the loop took events until it has N answers (an `admit` or a `refuse`) to offers, at most
/// ten seconds of waiting: a lost answer fails the test, never hangs it.
fn answers(
    b: &saman::Blocking,
    s: &mut Serve<Out>,
    out: &Out,
    rx: &mpsc::Receiver<Event>,
    n: usize,
) -> Vec<Frame> {
    let mut sent = vec![];
    let left = Duration::from_secs(10);
    while sent
        .iter()
        .filter(|f| matches!(f, Frame::Admit { .. } | Frame::Refuse { .. }))
        .count()
        < n
    {
        match saman::recv_timeout(b, rx, left) {
            Ok(Event::Done(id, done)) => {
                assert!(s.call_done(b, id, done) == Next::Go);
            }
            Ok(_) => {}
            Err(_) => panic!("no answer for {n} offers in {left:?}: {sent:?}"),
        }
        sent.extend(out.take());
    }
    sent
}

fn offer(job: &str, mem_mib: u64) -> Frame {
    let mut spec = crate::serve::tests_spec();
    spec.mem_mib.min = mem_mib;
    spec.mem_mib.max = mem_mib;
    let mut r = jr();
    r.job = job.into();
    Frame::Offer {
        r,
        spec: Box::new(spec),
        priority: forseti::Priority::P3,
        expected: None,
        input_key: String::new(),
        grant_hint: None,
        // a key with history: its p95 is the job's need, and the first start counts it as owed for the next
        est: crate::serve::warm_est(mem_mib),
    }
}

/// [D] (C4 of the concurrency audit) The hub sends two offers in one pass; each needs more than half of the memory
/// that the machine has for jobs. The runner admits the first and counts it when it weighs the second: the second is
/// refused for room. (An admission that weighed both against the same old copy of what runs here admitted both.)
#[test]
fn offers_in_one_burst_are_each_weighed_against_the_ones_admitted_before() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        let (tx, rx) = mpsc::channel();
        s.events = Some(tx);
        s.handle(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        );
        out.take();
        s.handle(b, offer("j1", 9_000));
        s.handle(b, offer("j2", 9_000));
        let sent = answers(b, &mut s, &out, &rx, 2);
        let admitted = sent
            .iter()
            .filter(|f| matches!(f, Frame::Admit { .. }))
            .count();
        assert_eq!(
            admitted, 1,
            "two jobs of 9000 MiB do not both fit: {sent:?}"
        );
        assert!(
            sent.iter().any(|f| matches!(
                f,
                Frame::Refuse {
                    reason: Some(forseti::WaitReason::NoRoom { .. }),
                    ..
                }
            )),
            "the second is refused for room: {sent:?}"
        );
    })
    .unwrap();
}

/// [D] (C3 of the concurrency audit) A burst of offers longer than the admission class's queue is each answered: an offer
/// waits its turn on the runner, and none is refused for the class being full.
#[test]
fn a_long_burst_of_offers_is_answered_without_a_refusal_for_a_full_class() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        let (tx, rx) = mpsc::channel();
        s.events = Some(tx);
        s.handle(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        );
        out.take();
        for i in 0..24 {
            s.handle(b, offer(&format!("j{i}"), 16));
        }
        let sent = answers(b, &mut s, &out, &rx, 24);
        assert!(
            !sent.iter().any(|f| matches!(
                f,
                Frame::Refuse {
                    reason: Some(forseti::WaitReason::Busy) | None,
                    ..
                }
            )),
            "an offer was refused for a full class: {sent:?}"
        );
    })
    .unwrap();
}

/// [D] (runner disk owners design, test 24; B12, R1) The attempt's folder is registered before it is made: an offer whose
/// register cannot be written is refused with the error, and no folder is made for it.
#[test]
fn a_job_folder_is_registered_before_it_is_made() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, out, _, _) = serve(b, d.path());
        hello(b, &mut s);
        out.take();
        let root = d.path().join("root");
        // the register file is a folder now: it cannot be read or written
        drop(eitri::fs::remove_file(
            b,
            root.join(crate::sync::register::FILE),
        ));
        eitri::fs::create_dir_all(b, root.join(crate::sync::register::FILE)).unwrap();
        s.handle(
            b,
            Frame::Offer {
                r: jr(),
                spec: Box::new(crate::serve::tests_spec()),
                priority: forseti::Priority::P3,
                expected: None,
                input_key: String::new(),
                grant_hint: None,
                est: Default::default(),
            },
        );
        let sent = out.take();
        assert!(
            sent.iter().any(|f| matches!(f, Frame::Refuse { .. })),
            "an offer was admitted with no register entry: {sent:?}"
        );
        assert!(
            !eitri::fs::present(b, root.join("jobs").join("j1.1")),
            "a folder was made before its entry"
        );
    })
    .unwrap();
}

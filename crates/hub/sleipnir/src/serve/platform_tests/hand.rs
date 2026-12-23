//! `serve` by hand with deferred calls (the runner model, prevention D, door 2).

use super::*;
use crate::serve::{Hand, PendingCall};

/// A `serve` by hand on the fake in D, writing to the returned output, with the fake's calls.
fn hand(b: &saman::Blocking, d: &Path) -> (Hand<Out>, Out, Shared<Calls>) {
    let calls = Shared::<Calls>::default();
    let runtime = d.join("run");
    eitri::fs::create_dir_all(b, &runtime).unwrap();
    let fake = Fake {
        calls: calls.clone(),
        ..Fake::new(runtime)
    };
    let cfg = Config {
        root: d.join("root"),
        prefix: "t".into(),
        hub_id: "hubA".into(),
        name: "fake".into(),
        watchdog: None,
        allow: Default::default(),
        io_pct: None,
        island: None,
        features: vec![],
        exe: None,
        light: false,
    };
    let out = Out::default();
    let h = Hand::start(b, cfg, out.clone(), Box::new(fake)).unwrap();
    (h, out, calls)
}

/// Every call that waits runs, oldest first, until none waits (the calls their ends make too).
fn run_all(b: &saman::Blocking, h: &mut Hand<Out>) {
    for _ in 0..64 {
        let Some(c) = h.pending_calls().into_iter().next() else {
            return;
        };
        assert!(h.run_call(b, c.id));
    }
    panic!("the calls never end: {:?}", h.pending_calls());
}

fn offer_of(r: JobRef) -> Frame {
    Frame::Job {
        r,
        spec: Box::new(super::super::tests_spec()),
        priority: forseti::Priority::P3,
        expected: None,
        input_key: String::new(),
        head: None,
        est: Default::default(),
    }
}

fn start_of(r: JobRef) -> Frame {
    Frame::Start {
        r,
        image: Some(TESTS_IMAGE.into()),
        env: vec![],
        net_hosts: vec![],
        net: vec![],
        pins: vec![],
        parser: String::new(),
    }
}

/// The waiting call that holds attempt KEY.
fn holding(h: &Hand<Out>, key: (&str, u32)) -> Option<PendingCall> {
    let key = Some((key.0.to_string(), key.1));
    h.pending_calls().into_iter().find(|c| c.key == key)
}

// [D] pure (prevention D, door 2): driven by hand, an offer's admission is a call that waits for the driver; the start
// that comes for the same attempt waits behind it and runs nothing; when the driver runs the admission its answer goes
// and the start is handed on as a call of its own. A call the driver refuses ends as a full class's refusal (`busy`)
#[test]
fn a_deferred_call_keeps_its_attempts_frames_waiting() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut h, out, calls) = hand(b, d.path());
        // the hub's `machine` frame comes before its `hello`
        assert!(h.frame(
            b,
            Frame::Machine {
                role: MachineRole::Dedicated,
                sizing: Box::default(),
            },
        ));
        assert!(h.frame(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        ));
        run_all(b, &mut h);
        out.take();
        assert!(h.frame(b, offer_of(jr())));
        let admit = holding(&h, ("j1", 1)).expect("the offer's admission waits as a call");
        assert!(
            !out.take().iter().any(|f| matches!(f, Frame::Admit { .. })),
            "no answer before its call runs"
        );
        let waiting = h.pending_calls().len();
        assert!(h.frame(b, start_of(jr())));
        assert_eq!(
            h.pending_calls().len(),
            waiting,
            "the start waits behind the admission"
        );
        assert!(saman::lock(&calls).launched.is_empty());
        assert!(h.run_call(b, admit.id));
        let frames = out.take();
        assert!(
            frames.iter().any(|f| matches!(f, Frame::Admit { .. })),
            "{frames:?}"
        );
        let next = holding(&h, ("j1", 1)).expect("the start was handed on as a call");
        assert_ne!(next.id, admit.id);
        run_all(b, &mut h);
        assert_eq!(saman::lock(&calls).launched.len(), 1, "the start ran once");
        out.take();
        // a refused admission: the hub hears `busy`
        let j2 = JobRef {
            job: "j2".into(),
            ..jr()
        };
        assert!(h.frame(b, offer_of(j2)));
        let admit2 = holding(&h, ("j2", 1)).expect("the second offer's admission waits");
        assert!(h.refuse_call(b, admit2.id));
        let frames = out.take();
        assert!(
            frames.iter().any(|f| matches!(
                f,
                Frame::Refuse {
                    reason: Some(forseti::WaitReason::Busy),
                    ..
                }
            )),
            "{frames:?}"
        );
        assert!(holding(&h, ("j2", 1)).is_none());
        h.end(b);
    })
    .unwrap();
}

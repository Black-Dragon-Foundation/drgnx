//! The doors of the runner model, one test each.
//!
//! test-pattern: [D] pure: a queue fed by hand (`test_queue`) whose writer the test holds (`Queue::pause_writer`), a
//! runner on a wired session whose frames the test reads from the model network's channel.

use super::super::*;

/// Every frame the model network holds now, in order.
fn drained(wire: &mut mpsc::UnboundedReceiver<Frame>) -> Vec<Frame> {
    let mut out = vec![];
    while let Ok(f) = wire.try_recv() {
        out.push(f);
    }
    out
}

/// The frames of WIRE about job ID.
fn about(frames: &[Frame], id: &str) -> usize {
    frames
        .iter()
        .filter(|f| f.job().is_some_and(|r| r.job == id))
        .count()
}

// [D] pure (prevention D, door 1): a wired session sends into the model network with no transport and no task. A frame
// that is no effect of a job (the link's `hello`) goes at once; the offer of a job waits for the ack of the batch that
// placed it, and comes once the writer acks
#[test]
fn a_wired_session_holds_a_job_frame_until_its_ack() {
    saman::entry(|b2| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b2, dir.path(), None, true);
            let (out, mut wire) = mpsc::unbounded_channel();
            prove(&q, "r1");
            q.add_runner_on_owner(remote("r1", 600), Session::wired("r1", out));
            let first = drained(&mut wire);
            assert!(
                first.iter().any(|f| matches!(f, Frame::Hello { .. })),
                "the link's hello goes at once: {first:?}"
            );
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            // the link's check (due at every hello) has passed: its probe and canary are no frames of this job
            q.core(|st| st.runners.get_mut("r1").unwrap().next_check = 0);
            drained(&mut wire);
            q.submit_on_owner(job("xa", Priority::P4, 100), 100);
            let hold = q.pause_writer(b2);
            let acked = q.writer_acked();
            q.tick_soon();
            q.job_on_owner("xa");
            assert!(q.writer_seq() > acked, "the tick's batch was sent");
            assert!(q.held_effects() >= 1, "the offer waits");
            let before = drained(&mut wire);
            assert_eq!(
                about(&before, "xa"),
                0,
                "no frame before the ack: {before:?}"
            );
            hold.release();
            q.settle(b2);
            let after = drained(&mut wire);
            assert_eq!(
                about(&after, "xa"),
                1,
                "the offer goes once, after the ack: {after:?}"
            );
            assert_eq!(q.held_effects(), 0);
            // the model's cut: the network's reader is gone, and the session says it has ended
            drop(wire);
            let session = q.session_on_owner("r1").expect("the session");
            assert!(session.ended());
            assert!(!session.send_now(Frame::Ping { at: 1, ms: 0 }));
        })
    })
    .unwrap();
}

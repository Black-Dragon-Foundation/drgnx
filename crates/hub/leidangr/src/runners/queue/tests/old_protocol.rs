use super::*;

/// A queue with runner r1 linked: its `hello-ok` names VERSION, and it is ready for a job that takes the one local slot's
/// place. Job x1 is submitted and the queue ticks a few times, a long time apart. The machine x1 was on after each tick
/// (an offer r1 never answers ends at its deadline, audit D4: x1 is on r1 only until then), and r1's row.
fn run_with(
    b: &saman::Blocking,
    version: u32,
) -> (
    Vec<Option<String>>,
    Option<runstav::methods::runners::RunnerStatus>,
) {
    let dir = tempfile::tempdir().unwrap();
    let (q, _rx) = test_queue(b, dir.path(), None, true);
    add(&q, "r1", 0);
    frame(
        &q,
        "r1",
        Frame::HelloOk {
            version,
            bundle: String::new(),
            hub_id: "h".into(),
            runner_id: String::new(),
            boot_id: String::new(),
            linger: true,
            attempts: vec![],
            missing: vec![],
            ceiling_mib: 0,
        },
        100,
    );
    ready(&q, "r1", 8000, &[], &[IMG], 100);
    q.submit_on_owner(job("x1", Priority::P3, 100), 100);
    // past the health check's period too: an old runner is checked no more
    let mut machines = vec![];
    for now in [100, 101, 1_000, 100_000] {
        q.tick(now);
        machines.push(q.row_on_owner("x1").and_then(|r| r.machine));
    }
    let state = q.runner_on_owner("r1").map(|r| r.state);
    (machines, state)
}

// [D] pure: a runner whose `hello-ok` names another runner protocol than the hub's stays linked (no redial, no loss) but
// is offered no job and has no health check; its row says which protocol it speaks and the command that fixes it. The
// same runner on the hub's protocol gets the job.
#[test]
fn a_runner_of_another_protocol_gets_no_job_and_no_reconnect_loop() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let (machines, state) = run_with(b, PROTO_VERSION + 1);
            assert!(
                machines.iter().all(|m| m.as_deref() != Some("r1")),
                "{machines:?} {state:?}"
            );
            assert_eq!(
                state,
                Some(runstav::methods::runners::RunnerStatus::OldProtocol {
                    theirs: PROTO_VERSION + 1,
                    ours: PROTO_VERSION
                })
            );
            let (machines, state) = run_with(b, PROTO_VERSION);
            assert!(
                machines.iter().any(|m| m.as_deref() == Some("r1")),
                "{machines:?} {state:?}"
            );
        })
    })
    .unwrap();
}

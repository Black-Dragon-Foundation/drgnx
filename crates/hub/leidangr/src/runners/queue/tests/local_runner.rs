//! This machine's own runner (runners rebuild, item 3): which jobs it takes, what it hears and how a restart finds its
//! attempts again.
//! test-pattern: pure (the queue's links are fed by hand; no clock, no process, no socket).

use super::*;
use runstav::methods::runners::SwitchParams;
use sleipnir::proto::{AttemptInfo, AttemptState};

/// The frames of kind TAG RUNNER was sent up to now (read up to a `ping` sent after them), as JSON.
async fn heard_of(
    q: &Queue,
    runner: &str,
    lines: &mut tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>,
    mark: u64,
    tag: &str,
) -> Vec<Value> {
    let name = runner.to_string();
    assert!(q.core(move |st| {
        st.runners[&name]
            .session
            .send(Frame::Ping { at: mark, ms: 0 })
    }));
    let mut found = vec![];
    while let Some(line) = lines.next_line().await.unwrap() {
        let Ok(f) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if f["t"] == "ping" && f["at"] == mark {
            return found;
        }
        if f["t"] == tag {
            found.push(f);
        }
    }
    panic!("the link to {runner} ended");
}

// [D] pure (runners rebuild, item 3): a stage is placed on this machine's own runner, as on any runner: it is offered
// there over the link and never started in place, whatever the machine's own slot says
#[test]
fn a_stage_is_never_placed_in_place() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            local_runner(&q, &[]);
            q.submit_on_owner(stage_job("x1", Priority::P3, 64), 100);
            assert!(
                q.tick(100).starts.is_empty(),
                "a stage was started in place"
            );
            assert_eq!(
                q.row_on_owner("x1").unwrap().machine.as_deref(),
                Some(LOCAL)
            );
            assert!(
                matches!(
                    q.job_on_owner("x1").and_then(|j| j.phase.site()),
                    Some(Site::Runner(ref name)) if name == LOCAL
                ),
                "its site is the runner, never `Site::Local`"
            );
            assert!(q.core(|st| st.attempts.current("x1").is_some()), "offered");
        })
    })
    .unwrap();
}

// [D] pure (runners rebuild, item 3): a job that acts in place (a session's, a sealed, a keyed, a progress-watched one,
// a server) is offered no runner, this machine's own and every other: it starts here when the machine has room and
// waits for the machine when it has none
#[test]
fn an_in_place_kind_is_never_offered_to_a_runner() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let pinned = |id: &str| {
                let mut s = job(id, Priority::P3, 64);
                s.spec.local_only = true;
                s
            };
            let fleet = |q: &Arc<Queue>| {
                local_runner(q, &[]);
                add(q, "r1", 600);
                hello(q, "r1", true, 100);
                ready(q, "r1", 8000, &[], &[], 100);
            };
            // room here: it starts in place, and no runner holds an attempt of it
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            fleet(&q);
            q.submit_on_owner(pinned("x1"), 100);
            assert_eq!(q.tick(100).starts, vec!["x1".to_string()]);
            assert!(
                matches!(
                    q.job_on_owner("x1").and_then(|j| j.phase.site()),
                    Some(Site::Local)
                ),
                "{:?}",
                q.job_on_owner("x1")
            );
            assert!(q.core(|st| st.attempts.current("x1").is_none()), "offered");
            // no room here, a runner free: it waits for this machine
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            fleet(&q);
            q.submit_on_owner(pinned("x2"), 100);
            assert!(q.tick(100).starts.is_empty());
            assert_eq!(q.row_on_owner("x2").unwrap().machine, None);
            assert!(
                q.core(|st| st.attempts.current("x2").is_none()),
                "offered to a runner while this machine was full"
            );
        })
    })
    .unwrap();
}

// [D] pure (runners rebuild, item 3: the laptop's light rules): this machine's own runner hears the user's live
// switches (battery, heavy hold, job ceiling) in a `rules` frame: at its hello, and at every change, so its serve holds
// a heavy stage as the in-place path did
#[test]
fn the_laptops_switches_reach_its_runner_as_rules() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            let (mut heard, _answer) = add_heard(&q, LOCAL);
            hello(&q, LOCAL, true, 100);
            let first = heard_of(&q, LOCAL, &mut heard, 1, "rules").await;
            assert_eq!(first.len(), 1, "{first:?}");
            assert!(first[0]["heavy_until"].is_null(), "{first:?}");
            q.switches_on_owner(
                SwitchParams {
                    battery_ok: Some(true),
                    heavy_for_min: Some(30),
                    max_job_mib: Some(2048),
                    ..SwitchParams::default()
                },
                100,
            );
            let then = heard_of(&q, LOCAL, &mut heard, 2, "rules").await;
            assert_eq!(then.len(), 1, "{then:?}");
            assert_eq!(then[0]["battery_ok"], true, "{then:?}");
            assert_eq!(then[0]["heavy_until"], 100 + 30 * 60, "{then:?}");
            assert_eq!(then[0]["max_job_mib"], 2048, "{then:?}");
            // a read changes nothing and sends nothing
            q.switches_on_owner(SwitchParams::default(), 101);
            assert!(
                heard_of(&q, LOCAL, &mut heard, 3, "rules").await.is_empty(),
                "a read sent rules"
            );
        })
    })
    .unwrap();
}

// [D] pure (runners rebuild, item 3: a restart reattaches through hello): this machine's own runner's serve outlives the
// hub; the new hub's link says hello-ok listing the attempt still running, and the job stays on it, the same attempt,
// where an attempt the serve does not list is lost
#[test]
fn a_restart_reattaches_a_running_stage_through_hello() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            local_runner(&q, &[]);
            q.submit_on_owner(stage_job("x1", Priority::P3, 64), 100);
            q.tick(100);
            let r = current(&q, "x1");
            admitted(&q, LOCAL, &r, 64, 101);
            started(&q, LOCAL, &r, 102);
            // the link goes (the hub restarts, or its serve thread was restarted by the supervisor)
            lost(&q, LOCAL, 110);
            assert!(q.set_session_on_owner(
                LOCAL,
                Session::start(LOCAL, idle(), q.route(), q.link_events())
            ));
            frame(
                &q,
                LOCAL,
                Frame::HelloOk {
                    version: PROTO_VERSION,
                    bundle: String::new(),
                    hub_id: "h".into(),
                    runner_id: String::new(),
                    boot_id: String::new(),
                    linger: true,
                    attempts: vec![AttemptInfo {
                        r: r.clone(),
                        state: AttemptState::Running,
                        log_offset: 0,
                        frozen: None,
                    }],
                    missing: vec![],
                    ceiling_mib: 0,
                },
                120,
            );
            let row = q.row_on_owner("x1").unwrap();
            assert_eq!(
                (row.machine.as_deref(), row.attempt),
                (Some(LOCAL), Some(r.attempt)),
                "{row:?}"
            );
            let attempt = r.attempt;
            let running = q.core(move |st| {
                let a = st.attempts.attempt("x1", attempt).unwrap();
                (
                    matches!(a.state, attempts::AttemptState::Running),
                    format!("{a:?}"),
                )
            });
            assert!(running.0, "{}", running.1);
        })
    })
    .unwrap();
}

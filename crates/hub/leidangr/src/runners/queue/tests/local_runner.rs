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
// switches (battery, heavy hold) in a `rules` frame: at its hello, and at every change, so its serve holds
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
            assert_eq!(first[0]["battery_ok"], true, "the default: {first:?}");
            q.switches_on_owner(
                SwitchParams {
                    battery_ok: Some(false),
                    heavy_for_min: Some(30),
                    ..SwitchParams::default()
                },
                100,
            );
            let then = heard_of(&q, LOCAL, &mut heard, 2, "rules").await;
            assert_eq!(then.len(), 1, "{then:?}");
            assert_eq!(then[0]["battery_ok"], false, "{then:?}");
            assert_eq!(then[0]["heavy_until"], 100 + 30 * 60, "{then:?}");
            assert!(
                then[0].get("max_job_mib").is_none(),
                "the ceiling is the machine's key, no switch: {then:?}"
            );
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

// [D] pure (the user, 2026-12-23): another machine's runner hears its battery pause in a `rules` frame too: at its hello,
// at every change, and at the hello of its next link; the laptop-only mode is this machine's and is never in it
#[test]
fn a_runners_battery_pause_reaches_it_as_rules() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, false);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            let rules = heard_of(&q, "r1", &mut heard, 1, "rules").await;
            assert_eq!(rules.len(), 1, "{rules:?}");
            assert_eq!(rules[0]["battery_ok"], true, "the default: {rules:?}");
            q.set_battery_pause_on_owner("r1", true);
            let rules = heard_of(&q, "r1", &mut heard, 2, "rules").await;
            assert_eq!(rules.len(), 1, "{rules:?}");
            assert_eq!(rules[0]["battery_ok"], false, "{rules:?}");
            // this machine's switches are not for it
            q.switches_on_owner(
                SwitchParams {
                    heavy_for_min: Some(30),
                    ..SwitchParams::default()
                },
                100,
            );
            hello(&q, "r1", true, 101);
            let rules = heard_of(&q, "r1", &mut heard, 3, "rules").await;
            assert_eq!(rules.len(), 1, "{rules:?}");
            assert_eq!(rules[0]["battery_ok"], false, "{rules:?}");
            assert!(rules[0]["heavy_until"].is_null(), "{rules:?}");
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
                Session::start(
                    LOCAL,
                    Default::default(),
                    idle(),
                    q.route(),
                    q.link_events()
                )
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

/// The `.rs` files under DIR, recursively.
fn rust_files(b: &saman::Blocking, dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(rd) = eitri::fs::read_dir(b, dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if eitri::fs::is_dir(b, &path) {
            rust_files(b, &path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

// [D] pure (the allocator design, spec step 8): the hub runs no admission of its own: no file of the hub's runners calls
// forseti's admission, its budget, the count of other schedulers or the role's fixed limits; the one admitter of every
// machine, this one too, is its `serve`
#[test]
fn the_hub_runs_no_admission() {
    saman::entry(|b| {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = vec![];
        rust_files(b, &src, &mut files);
        assert!(files.len() > 10, "{src:?}");
        // built from pieces so that this file does not match itself
        let banned = [
            ["forseti::", "admit"].concat(),
            ["forseti::", "Budget"].concat(),
            ["count_", "others"].concat(),
            ["Limits::", "for_role"].concat(),
        ];
        let mut hits = vec![];
        for f in &files {
            let text = eitri::read_string(b, f, eitri::SMALL_FILE * 64).unwrap_or_default();
            for word in &banned {
                if text.contains(word.as_str()) {
                    hits.push(format!("{}: {word}", f.display()));
                }
            }
        }
        assert!(hits.is_empty(), "{hits:#?}");
    })
    .unwrap();
}

// [D] pure (the allocator design, spec step 8; the manager's call, 2026-12-20: one admission path): a job that acts in
// place starts here only on the standing pull of this machine's own `serve`, judged by the one room formula on that
// serve's last `state` (its ceiling included), never by a count or a reservation of the hub's. It answers the pull: the
// next one waits for the serve's next pull. It is offered to no runner (the move into serve's job-exec is split step P1).
#[test]
fn the_local_runner_takes_its_ceiling_from_serve() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let pinned = |id: &str, mib: u64| {
                let mut s = job(id, Priority::P3, mib);
                s.spec.local_only = true;
                s
            };
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = live_queue(b, dir.path());
            local_runner(&q, &[]);
            say_state(&q, LOCAL, 100, false, None, |s| {
                s.free_mib = 30_000;
                s.ceiling_mib = 10_000;
            });
            // over the ceiling serve says: it waits
            q.submit_on_owner(pinned("big", 12_000), 100);
            // under it: it starts here, on the pull, and no runner holds an attempt of it
            q.submit_on_owner(pinned("small", 2000), 100);
            let t = q.tick(100);
            assert_eq!(t.starts, vec!["small".to_string()]);
            assert!(
                matches!(
                    q.job_on_owner("small").and_then(|j| j.phase.site()),
                    Some(Site::Local)
                ),
                "{:?}",
                q.job_on_owner("small")
            );
            assert!(
                q.core(|st| st.attempts.current("small").is_none()),
                "an in-place job was offered to a runner"
            );
            assert!(
                q.core(|st| st.attempts.current("big").is_none())
                    && q.job_on_owner("big").is_some_and(|j| j.phase.queued()),
                "a job over serve's ceiling did not wait: {:?}",
                q.job_on_owner("big")
            );
            // the pull is used up: a second job waits for the serve's next pull, then starts on it
            q.submit_on_owner(pinned("next", 2000), 101);
            assert!(q.tick(101).starts.is_empty(), "started with no pull");
            say_state(&q, LOCAL, 102, false, None, |s| s.free_mib = 26_000);
            assert_eq!(q.tick(102).starts, vec!["next".to_string()]);
        })
    })
    .unwrap();
}

// [D] pure (the manager's call, 2026-12-20, Task 15): the hub's in-place admission and this machine's state frame
// never disagree: on the serve's pull, a job starts exactly when the one room formula admits it on that frame
#[test]
fn the_in_place_admission_follows_the_serves_frame() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            for (free, mib) in [
                (30_000i64, 2000u64),
                (3000, 2000),
                (2500, 2000),
                (8000, 6500),
            ] {
                let dir = tempfile::tempdir().unwrap();
                let (q, _rx) = live_queue(b, dir.path());
                local_runner(&q, &[]);
                say_state(&q, LOCAL, 100, false, None, |s| s.free_mib = free);
                let mut s = job("x1", Priority::P3, mib);
                s.spec.local_only = true;
                let spec = s.spec.clone();
                q.submit_on_owner(s, 100);
                let started = q.tick(100).starts == vec!["x1".to_string()];
                let frame = q
                    .core(|st| st.runners[LOCAL].ready.as_ref().map(|rd| rd.state.clone()))
                    .expect("the serve's frame");
                let est = q.core(move |st| st.estimate_on(&spec, None, LOCAL, 0, false));
                assert_eq!(
                    started,
                    forseti::control::admit_room(&est, mib, &frame).is_ok(),
                    "free {free}, job {mib}: {frame:?}"
                );
            }
        })
    })
    .unwrap();
}

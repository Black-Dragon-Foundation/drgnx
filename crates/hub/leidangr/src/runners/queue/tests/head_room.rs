//! The head job's reservation when the runner is the one admitter of memory (runners repair batch 0b): the hub offers the
//! head, the runner refuses it for room, and the head keeps its reservation, so the jobs behind it neither take its room
//! nor starve it. test-pattern: [D] pure, the queue fed by hand.

use super::*;

/// Runner r1 refuses the head job xh (3,500 MiB) at NOW for room, with its own numbers (1,000 MiB free).
fn refuse_the_head(q: &Queue, now: u64) {
    let h = current(q, "xh");
    frame(
        q,
        "r1",
        Frame::Refuse {
            r: h,
            why: "no room".into(),
            reason: Some(forseti::WaitReason::NoRoom {
                need_mib: 3500,
                free_mib: 1000,
            }),
        },
        now,
    );
}

// [D] pure (links fed by hand): the head (priority 1, 3,500 MiB) is offered to r1 (the hub does not judge memory: the
// runner is the one admitter); r1 has 1,000 MiB free and refuses it for room. The head then reserves r1 from when r1's
// running job is expected to end (+300 s). A priority-4 job expected to take 10 minutes would still run then, and waits
// for the head; one whose runs took 100 s ends first and backfills r1
#[test]
fn the_head_reserves_a_runner_and_a_short_job_backfills_it() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.submit_on_owner(job("xa", Priority::P4, 3000), 100);
            q.tick(100);
            let a = current(&q, "xa");
            admitted(&q, "r1", &a, 3000, 100);
            started(&q, "r1", &a, 100);
            ready(&q, "r1", 1000, &[], &[], 400);
            let short = job("xs2", Priority::P4, 512);
            {
                let spec = short.spec.clone();
                let ran = json!({"verdict": "Pass", "wall_s": 100.0});
                q.hand(move |_, q, st| q.record_run(st, &spec, "r1", &ran, 50));
            }
            q.submit_on_owner(job("xh", Priority::P1, 3500), 400);
            q.tick(400);
            assert_eq!(q.row_on_owner("xh").unwrap().machine.as_deref(), Some("r1"));
            // r1 has no room for the head: it refuses with its own numbers, and the head waits
            refuse_the_head(&q, 401);
            // the order reads history, so xs2 (100 s) is placed before xs; xs is small enough to fit after it, so only
            // the head's room keeps it waiting
            q.submit_on_owner(job("xs", Priority::P4, 256), 401);
            q.submit_on_owner(short, 401);
            q.tick(401);
            let row = |id: &str| q.row_on_owner(id).unwrap();
            assert_eq!(row("xh").machine, None, "{:?}", row("xh"));
            assert_eq!(row("xs").machine, None, "{:?}", row("xs"));
            assert_eq!(
                row("xs").waiting.as_deref(),
                Some("local: every job slot of the machine is in use; r1: room is kept for job xh")
            );
            assert_eq!(row("xs2").machine.as_deref(), Some("r1"));
        })
    })
    .unwrap();
}

/// The `head` frames RUNNER was sent up to now, as JSON: read up to a `ping` sent after them (one session sends in
/// order).
async fn heads_heard(
    q: &Queue,
    runner: &str,
    lines: &mut tokio::io::Lines<tokio::io::BufReader<tokio::io::DuplexStream>>,
    mark: u64,
) -> Vec<Value> {
    let name = runner.to_string();
    assert!(q.core(move |st| {
        st.runners[&name]
            .session
            .send(Frame::Ping { at: mark, ms: 0 })
    }));
    let mut heads = vec![];
    while let Some(line) = lines.next_line().await.unwrap() {
        let Ok(f) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if f["t"] == "ping" && f["at"] == mark {
            return heads;
        }
        if f["t"] == "head" {
            heads.push(f);
        }
    }
    panic!("the link to {runner} ended");
}

// [D] pure (links fed by hand): the head reserved on r1 (as in the backfill row: from +300 s, needing 3,500 MiB), after
// r1 refused it for room, reaches r1 in a `head` frame once, so a grow there leaves it that room; a tick that changes
// nothing sends no other; once the head is offered again (r1's `room` frame), r1 hears `at` 0
#[test]
fn the_heads_runner_hears_its_reservation() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            let (mut heard, _answer) = add_heard(&q, "r1");
            hello(&q, "r1", true, 100);
            ready(&q, "r1", 8000, &[], &[], 100);
            q.submit_on_owner(job("xa", Priority::P4, 3000), 100);
            q.tick(100);
            let a = current(&q, "xa");
            admitted(&q, "r1", &a, 3000, 100);
            started(&q, "r1", &a, 100);
            ready(&q, "r1", 1000, &[], &[], 400);
            q.submit_on_owner(job("xh", Priority::P1, 3500), 400);
            // the hub offers the head (the runner is the one admitter); r1 has no room and refuses it
            q.tick(400);
            refuse_the_head(&q, 401);
            q.tick(401);
            let at = |f: &Value| f["at"].as_u64().unwrap();
            let hs = heads_heard(&q, "r1", &mut heard, 1).await;
            assert_eq!(hs.len(), 1, "{hs:?}");
            assert!(at(&hs[0]) > 401, "{hs:?}");
            assert_eq!(hs[0]["mem_mib"], 3500, "{hs:?}");
            q.tick(402);
            assert_eq!(
                heads_heard(&q, "r1", &mut heard, 2).await,
                Vec::<Value>::new()
            );
            // r1's job is gone and it says it has room: the head is offered there again
            frame(&q, "r1", Frame::Room { free_mib: 8000 }, 403);
            ready(&q, "r1", 8000, &[], &[], 403);
            q.tick(403);
            assert_eq!(q.row_on_owner("xh").unwrap().machine.as_deref(), Some("r1"));
            let hs = heads_heard(&q, "r1", &mut heard, 3).await;
            assert_eq!(hs.iter().map(at).collect::<Vec<_>>(), vec![0], "{hs:?}");
        })
    })
    .unwrap();
}

//! `draugr::exit::ended`: the end of a process is an event, with no look on a clock.
//!
//! test-pattern: process (P): each case is a real child of this test (`sleep`), ended by a real signal. Every wait has a
//! bound that fails the test in seconds. The same cases run on Linux (pidfd) and on macOS (kqueue, `NOTE_EXIT`).

use std::time::Duration;
use stund::real::timeout;

/// No wait for an end may take longer.
const LIMIT: Duration = Duration::from_secs(20);
/// How many times a watch on a running process is polled, with the runtime run in between, to show it stays pending.
const POLLS: usize = 200;

/// The watch is still pending after POLLS polls: no end came, and none was made up.
async fn stays_pending<F: std::future::Future>(watch: &mut std::pin::Pin<Box<F>>) -> bool {
    for _ in 0..POLLS {
        let polled =
            std::future::poll_fn(|cx| std::task::Poll::Ready(watch.as_mut().poll(cx))).await;
        if polled.is_ready() {
            return false;
        }
        tokio::task::yield_now().await;
    }
    true
}

fn child() -> std::process::Child {
    std::process::Command::new("sleep")
        .arg("600")
        .spawn()
        .expect("sleep starts")
}

fn end(mut c: std::process::Child) {
    c.kill().expect("kill");
    c.wait().expect("reap");
}

#[test]
fn a_running_process_keeps_the_watch_pending_until_it_ends() {
    saman::block_on_current(async {
        let c = child();
        let pid = c.id() as i32;
        let mut watch = Box::pin(draugr::exit::ended(pid, None));
        assert!(
            stays_pending(&mut watch).await,
            "the process runs: its watch must not complete"
        );
        end(c);
        timeout(LIMIT, watch)
            .await
            .expect("the end is seen")
            .expect("the watch");
    });
}

#[test]
fn a_process_that_is_gone_is_ended_at_once() {
    saman::block_on_current(async {
        let c = child();
        let pid = c.id() as i32;
        end(c);
        timeout(LIMIT, draugr::exit::ended(pid, None))
            .await
            .expect("no wait")
            .expect("the watch");
    });
}

#[test]
fn another_start_time_means_the_pid_is_another_process() {
    saman::block_on_current(async {
        let c = child();
        let pid = c.id() as i32;
        let real = saman::blocking::FS
            .run("exit-test-start", move |b| {
                draugr::start_time(b, pid).unwrap()
            })
            .await
            .unwrap();
        // a start time that is not the process's own: it is ended at once, though the process runs
        timeout(LIMIT, draugr::exit::ended(pid, Some(real + 1)))
            .await
            .expect("a reused pid is not waited on")
            .expect("the watch");
        // its own start time: the watch waits for the end
        let mut watch = Box::pin(draugr::exit::ended(pid, Some(real)));
        assert!(stays_pending(&mut watch).await);
        end(c);
        timeout(LIMIT, watch)
            .await
            .expect("the end is seen")
            .expect("the watch");
    });
}

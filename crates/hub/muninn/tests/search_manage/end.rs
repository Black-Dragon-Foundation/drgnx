//! The end of a project's work: `Project::close` and `Project::stop` return after the work that they end, whatever step it
//! is in.
//!
//! test-pattern: handshake (C): the test holds the work in a step, and lets it go when the project says that it waits.

use super::*;
use muninn::search::project::{EndWait, RoundHold};

/// Lets the held work go at the end of the test, also of one that failed: the project's owners wait for that work, so a
/// test that keeps it would hang and not fail.
struct LetGo(Arc<RoundHold>);

impl Drop for LetGo {
    fn drop(&mut self) {
        self.0.let_go();
    }
}

/// END, a stop or the close of P, begins and has to wait for WHAT, because of WHY. Fails when END is over first.
async fn begins_to_wait<F: Future>(
    p: &Project,
    mut end: std::pin::Pin<&mut F>,
    what: EndWait,
    why: &str,
) {
    let mut waits = p.end_waits();
    let begun = async {
        tokio::select! {
            biased;
            _ = end.as_mut() => panic!("it was over while {why}"),
            told = waits.wait_for(|w| *w == Some(what)) => drop(told.unwrap()),
        }
    };
    stund::real::timeout(SOON, begun)
        .await
        .unwrap_or_else(|_| panic!("it neither ended nor waited while {why}"));
}

/// Pattern C. A task that is asked to end does so only at the end of its step. The close waits for that, and nobody holds the
/// project after it.
#[test]
fn close_waits_for_the_step_that_tier_2_is_in() {
    let e = Gated::new(SourceKind::Embed, &ident("main"), None);
    on_battery_with(vec![e.clone()], async |p, _| {
        let go = e.hold_a_step();
        p.start_tier2();
        e.until_probes(1).await;
        let mut closing = std::pin::pin!(p.close());
        let why = "tier 2 was in its step";
        begins_to_wait(p, closing.as_mut(), EndWait::Tasks, why).await;
        // every task was asked to end at once: a slow one does not let the others go on
        skuld::wait_until_async("only tier 2 and this handle are left", 5, || async {
            (p.holders() == 2).then_some(())
        })
        .await;
        go.send(()).unwrap();
        closing.await;
        assert_eq!(p.holders(), 1, "only this handle is left");
    });
}

/// Pattern C. The user's stop waits for tier 2's step too, and nothing is asked of the source after it.
#[test]
fn stop_waits_for_the_step_that_tier_2_is_in() {
    let e = Gated::new(SourceKind::Embed, &ident("main"), None);
    on_battery_with(vec![e.clone()], async |p, _| {
        let go = e.hold_a_step();
        p.start_tier2();
        e.until_probes(1).await;
        let mut stopping = std::pin::pin!(p.stop());
        let why = "tier 2 was in its step";
        begins_to_wait(p, stopping.as_mut(), EndWait::Tasks, why).await;
        go.send(()).unwrap();
        stopping.await.unwrap();
        assert_eq!(p.state(), RootState::Stopped);
        p.close().await;
        assert_eq!((e.probes(), e.calls()), (1, 0), "asked after the stop");
    });
}

/// Pattern C. A worktree's job runs on a blocking thread, which no abort ends. The close waits for it, because the job has
/// its turn in tier 1's owner.
#[test]
fn close_waits_for_the_job_of_a_worktree() {
    saman::entry(|b| {
        on_battery_with(Vec::new(), async |p, root| {
            let tree = root.with_file_name("tree");
            let named = tree.to_str().unwrap();
            git(b, root, &["worktree", "add", "-q", "-b", "w", named]);
            // the query that opens the worktree does not wait for its seed
            p.set_gate_wait(Duration::ZERO);
            let hold = LetGo(p.hold_tree_job());
            p.view_for(&tree, false).await.unwrap();
            hold.0.reached(1).await;
            let mut closing = std::pin::pin!(p.close());
            let why = "a worktree's job ran";
            begins_to_wait(p, closing.as_mut(), EndWait::Owners, why).await;
            // the query did not wait for its own listing of the files either, and the close does not wait for a query
            skuld::wait_until_async("only the job and this handle are left", 5, || async {
                (p.holders() == 2).then_some(())
            })
            .await;
            drop(hold);
            closing.await;
            assert_eq!(p.holders(), 1, "only this handle is left");
        });
    })
    .unwrap();
}

/// Pattern C. The project's first pass ends while the close waits for tier 1, and starts the index's merger. The close ends
/// that task too.
#[test]
fn close_ends_a_task_that_the_last_pass_starts() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().drive(async move {
            let (home, state) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let root = repo(b, home.path(), "a", 5, false);
            let (power, permits) = (no_power(), Arc::new(Semaphore::new(1000)));
            let never = Some(urdr::pressure::Limits::never_moved());
            let wiring = (power.as_path(), &permits);
            let p = unread(b, home.path(), state.path(), &root, wiring, never).await;
            let hold = LetGo(p.hold_pass());
            let mut pass = Box::pin(p.refresh_now());
            tokio::select! {
                r = &mut pass => panic!("the pass was not held: {r:?}"),
                () = hold.0.reached(1) => {}
            }
            let mut closing = std::pin::pin!(p.close());
            let why = "a pass ran";
            begins_to_wait(&p, closing.as_mut(), EndWait::Owners, why).await;
            drop(hold);
            let (_, r) = tokio::join!(closing, pass);
            r.unwrap();
            assert_eq!(p.holders(), 1, "only this handle is left");
        })
    })
    .unwrap();
}

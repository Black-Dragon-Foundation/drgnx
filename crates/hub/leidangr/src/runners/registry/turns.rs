//! The changes of one runner, one after the other, and who holds the turn. A change with a bounded wait that did not get
//! its turn leaves the line for good: nothing of it happens later.

use super::{RegError, owner, refused};
use saman::lock;
use saman::ordered::Ordered;
use std::future::Future;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How long a short change waits for a runner's turn: less than the 60 seconds that its caller waits for the answer, so
/// that the answer arrives.
pub(super) const TURN_WITHIN: Duration = Duration::from_secs(45);

const WAITING: u8 = 0;
const STARTED: u8 = 1;
const LEFT: u8 = 2;

/// The line of one runner's changes.
#[derive(Clone)]
pub(super) struct Turns {
    pub(super) ordered: Ordered,
    /// What the change is that runs now, or ran last.
    holder: Arc<Mutex<&'static str>>,
}

impl Turns {
    pub(super) fn new() -> Turns {
        Turns {
            ordered: Ordered::new("runners-registry"),
            holder: Arc::new(Mutex::new("another change")),
        }
    }

    /// CHANGE, which is WHAT in a person's words, in its turn. A change that was queued runs to its end when its caller
    /// is dropped.
    pub(super) async fn run<T: Send + 'static>(
        &self,
        what: &'static str,
        change: impl Future<Output = Result<T, RegError>> + Send + 'static,
    ) -> Result<T, RegError> {
        self.queued(what, Arc::default(), change).await
    }

    /// CHANGE of runner NAME in its turn, or no change at all: when the turn does not come within [`TURN_WITHIN`], the
    /// answer says who holds it.
    pub(super) async fn run_bounded<T: Send + 'static>(
        &self,
        name: &str,
        change: impl Future<Output = Result<T, RegError>> + Send + 'static,
    ) -> Result<T, RegError> {
        let place = Arc::new(AtomicU8::new(WAITING));
        let mut run = std::pin::pin!(self.queued("another change", place.clone(), change));
        tokio::select! {
            done = &mut run => return done,
            () = crate::clock::sleep(TURN_WITHIN) => {}
        }
        // the one step that decides: the change leaves the line, or it has its turn already and is waited for
        if place
            .compare_exchange(WAITING, LEFT, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            let holder = *lock(&self.holder);
            return Err(refused(format!(
                "nothing was changed: {holder} of runner {name} still runs"
            )));
        }
        run.await
    }

    async fn queued<T: Send + 'static>(
        &self,
        what: &'static str,
        place: Arc<AtomicU8>,
        change: impl Future<Output = Result<T, RegError>> + Send + 'static,
    ) -> Result<T, RegError> {
        let holder = self.holder.clone();
        // on the control plane in each step (prevention B): a blocking call in a turn is the plane's fault, the async
        // dial waits off the thread and passes
        let in_turn = saman::plane::marked("runners-registry", async move {
            if place
                .compare_exchange(WAITING, STARTED, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                return None;
            }
            *lock(&holder) = what;
            Some(change.await)
        });
        match self.ordered.run(in_turn).await.map_err(owner)? {
            Some(done) => done,
            // only a change whose caller was answered leaves the line
            None => Err(refused("nothing was changed")),
        }
    }
}

#[cfg(all(test, feature = "test-hooks"))]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    // a short change does not wait past its bound, says who holds the turn, and never happens afterwards
    #[test]
    fn a_change_that_gives_up_its_turn_never_runs() {
        crate::clock::on_virtual(async {
            let tree = saman::tree::Tree::strict("test", saman::tree::Mode::InOrder);
            let turns = Turns::new();
            turns.ordered.start(&tree);
            let (release, held) = tokio::sync::oneshot::channel::<()>();
            let (began, has_begun) = tokio::sync::oneshot::channel::<()>();
            let long = turns.clone();
            let holder = saman::spawn("test:long", async move {
                long.run("the upgrade", async move {
                    began.send(()).expect("heard");
                    held.await.expect("released");
                    Ok(())
                })
                .await
            });
            has_begun.await.expect("the long change runs");
            let ran = Arc::new(AtomicBool::new(false));
            let (short, flag) = (turns.clone(), ran.clone());
            let waits = saman::spawn("test:short", async move {
                short
                    .run_bounded("box", async move {
                        flag.store(true, Ordering::SeqCst);
                        Ok(())
                    })
                    .await
            });
            while saman::ordered::pending() < 2 {
                tokio::task::yield_now().await;
            }
            crate::clock::advance(TURN_WITHIN + Duration::from_secs(1)).await;
            let said = waits.await.expect("the task").expect_err("no turn");
            assert_eq!(
                said.to_string(),
                "nothing was changed: the upgrade of runner box still runs"
            );
            release.send(()).expect("held");
            holder.await.expect("the task").expect("done");
            turns
                .run("another change", async { Ok(()) })
                .await
                .expect("the line goes on");
            assert!(!ran.load(Ordering::SeqCst), "it ran after its answer");
            tree.stop(&saman::Cancel::new()).await;
        })
    }

    // a change that got its turn in time is waited for, however long it takes
    #[test]
    fn a_change_that_has_its_turn_is_waited_for() {
        crate::clock::on_virtual(async {
            let tree = saman::tree::Tree::strict("test", saman::tree::Mode::InOrder);
            let turns = Turns::new();
            turns.ordered.start(&tree);
            let (release, held) = tokio::sync::oneshot::channel::<()>();
            let (began, has_begun) = tokio::sync::oneshot::channel::<()>();
            let short = turns.clone();
            let waits = saman::spawn("test:slow", async move {
                short
                    .run_bounded("box", async move {
                        began.send(()).expect("heard");
                        held.await.expect("released");
                        Ok(7)
                    })
                    .await
            });
            has_begun.await.expect("it runs");
            crate::clock::advance(TURN_WITHIN + Duration::from_secs(1)).await;
            release.send(()).expect("held");
            assert_eq!(waits.await.expect("the task").expect("done"), 7);
            tree.stop(&saman::Cancel::new()).await;
        })
    }
}

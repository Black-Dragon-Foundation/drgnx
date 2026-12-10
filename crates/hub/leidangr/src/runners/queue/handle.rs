//! The handles of a [`Queue`]'s end: [`QueueOwner`], the one that may end it, and [`TestQueue`], a test's.

#[cfg(any(test, feature = "test-support"))]
use super::Mutex;
use super::{Arc, Queue, jb};

/// The one owner of a [`Queue`]: the only way to end it ([`QueueOwner::end`], which consumes the handle). The queue's
/// owner thread holds the queue itself, so no last-handle `Drop` could end it; this handle's `Drop` only reports, and
/// never blocks. Dropped without `end`, it asks the owner thread to stop and logs an error, and in tests (`cfg(test)`
/// or the `test-support` feature) it panics with the queue's name, so a test that leaks a queue fails. Everyone else
/// gets [`QueueOwner::share`], an `Arc<Queue>` that cannot end the queue.
pub struct QueueOwner {
    pub(super) queue: Option<Arc<Queue>>,
}

impl QueueOwner {
    /// The queue, for the code that uses it (never ends it).
    pub fn share(&self) -> Arc<Queue> {
        self.queue
            .clone()
            .unwrap_or_else(|| unreachable!("a queue owner holds its queue until it ends"))
    }

    /// The queue's stop, the one way it ends (it blocks: off the runtime): see [`Queue::end_inner`]'s account in
    /// the owner module. What it gives is the file's end ([`jb::Ended`], what [`Queue::open_after`] takes); none when the
    /// writer did not end.
    pub fn end(mut self, b: &saman::Blocking) -> Option<jb::Ended> {
        self.queue.take()?.end_inner(b)
    }
}

impl std::ops::Deref for QueueOwner {
    type Target = Arc<Queue>;

    fn deref(&self) -> &Arc<Queue> {
        self.queue
            .as_ref()
            .unwrap_or_else(|| unreachable!("a queue owner holds its queue until it ends"))
    }
}

impl Drop for QueueOwner {
    fn drop(&mut self) {
        let Some(q) = self.queue.take() else {
            return;
        };
        q.abandon();
        let name = q.hub_id().to_owned();
        tracing::error!("runners: the queue {name:?} was dropped without `end()`");
        #[cfg(any(test, feature = "test-support"))]
        if !std::thread::panicking() {
            panic!("runners: the queue {name:?} was dropped without `end()`");
        }
    }
}

/// [`Queue::for_test`]'s handle: the one test helper that ends a test's queue. It holds the queue's owner and ends it
/// when the test drops it (this blocks, in tests only), so a test needs no `end` call, and the owner handle inside
/// never reports a leak for it. [`TestQueue::end`] ends it earlier and gives the file's end; the queue can still be
/// read after (its asks are cancelled).
#[cfg(any(test, feature = "test-support"))]
pub struct TestQueue {
    shared: Arc<Queue>,
    owner: Mutex<Option<QueueOwner>>,
}

#[cfg(any(test, feature = "test-support"))]
impl TestQueue {
    pub(super) fn of(owner: QueueOwner) -> TestQueue {
        TestQueue {
            shared: owner.share(),
            owner: Mutex::new(Some(owner)),
        }
    }

    /// The queue's end now ([`QueueOwner::end`]); none the second time.
    pub fn end(&self, b: &saman::Blocking) -> Option<jb::Ended> {
        let owner = saman::lock(&self.owner).take()?;
        owner.end(b)
    }

    /// [`TestQueue::end`] for a test that runs on the runtime: the blocking end runs through the clock's blocking hop.
    pub async fn end_off_runtime(&self) -> Option<jb::Ended> {
        let owner = saman::lock(&self.owner).take()?;
        crate::clock::blocking(move |b| owner.end(b))
            .await
            .ok()
            .flatten()
    }
}

#[cfg(any(test, feature = "test-support"))]
impl std::ops::Deref for TestQueue {
    type Target = Arc<Queue>;

    fn deref(&self) -> &Arc<Queue> {
        &self.shared
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for TestQueue {
    fn drop(&mut self) {
        let Some(owner) = saman::lock(&self.owner).take() else {
            return;
        };
        // a drop never blocks: the end runs on a thread of its own, which the test does not wait for (a test that needs
        // the file free calls `end`)
        annall::done(
            saman::spawn_thread("leidangr-test-queue-end", move |b| drop(owner.end(b))).map(drop),
            "end the test queue",
        );
    }
}

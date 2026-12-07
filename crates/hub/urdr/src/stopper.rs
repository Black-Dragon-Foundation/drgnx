//! A store thread's stop, asked without the runtime: the hub's forced end (docs/develop/hub.md, "The forced end") asks each
//! store owner thread to write what is queued and close, from a thread that has no async worker to spare.
//!
//! [`Stopper::ask`] never blocks and never waits: it queues the stop behind the writes already queued, so nothing queued
//! is lost. When the queue is full the ask is not queued, and the caller asks again; asking twice is harmless.
//! [`Stopper::ended`] says whether the thread has ended.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// See the module. Cheap to clone: one handle per owner.
#[derive(Clone)]
pub struct Stopper {
    ask: Arc<dyn Fn() + Send + Sync>,
    ended: Arc<AtomicBool>,
}

impl Stopper {
    pub(crate) fn new(ask: impl Fn() + Send + Sync + 'static, ended: Arc<AtomicBool>) -> Stopper {
        Stopper {
            ask: Arc::new(ask),
            ended,
        }
    }

    /// Queue the stop behind what is queued; non-blocking.
    pub fn ask(&self) {
        (self.ask)();
    }

    /// Whether the owner thread has ended (its connection is closed).
    pub fn ended(&self) -> bool {
        self.ended.load(Ordering::Acquire)
    }
}

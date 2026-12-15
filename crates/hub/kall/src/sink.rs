//! Where the events go: the editors' connections.

use crate::editors::Editors;
use serde_json::Value;

/// What became of an event sent to one editor by [`Sink::send_lossy`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Sent,
    /// Its queue is backed up: the event was not queued and the connection is kept.
    Dropped,
    /// The connection is gone.
    Gone,
}

/// Where the events go: the editors' connections.
pub trait Sink: Send + Sync {
    /// EVENT with DATA to every editor but EXCEPT.
    fn broadcast(&self, event: &str, data: Value, except: Option<u64>);
    /// EVENT with DATA to connection CONN only.
    fn send(&self, conn: u64, event: &str, data: Value) -> bool;
    /// [`Sink::send`] for a producer whose events can be dropped: a backed-up client costs the event, not its subscription.
    fn send_lossy(&self, conn: u64, event: &str, data: Value) -> Delivery {
        if self.send(conn, event, data) {
            Delivery::Sent
        } else {
            Delivery::Gone
        }
    }
    /// Completes when connection CONN has room again after a [`Delivery::Dropped`]: its queue has moved down (woken by each
    /// write, never by polling), or the connection is gone (the next send says so). A sink that never says `Dropped` never
    /// completes.
    fn room(
        &self,
        _conn: u64,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        Box::pin(std::future::pending())
    }
}

impl Sink for Editors {
    fn room(
        &self,
        conn: u64,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        Box::pin(Editors::room(self, conn))
    }
    fn broadcast(&self, event: &str, data: Value, except: Option<u64>) {
        self.broadcast_except(event, data, except);
    }
    fn send(&self, conn: u64, event: &str, data: Value) -> bool {
        self.send_to(conn, event, data)
    }
    fn send_lossy(&self, conn: u64, event: &str, data: Value) -> Delivery {
        self.send_to_lossy(conn, event, data)
    }
}

//! The hub's change bus (data-flow design §3, §8; docs/develop/bus.md): the one [`straumr::Bus`] the store owners publish
//! to, and each connection's subscription to it (`bus/subscribe`, `bus/unsubscribe`, `bus/heads`).
//!
//! - **One bus, owned here.** The front holds it ([`Hub`]); a store's owner is handed a clone of the [`straumr::Bus`] when it
//!   opens ([`Hub::bus`]), registers its store with the instance and version it read from its file, and publishes from its
//!   `transition`. No owner reaches the bus any other way, and none waits for a subscriber.
//! - **One pump per subscribed connection.** The subscription waits on the bus's wake-up (no timer), and each delivery is
//!   queued to the connection's outbox as a `bus/change` or `bus/resync` event: a slow connection costs its own outbox the
//!   usual limit (it is dropped over 16 MiB), never the owner, and a connection that went away ends its pump.
//! - **Restart.** The rings are memory: a restarted hub's owners register again from their files, and a connection that
//!   resubscribes from its cursors resumes (same instance, same version) or hears one `bus/resync`.

use crate::conn::Outbox;
use runstav::methods::bus::{Heads, Subscribed};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use straumr::{Bus, Cursor, Delivery, Limits, Subscription};

/// The hub's bus and the connections' subscriptions to it.
pub struct Hub {
    bus: Bus,
    /// The runners' registry on the bus: its truth is the hub's memory, so it is a `Volatile` made for this run.
    pub runners: straumr::Volatile,
    /// What the operation list changed.
    pub edits: std::sync::Arc<straumr::Volatile>,
    /// Each subscribed connection's pump; dropping a task ends it.
    pumps: Mutex<HashMap<u64, saman::Task<()>>>,
}

impl Default for Hub {
    fn default() -> Hub {
        Hub::over(Bus::new(Limits::default()))
    }
}

impl Hub {
    /// The hub's connections on BUS: the one the store owners were handed before the front existed (work.db's writer opens
    /// first).
    pub fn over(bus: Bus) -> Hub {
        Hub {
            runners: straumr::Volatile::new(&bus, "runners", urdr::new_instance()),
            edits: std::sync::Arc::new(straumr::Volatile::new(&bus, "edits", urdr::new_instance())),
            bus,
            pumps: Mutex::new(HashMap::new()),
        }
    }

    /// The bus itself: what a store's owner is handed to register and publish on.
    pub fn bus(&self) -> &Bus {
        &self.bus
    }

    /// Connection CONN follows CURSORS from now on, its events queued to OUT; a subscription it had is replaced.
    pub fn subscribe(&self, conn: u64, out: &Arc<Outbox>, cursors: Vec<Cursor>) -> Subscribed {
        let subscription = self.bus.subscribe(cursors.clone());
        let pump = saman::spawn("bus:pump", pump(subscription, out.clone()));
        saman::lock(&self.pumps).insert(conn, pump);
        Subscribed { cursors }
    }

    /// Connection CONN follows nothing from now on.
    pub fn unsubscribe(&self, conn: u64) {
        saman::lock(&self.pumps).remove(&conn);
    }

    /// Every store's newest cursor.
    pub fn heads(&self) -> Heads {
        Heads {
            heads: self.bus.heads(),
        }
    }

    /// Connection CONN is gone: its pump ends.
    pub fn gone(&self, conn: u64) {
        self.unsubscribe(conn);
    }
}

/// The event a delivery is, and its data.
fn event_of(d: &Delivery) -> (&'static str, Value) {
    match d {
        Delivery::Change(c) => ("bus/change", json!(c)),
        Delivery::Resync(r) => ("bus/resync", json!(r)),
    }
}

/// SUBSCRIPTION's deliveries as events on OUT, until the connection is closed.
async fn pump(mut subscription: Subscription, out: Arc<Outbox>) {
    loop {
        let delivery = subscription.next().await;
        let (event, data) = event_of(&delivery);
        let Some(line) = kall::event_line(event, data) else {
            // a line over the limit cannot be sent: the subscriber reads the store at the next resync
            tracing::warn!(event, "a bus delivery was too large to send");
            continue;
        };
        if !out.push(line) {
            return;
        }
    }
}

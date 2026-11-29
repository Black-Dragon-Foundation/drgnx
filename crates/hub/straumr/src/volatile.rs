//! The owner of a store whose truth is the hub's memory (the machines' reports, the runners' list): its instance is made
//! when the hub starts, so a subscriber of an earlier hub resyncs once, and its version counts the changes since.
//!
//! A store with a file takes its version and instance from the file (`urdr::version`); this is for the ones with none.
//! One owner holds one [`Volatile`] and changes it only from its `transition`.

use crate::{Bus, Change, Delta, StoreId};
use std::sync::Mutex;

/// A store kept in memory, owned by one owner, published on a [`Bus`].
pub struct Volatile {
    bus: Bus,
    store: StoreId,
    instance: String,
    /// The version of the last change; held while it is published, so two owners' threads never publish out of order.
    version: Mutex<u64>,
}

impl Volatile {
    /// The owner of STORE on BUS, registered at version 0 of INSTANCE (made for this run of the hub).
    pub fn new(bus: &Bus, store: &str, instance: String) -> Volatile {
        let store = StoreId::from(store);
        bus.register(store.clone(), &instance, 0);
        Volatile {
            bus: bus.clone(),
            store,
            instance,
            version: Mutex::new(0),
        }
    }

    /// One more version: DELTA is published as the change of it, after the owner's state is in place. Never waits for a
    /// subscriber.
    pub fn transition(&self, delta: Delta) {
        let mut version = saman::lock(&self.version);
        *version += 1;
        self.bus.publish(Change::new(
            self.store.clone(),
            self.instance.clone(),
            *version,
            None,
            delta,
        ));
    }
}

//! The changes of the search's own stores (each project's index and its state, the pressure of each store and disk), told to
//! the hub: its bus has them under the same names, so who follows one there sees no difference.

use super::Wire;
use runstav::methods::hub::DISK_FACTS;
use runstav::service::{CHANGE, REGISTER, Register};
use serde_json::json;
use std::collections::BTreeSet;
use straumr::{Bus, Change, Delivery, StoreId};

#[cfg(test)]
mod tests;

/// Tells the other side of WIRE each change on BUS of each store but OTHERS, of those made later too. It ends with its task.
pub async fn tell_stores(bus: &Bus, others: &[&str], wire: &dyn Wire) {
    let mut news = bus.subscribe_all_but(others.iter().map(|name| StoreId::from(*name)));
    // the other side takes a change only of a store that was registered with it
    let mut known: BTreeSet<StoreId> = BTreeSet::new();
    loop {
        match news.next().await {
            Delivery::Change(c) => {
                if known.contains(&c.store) || register(wire, &c, c.version.saturating_sub(1)) {
                    known.insert(c.store.clone());
                    tell(wire, c);
                }
            }
            Delivery::Resync(r) => {
                let last = bus.last(&r.store).filter(|last| {
                    last.version == r.head.version && last.instance_id == r.head.instance_id
                });
                // a fact is what its last change says, so that change goes too
                let registered = match last {
                    Some(last) => {
                        let done = register(wire, &last, last.version.saturating_sub(1));
                        if done {
                            tell(wire, last);
                        }
                        done
                    }
                    None => register_at(wire, &r.store, &r.head.instance_id, r.head.version),
                };
                if registered {
                    known.insert(r.store);
                } else {
                    known.remove(&r.store);
                }
            }
        }
    }
}

/// The name of STORE on the hub's bus. The hub has stores of its own on the same disks, and each side measures by itself, so
/// a disk's fact of this process has a name of its own.
fn name_there(store: &StoreId) -> StoreId {
    match store.0.strip_prefix(DISK_FACTS) {
        Some(disk) => StoreId::from(format!("{DISK_FACTS}index:{disk}").as_str()),
        None => store.clone(),
    }
}

fn register(wire: &dyn Wire, c: &Change, version: u64) -> bool {
    register_at(wire, &c.store, &c.instance_id, version)
}

/// STORE is at VERSION of INSTANCE. False: that was not sent; the store's next change tries it again.
fn register_at(wire: &dyn Wire, store: &StoreId, instance: &str, version: u64) -> bool {
    let said = Register {
        store: name_there(store),
        instance_id: instance.to_owned(),
        version,
    };
    // nobody needs the answer: the lines after this one come after it
    match wire.call(REGISTER, json!(said)) {
        Ok(_) => true,
        Err(e) => {
            tracing::warn!(store = %store.0, "search: the hub is not told of a store: {}", e.message);
            false
        }
    }
}

/// Tells C. One that does not go over the link (its line is too long) still moves the store, so its followers read it anew.
fn tell(wire: &dyn Wire, mut c: Change) {
    let (store, instance, version) = (c.store.clone(), c.instance_id.clone(), c.version);
    // the owner's change as it is, under the name that its store has there
    c.store = name_there(&store);
    if !wire.tell(CHANGE, json!(c)) {
        register_at(wire, &store, &instance, version);
    }
}

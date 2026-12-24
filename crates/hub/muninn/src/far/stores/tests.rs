//! What a hub knows of the stores of its search's process, for each order of a store's start and its changes.
//!
//! test-pattern: plain (A): the wire puts each line on the hub's bus at once, as the hub's end of a link does. A test polls the
//! forwarder until it has nothing left to do; nothing here waits for a time.

use super::tell_stores;
use crate::far::{Reply, Wire};
use runstav::service::{CHANGE, REGISTER, Register};
use runstav::wire::{Error, ErrorCode};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::pin::pin;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Waker};
use straumr::{Bus, Change, Delta, Limits, StoreId, Volatile};

/// The hub's end of the link: it takes a change only of a store that was registered.
struct Hub {
    bus: Bus,
    registered: Mutex<BTreeSet<StoreId>>,
    /// The calls that wait are as many as a link takes.
    full: AtomicBool,
    /// The longest change that goes over the link.
    longest: usize,
}

impl Hub {
    fn new(longest: usize) -> Hub {
        Hub {
            bus: Bus::new(Limits::default()),
            registered: Mutex::default(),
            full: AtomicBool::new(false),
            longest,
        }
    }

    /// The last change of STORE that the hub has, and the version that it has the store at.
    fn knows(&self, store: &str) -> (Option<Delta>, Option<u64>) {
        let store = StoreId::from(store);
        let last = self.bus.last(&store).map(|c| c.delta);
        (last, self.bus.head(&store).map(|h| h.version))
    }
}

impl Wire for Hub {
    fn call(&self, method: &'static str, params: Value) -> Result<Reply, Error> {
        assert_eq!(method, REGISTER);
        if self.full.load(Ordering::SeqCst) {
            return Err(Error::new(ErrorCode::Unavailable, "full"));
        }
        let said: Register = serde_json::from_value(params).unwrap();
        self.bus
            .register(said.store.clone(), &said.instance_id, said.version);
        saman::lock(&self.registered).insert(said.store);
        Ok(Box::pin(std::future::ready(Ok(json!(true)))))
    }

    fn tell(&self, event: &'static str, data: Value) -> bool {
        assert_eq!(event, CHANGE);
        if data.to_string().len() > self.longest {
            return false;
        }
        let change: Change = serde_json::from_value(data).unwrap();
        assert!(
            saman::lock(&self.registered).contains(&change.store),
            "a change of {:?}, which the hub does not know",
            change.store
        );
        self.bus.publish(change);
        true
    }
}

/// SCRIPT, with the forwarder of BUS to HUB; its argument lets the forwarder do all that it can.
fn forwarded(bus: &Bus, others: &[&str], hub: &Hub, script: impl FnOnce(&mut dyn FnMut())) {
    let mut telling = pin!(tell_stores(bus, others, hub));
    let mut run = || {
        let mut cx = Context::from_waker(Waker::noop());
        assert_eq!(telling.as_mut().poll(&mut cx), Poll::Pending);
    };
    script(&mut run);
}

fn keys(key: &str) -> Delta {
    Delta::Settings {
        keys: [key.to_owned()].into(),
    }
}

fn own(bus: &Bus, name: &str) -> Volatile {
    Volatile::new(bus, name, "of-this-run".into())
}

/// Catches: a store that opened before the link, or after it, whose changes the hub never hears of; and a fact (the last
/// change of its store) that was said before the forwarder looked.
#[test]
fn the_hub_has_each_store_of_the_search_with_its_last_change() {
    let (bus, hub) = (Bus::new(Limits::default()), Hub::new(usize::MAX));
    let (early, silent) = (own(&bus, "hrafn-state/a"), own(&bus, "hrafn/quiet"));
    early.transition(keys("one"));
    early.transition(keys("two"));
    forwarded(&bus, &[], &hub, |run| {
        run();
        assert_eq!(hub.knows("hrafn-state/a"), (Some(keys("two")), Some(2)));
        assert_eq!(hub.knows("hrafn/quiet"), (None, Some(0)));

        let late = own(&bus, "hrafn-state/b");
        late.transition(keys("three"));
        run();
        assert_eq!(hub.knows("hrafn-state/b"), (Some(keys("three")), Some(1)));
        silent.transition(keys("four"));
        early.transition(keys("five"));
        run();
        assert_eq!(hub.knows("hrafn/quiet"), (Some(keys("four")), Some(1)));
        assert_eq!(hub.knows("hrafn-state/a"), (Some(keys("five")), Some(3)));
    });
}

/// Catches: a store that the search follows sent back to the hub that owns it.
#[test]
fn a_store_of_the_hub_does_not_come_back_to_it() {
    let (bus, hub) = (Bus::new(Limits::default()), Hub::new(usize::MAX));
    let (hubs, mine) = (own(&bus, "streams"), own(&bus, "hrafn/a"));
    forwarded(&bus, &["streams"], &hub, |run| {
        hubs.transition(keys("one"));
        mine.transition(keys("two"));
        run();
        assert_eq!(hub.knows("streams"), (None, None));
        assert_eq!(hub.knows("hrafn/a"), (Some(keys("two")), Some(1)));
    });
}

/// Catches: the hub's own fact of a disk replaced by the one of its search, or the other way round.
#[test]
fn a_disk_of_the_search_is_a_fact_of_its_own() {
    let (bus, hub) = (Bus::new(Limits::default()), Hub::new(usize::MAX));
    let hubs = own(&hub.bus, "disk-pressure/8:1");
    hubs.transition(keys("the hub's"));
    let disk = own(&bus, "disk-pressure/8:1");
    disk.transition(keys("the search's"));
    forwarded(&bus, &[], &hub, |run| {
        run();
        let (of_hub, of_search) = (
            hub.knows("disk-pressure/8:1"),
            hub.knows("disk-pressure/index:8:1"),
        );
        assert_eq!(of_hub, (Some(keys("the hub's")), Some(1)));
        assert_eq!(of_search, (Some(keys("the search's")), Some(1)));
        assert_eq!(hub.bus.lasts_of("disk-pressure/").len(), 2);
    });
}

/// Catches: a store that the hub never hears of again because the link was full when it opened.
#[test]
fn a_store_that_could_not_be_told_is_told_at_its_next_change() {
    let (bus, hub) = (Bus::new(Limits::default()), Hub::new(usize::MAX));
    let store = own(&bus, "hrafn/a");
    hub.full.store(true, Ordering::SeqCst);
    forwarded(&bus, &[], &hub, |run| {
        run();
        store.transition(keys("one"));
        run();
        assert_eq!(hub.knows("hrafn/a"), (None, None));
        hub.full.store(false, Ordering::SeqCst);
        store.transition(keys("two"));
        run();
        assert_eq!(hub.knows("hrafn/a"), (Some(keys("two")), Some(2)));
    });
}

/// Catches: a change over the limit of a line that is lost, so that a follower reads nothing anew.
#[test]
fn a_change_that_is_too_long_still_moves_its_store() {
    let (bus, hub) = (Bus::new(Limits::default()), Hub::new(400));
    let store = own(&bus, "hrafn/a");
    forwarded(&bus, &[], &hub, |run| {
        store.transition(keys("one"));
        run();
        assert_eq!(hub.knows("hrafn/a").1, Some(1));
        store.transition(keys(&"x".repeat(400)));
        run();
        assert_eq!(hub.knows("hrafn/a").1, Some(2));
        store.transition(keys("three"));
        run();
        assert_eq!(hub.knows("hrafn/a"), (Some(keys("three")), Some(3)));
    });
}

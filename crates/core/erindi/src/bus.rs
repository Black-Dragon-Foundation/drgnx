//! The stores the editor follows on the hub's change bus, and its place in each (the heads).
//!
//! A store's head is live state with one writer: the I/O task, through [`Follow::apply`]. A change moves the cursor; a
//! resync sets it to the head the hub names and adds one to `resyncs`. The heads are one `watch` value, the only copy: the
//! writer changes it, a reader reads it. A burst of changes wakes a reader once, and the reader reads the store at the
//! newest version (nothing is kept per change, so a burst costs one read).
//!
//! After a redial the cursors are sent again, so the hub resumes from where the editor was, or says with one resync that
//! it cannot. Nothing of an old instance is applied once a cursor is of the new one. A new editor starts at
//! [`Cursor::start`]: its first delivery is one resync to the head.

use runstav::methods::bus::SubscribeParams;
use std::collections::{BTreeMap, BTreeSet};
use straumr::{Cursor, Delivery, StoreId};
use tokio::sync::{mpsc, watch};

/// A store's place on the bus: the cursor, and how many resyncs the hub sent (a count that a reader may compare: a
/// resync is never lost in a coalesce).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Head {
    pub cursor: Cursor,
    pub resyncs: u64,
}

/// Every followed store's head: the one store of the follow state.
pub(crate) type HeadMap = BTreeMap<StoreId, Head>;

/// One follower: the stores it asked for and where its deliveries go.
struct Follower {
    stores: BTreeSet<StoreId>,
    tx: mpsc::UnboundedSender<Delivery>,
}

pub(crate) struct Follow {
    heads: watch::Sender<HeadMap>,
    followers: Vec<Follower>,
}

impl Default for Follow {
    fn default() -> Follow {
        Follow::new(watch::channel(HeadMap::new()).0)
    }
}

impl Follow {
    pub(crate) fn new(heads: watch::Sender<HeadMap>) -> Follow {
        Follow {
            heads,
            followers: Vec::new(),
        }
    }

    /// STORES followed from now on. A store not seen yet starts at [`Cursor::start`]. True when a store is new (the
    /// subscription must be sent again).
    pub(crate) fn track(&mut self, stores: &[StoreId]) -> bool {
        self.heads.send_if_modified(|m| {
            let mut new = false;
            for s in stores {
                if !m.contains_key(s) {
                    m.insert(
                        s.clone(),
                        Head {
                            cursor: Cursor::start(s.clone()),
                            resyncs: 0,
                        },
                    );
                    new = true;
                }
            }
            new
        })
    }

    /// STORES followed from now on, their deliveries to TX. True when a store is new.
    pub(crate) fn add(&mut self, stores: &[StoreId], tx: mpsc::UnboundedSender<Delivery>) -> bool {
        let new = self.track(stores);
        self.followers.push(Follower {
            stores: stores.iter().cloned().collect(),
            tx,
        });
        new
    }

    /// The subscription as `bus/subscribe` takes it: every cursor as it stands. None with nothing followed.
    pub(crate) fn subscription(&self) -> Option<SubscribeParams> {
        let heads = self.heads.borrow();
        if heads.is_empty() {
            return None;
        }
        Some(SubscribeParams {
            cursors: heads.values().map(|h| h.cursor.clone()).collect(),
        })
    }

    /// A delivery from the hub: passed to the followers of its store, and the head moved. A change that is not newer
    /// than the cursor, or is of another instance than the cursor's, is dropped (the hub sends a resync for that).
    /// Returns whether it was applied.
    pub(crate) fn apply(&mut self, d: Delivery) -> bool {
        let store = match &d {
            Delivery::Change(c) => c.store.clone(),
            Delivery::Resync(r) => r.store.clone(),
        };
        let applied = self.heads.send_if_modified(|m| {
            let Some(head) = m.get_mut(&store) else {
                return false;
            };
            match &d {
                Delivery::Change(c) => {
                    let cur = &mut head.cursor;
                    if !cur.instance_id.is_empty() && cur.instance_id != c.instance_id {
                        return false;
                    }
                    if cur.instance_id == c.instance_id && c.version <= cur.version {
                        return false;
                    }
                    cur.instance_id.clone_from(&c.instance_id);
                    cur.version = c.version;
                }
                Delivery::Resync(r) => {
                    head.cursor = r.head.clone();
                    head.resyncs += 1;
                }
            }
            true
        });
        if !applied {
            return false;
        }
        self.followers.retain(|f| {
            if !f.stores.contains(&store) {
                return true;
            }
            f.tx.send(d.clone()).is_ok()
        });
        true
    }

    #[cfg(test)]
    pub(crate) fn head(&self, store: &str) -> Option<Head> {
        self.heads.borrow().get(&StoreId::from(store)).cloned()
    }
}

/// A reader of some stores' heads (`Hub::heads`). It wakes once for a burst of changes, and what it reads is the newest
/// head of each store; a store that the hub has not delivered anything for is not in the map.
pub struct Heads {
    rx: watch::Receiver<HeadMap>,
    stores: Vec<StoreId>,
    seen: BTreeMap<StoreId, Head>,
}

impl Heads {
    pub(crate) fn new(rx: watch::Receiver<HeadMap>, stores: Vec<StoreId>) -> Heads {
        Heads {
            rx,
            stores,
            seen: BTreeMap::new(),
        }
    }

    /// The heads of the followed stores now: only a store that had a delivery (its cursor is not the start's).
    fn view(&mut self) -> BTreeMap<StoreId, Head> {
        let all = self.rx.borrow_and_update();
        self.stores
            .iter()
            .filter_map(|s| {
                let h = all.get(s)?;
                (!h.cursor.instance_id.is_empty()).then(|| (s.clone(), h.clone()))
            })
            .collect()
    }

    /// Waits until a head differs from the last one returned, then returns the newest heads: one return for a burst of
    /// changes. `Unavailable` when the link ended.
    pub async fn changed(&mut self) -> villa::Result<BTreeMap<StoreId, Head>> {
        loop {
            let now = self.view();
            if now != self.seen {
                self.seen.clone_from(&now);
                return Ok(now);
            }
            self.rx
                .changed()
                .await
                .map_err(|_| villa::Error::unavailable("the hub link ended"))?;
        }
    }

    /// The newest heads when one differs from the last one returned (this call does not wait), else None.
    pub fn latest(&mut self) -> Option<BTreeMap<StoreId, Head>> {
        let now = self.view();
        if now == self.seen {
            return None;
        }
        self.seen.clone_from(&now);
        Some(now)
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (memory only).
    use super::*;
    use proptest::prelude::*;
    use straumr::{Change, Delta, Reason, Resync};

    fn change(store: &str, instance: &str, version: u64) -> Delivery {
        Delivery::Change(Change::new(
            StoreId::from(store),
            instance.to_owned(),
            version,
            None,
            Delta::Snapshot,
        ))
    }

    fn resync(store: &str, instance: &str, version: u64, reason: Reason) -> Delivery {
        Delivery::Resync(Resync {
            store: StoreId::from(store),
            reason,
            head: Cursor {
                store: StoreId::from(store),
                instance_id: instance.to_owned(),
                version,
            },
        })
    }

    fn cursor_of(f: &Follow, store: &str) -> Cursor {
        f.head(store).unwrap().cursor
    }

    #[test]
    fn a_new_store_starts_at_the_start_cursor_and_the_subscription_names_each() {
        let mut f = Follow::default();
        assert!(f.subscription().is_none());
        let (tx, _rx) = mpsc::unbounded_channel();
        assert!(f.add(&[StoreId::from("settings"), StoreId::from("records")], tx));
        let (tx, _rx2) = mpsc::unbounded_channel();
        assert!(
            !f.add(&[StoreId::from("settings")], tx),
            "a store already followed is not new"
        );
        let s = f.subscription().unwrap();
        assert_eq!(s.cursors.len(), 2);
        assert!(
            s.cursors
                .iter()
                .all(|c| c.instance_id.is_empty() && c.version == 0)
        );
    }

    #[test]
    fn an_instance_change_is_one_resync_and_nothing_old_is_applied() {
        let mut f = Follow::default();
        let (tx, mut rx) = mpsc::unbounded_channel();
        f.add(&[StoreId::from("settings")], tx);
        // the first delivery of a new subscriber: a resync to the head
        assert!(f.apply(resync("settings", "old", 5, Reason::InstanceChanged)));
        assert!(f.apply(change("settings", "old", 6)));
        assert_eq!(cursor_of(&f, "settings").version, 6);
        // the hub's file was made again: one resync, and the cursor is of the new instance
        assert!(f.apply(resync("settings", "new", 1, Reason::InstanceChanged)));
        assert_eq!(cursor_of(&f, "settings").instance_id, "new");
        // a straggler of the old instance, and a repeat: neither is applied
        assert!(!f.apply(change("settings", "old", 7)));
        assert!(f.apply(change("settings", "new", 2)));
        assert!(!f.apply(change("settings", "new", 2)), "a repeat");
        assert!(!f.apply(change("settings", "new", 1)), "an older one");
        let mut seen = Vec::new();
        while let Ok(d) = rx.try_recv() {
            seen.push(match d {
                Delivery::Change(c) => format!("change {} {}", c.instance_id, c.version),
                Delivery::Resync(r) => format!("resync {} {}", r.head.instance_id, r.head.version),
            });
        }
        assert_eq!(
            seen,
            [
                "resync old 5",
                "change old 6",
                "resync new 1",
                "change new 2"
            ]
        );
    }

    #[test]
    fn a_store_nobody_follows_is_not_applied() {
        let mut f = Follow::default();
        let (tx, mut rx) = mpsc::unbounded_channel();
        f.add(&[StoreId::from("settings")], tx);
        assert!(!f.apply(change("records", "i", 1)));
        assert!(rx.try_recv().is_err());
    }

    /// One random delivery or redial of the model's run.
    #[derive(Clone, Debug)]
    enum Op {
        /// A change of instance I (0..2) at version V.
        Change(u8, u64),
        /// A resync to instance I at version V.
        Resync(u8, u64),
        /// A redial: the subscription is read again.
        Redial,
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            (0u8..2, 1u64..20).prop_map(|(i, v)| Op::Change(i, v)),
            (0u8..3, 1u64..20).prop_map(|(i, v)| Op::Resync(i, v)),
            Just(Op::Redial),
        ]
    }

    proptest! {
        #[test]
        fn follow_heads_over_random_deliveries_and_redials(ops in proptest::collection::vec(op(), 0..120)) {
            let mut f = Follow::default();
            f.track(&[StoreId::from("s")]);
            // the model: the instance, the version and the resync count
            let (mut inst, mut ver, mut resyncs) = (String::new(), 0u64, 0u64);
            for op in ops {
                match op {
                    Op::Change(i, v) => {
                        let name = format!("i{i}");
                        let applied = f.apply(change("s", &name, v));
                        let model = (inst.is_empty() || inst == name) && !(inst == name && v <= ver);
                        prop_assert_eq!(applied, model);
                        if model {
                            (inst, ver) = (name, v);
                        }
                    }
                    Op::Resync(i, v) => {
                        // a resync names a head that is not behind the instance it is in
                        let name = format!("i{i}");
                        if inst == name && v < ver {
                            continue;
                        }
                        prop_assert!(f.apply(resync("s", &name, v, Reason::InstanceChanged)));
                        (inst, ver) = (name, v);
                        resyncs += 1;
                    }
                    Op::Redial => {
                        let sub = f.subscription().unwrap();
                        prop_assert_eq!(sub.cursors.len(), 1);
                        prop_assert_eq!(&sub.cursors[0].instance_id, &inst, "the redial resumes where the editor was");
                        prop_assert_eq!(sub.cursors[0].version, ver);
                    }
                }
                let h = f.head("s").unwrap();
                prop_assert_eq!(&h.cursor.instance_id, &inst);
                prop_assert_eq!(h.cursor.version, ver, "a cursor never moves back within an instance");
                prop_assert_eq!(h.resyncs, resyncs, "resyncs is the model's count");
            }
        }
    }
}

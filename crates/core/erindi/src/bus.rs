//! The stores the editor follows on the hub's change bus, and its place in each (the cursors).
//!
//! The cursors are live state with one writer: the I/O task, through [`Follow::apply`]. A change moves a cursor; a resync
//! sets it to the head the hub names. After a redial the cursors are sent again, so the hub resumes from where the editor
//! was, or says with one resync that it cannot. Nothing of an old instance is applied once a cursor is of the new one.

use runstav::methods::bus::SubscribeParams;
use std::collections::{BTreeMap, BTreeSet};
use straumr::{Cursor, Delivery, StoreId};
use tokio::sync::mpsc;

/// One follower: the stores it asked for and where its deliveries go.
struct Follower {
    stores: BTreeSet<StoreId>,
    tx: mpsc::UnboundedSender<Delivery>,
}

#[derive(Default)]
pub(crate) struct Follow {
    cursors: BTreeMap<StoreId, Cursor>,
    followers: Vec<Follower>,
}

impl Follow {
    /// STORES followed from now on, their deliveries to TX. A store not seen yet starts at [`Cursor::start`]. True when a
    /// store is new (the subscription must be sent again).
    pub(crate) fn add(&mut self, stores: &[StoreId], tx: mpsc::UnboundedSender<Delivery>) -> bool {
        let mut new = false;
        for s in stores {
            if !self.cursors.contains_key(s) {
                self.cursors.insert(s.clone(), Cursor::start(s.clone()));
                new = true;
            }
        }
        self.followers.push(Follower {
            stores: stores.iter().cloned().collect(),
            tx,
        });
        new
    }

    /// The subscription as `bus/subscribe` takes it: every cursor as it stands. None with nothing followed.
    pub(crate) fn subscription(&self) -> Option<SubscribeParams> {
        if self.cursors.is_empty() {
            return None;
        }
        Some(SubscribeParams {
            cursors: self.cursors.values().cloned().collect(),
        })
    }

    /// A delivery from the hub: passed to the followers of its store, and the cursor moved. A change that is not newer
    /// than the cursor, or is of another instance than the cursor's, is dropped (the hub sends a resync for that).
    /// Returns whether it was applied.
    pub(crate) fn apply(&mut self, d: Delivery) -> bool {
        let store = match &d {
            Delivery::Change(c) => c.store.clone(),
            Delivery::Resync(r) => r.store.clone(),
        };
        let Some(cur) = self.cursors.get_mut(&store) else {
            return false;
        };
        match &d {
            Delivery::Change(c) => {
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
                *cur = r.head.clone();
            }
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
    pub(crate) fn cursor(&self, store: &str) -> Option<&Cursor> {
        self.cursors.get(&StoreId::from(store))
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (memory only).
    use super::*;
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
        assert_eq!(f.cursor("settings").unwrap().version, 6);
        // the hub's file was made again: one resync, and the cursor is of the new instance
        assert!(f.apply(resync("settings", "new", 1, Reason::InstanceChanged)));
        assert_eq!(f.cursor("settings").unwrap().instance_id, "new");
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
}

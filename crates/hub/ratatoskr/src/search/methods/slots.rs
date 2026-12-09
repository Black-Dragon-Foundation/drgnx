//! One slot per project: what a project's open holds while it runs, so that one project's open never stops another
//! project's call.

use std::collections::HashMap;
use std::sync::Arc;

/// One project's place: empty until its open ends. The lock is held for the whole open, close or delete of that one
/// project.
pub(super) type Slot<T> = tokio::sync::Mutex<Option<T>>;

/// The slots by project id. The map's lock is held only to find or insert a slot, never across an await of a project's
/// work.
pub(super) struct Slots<T> {
    map: tokio::sync::Mutex<HashMap<String, Arc<Slot<T>>>>,
}

impl<T> Default for Slots<T> {
    fn default() -> Self {
        Slots {
            map: tokio::sync::Mutex::new(HashMap::new()),
        }
    }
}

impl<T> Slots<T> {
    /// The slot of project ID (made empty when there is none).
    pub(super) async fn slot(&self, id: &str) -> Arc<Slot<T>> {
        self.map
            .lock()
            .await
            .entry(id.to_owned())
            .or_default()
            .clone()
    }

    /// The slot of project ID, none when it has none or while another call holds the map.
    pub(super) fn find(&self, id: &str) -> Option<Arc<Slot<T>>> {
        self.map.try_lock().ok()?.get(id).cloned()
    }

    /// Every slot now.
    pub(super) async fn all(&self) -> Vec<Arc<Slot<T>>> {
        self.map.lock().await.values().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (memory only).
    use super::*;

    /// A project's open holds its own slot for as long as it runs. The call for another project, the walk over every
    /// slot and the find of the one that opens all answer meanwhile.
    #[test]
    fn one_projects_open_does_not_hold_another() {
        saman::block_on_current(async {
            let slots: Slots<u32> = Slots::default();
            let a = slots.slot("a").await;
            let opening = a.lock().await;
            let b = slots.slot("b").await;
            assert!(
                b.try_lock().is_ok(),
                "the slot of another project is free while a opens"
            );
            assert!(!Arc::ptr_eq(&a, &b), "a slot for each project");
            assert!(
                Arc::ptr_eq(&slots.slot("a").await, &a),
                "the same one for the same id"
            );
            assert_eq!(slots.all().await.len(), 2);
            assert!(slots.find("a").is_some_and(|s| Arc::ptr_eq(&s, &a)));
            assert!(slots.find("c").is_none(), "an id never asked has none");
            drop(opening);
        });
    }
}

//! The hub removes only what it may remove, and it looks again at the removal.

use forseti::disk::{DiskItem, DiskSource};
use leidangr::port::{DiskOutcome, DiskRemoved, hub};
use serde_json::json;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

/// A source with a pinned item `kept`, an item in use `open`, and one that may go, `old`.
#[derive(Default)]
struct Source {
    removed: Mutex<Vec<String>>,
}

impl DiskSource for Source {
    fn name(&self) -> &'static str {
        "recordings"
    }
    fn items(&self, _: &saman::Blocking, _: u64) -> villa::Result<Vec<DiskItem>> {
        Ok(Vec::new())
    }
    fn live(&self, _: &saman::Blocking, id: &str) -> bool {
        id == "kept"
    }
    fn remove(&self, _: &saman::Blocking, id: &str) -> villa::Result<u64> {
        saman::lock(&self.removed).push(id.to_string());
        Ok(7)
    }
    fn active(&self, _: &saman::Blocking) -> BTreeSet<String> {
        BTreeSet::from(["open".to_string()])
    }
}

#[test]
fn the_hub_looks_again_before_it_removes_an_item() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let front = Arc::new(crate::runner::graph_plan_tests::front(dir.path()).await);
        let source = Arc::new(Source::default());
        saman::lock(&front.disk_sources).push(source.clone());
        let handler = crate::runners_port::handler(front.clone(), Default::default());
        let params = json!({"source": "recordings", "ids": ["kept", "open", "old"]});
        let served = handler
            .clone()
            .call(hub::DISK_REMOVE.into(), params, None)
            .await
            .expect("answered");
        let outcomes: Vec<DiskRemoved> = serde_json::from_value(served.result).unwrap();
        let said: Vec<(&str, &DiskOutcome)> = outcomes
            .iter()
            .map(|o| (o.id.as_str(), &o.outcome))
            .collect();
        assert_eq!(
            said,
            [
                ("kept", &DiskOutcome::InUse),
                ("open", &DiskOutcome::InUse),
                ("old", &DiskOutcome::Removed { bytes: 7 }),
            ]
        );
        assert_eq!(*saman::lock(&source.removed), ["old"]);
        // a source that the hub does not have is no empty source
        let unknown = handler
            .clone()
            .call(
                hub::DISK_ITEMS.into(),
                json!({"source": "models", "now": 0, "from": 0}),
                None,
            )
            .await;
        assert!(
            unknown.is_err(),
            "{unknown:?}",
            unknown = unknown.map(|s| s.result)
        );
        drop(handler);
        front.end(&saman::Cancel::new()).await;
    })
}

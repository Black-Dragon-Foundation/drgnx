//! The recorded debug runs on the disk engine (runner disk spec §12): each run (`<state>/debug/runs/<id>.drun` with its
//! index and record) is one item of kind `debug-run`, id `debug-run/<run id>`, owner the run's project root.
//!
//! Which runs the engine never plans is the recorder's to say ([`skyggna::record::Records::kept_ids`]: a run being
//! recorded, one with no recorded end, a pinned one, one whose task is open): they are the pass's active pins. The
//! engine decides the rest by the policy (`disk.kinds.debug-run`: `max-age`, and `max` for the bytes all runs use).

use std::collections::BTreeSet;
use std::sync::{Arc, Weak};
use std::time::Duration;

use forseti::JobTrust;
use forseti::disk::{DiskItem, ItemKind};
use leidangr::runners::disk::DiskSource;

use crate::front::Front;

/// The id of run RUN as an item.
fn item_id(run: &str) -> String {
    format!("debug-run/{run}")
}

/// How long the pass waits for the recorder to say which runs it keeps. A pass that gets no answer plans no run.
const KEPT_WAIT: Duration = Duration::from_secs(5);

/// The `debug-runs` source.
pub struct RunsSource {
    front: Weak<Front>,
}

impl RunsSource {
    /// The source of the recorded runs of the hub behind FRONT.
    pub fn new(front: &Arc<Front>) -> RunsSource {
        RunsSource {
            front: Arc::downgrade(front),
        }
    }

    /// The recorder, once the hub's debugger is bound.
    fn records(&self) -> Option<Arc<crate::debug::record::Records>> {
        let front = self.front.upgrade()?;
        front.debug.debug().ok()?.records()
    }
}

impl DiskSource for RunsSource {
    fn name(&self) -> &'static str {
        "debug-runs"
    }

    fn items(&self, b: &saman::Blocking, _now: u64) -> villa::Result<Vec<DiskItem>> {
        let Some(records) = self.records() else {
            return Ok(Vec::new());
        };
        Ok(records
            .list(b, "")
            .into_iter()
            .map(|m| {
                let used = m.ended.unwrap_or(m.started).max(0.0) as u64;
                DiskItem {
                    id: item_id(&m.id),
                    kind: ItemKind::DebugRun,
                    owner: m.root.clone(),
                    machine: String::new(),
                    bytes: m.size,
                    last_used: used,
                    created: m.started.max(0.0) as u64,
                    name: None,
                    budget_bytes: None,
                    shared: 0,
                    family: None,
                    sizing: Default::default(),
                    trust: JobTrust::Private,
                }
            })
            .collect())
    }

    fn live(&self, _b: &saman::Blocking, _id: &str) -> bool {
        // the recorder's kept runs reach the pass as active pins ([`DiskSource::active`])
        false
    }

    fn active(&self, b: &saman::Blocking) -> BTreeSet<String> {
        let Some(records) = self.records() else {
            return BTreeSet::new();
        };
        // the pass runs on the queue's owner thread, which no runtime owns: the question runs on one of its own
        let asked = records.clone();
        let kept = saman::apart(b, "debug:kept-runs", async move {
            crate::clock::timeout(KEPT_WAIT, asked.kept_ids()).await
        });
        match kept {
            Ok(Ok(ids)) => ids.iter().map(|id| item_id(id)).collect(),
            // no answer: no run is planned this time
            Ok(Err(_)) | Err(_) => records.list(b, "").iter().map(|m| item_id(&m.id)).collect(),
        }
    }

    fn remove(&self, b: &saman::Blocking, id: &str) -> villa::Result<u64> {
        let (Some(run), Some(records)) = (id.strip_prefix("debug-run/"), self.records()) else {
            return Err(villa::Error::refused(format!("{id}: not a recorded run")));
        };
        if records.is_recording(run) {
            return Err(villa::Error::refused(format!("{id}: it is being recorded")));
        }
        records.remove_run(b, run)
    }
}

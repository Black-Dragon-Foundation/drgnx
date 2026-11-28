//! What the store's tests build jobs and stores from.

use super::phase::{Class, Job, Kind, Phase, Refusal, Why};
use super::store::{ArtifactRow, Store};
use super::transition::Ctx;
use crate::runners::queue::{Placement, blank_spec};
use forseti::{Priority, WaitReason};
use std::path::Path;

/// `jobs.wait-limit` in the tests: an hour.
pub const LIMIT_S: u64 = 3600;

pub fn ctx(now: u64) -> Ctx {
    Ctx {
        now,
        wait_limit_s: LIMIT_S,
        stop_wait_s: 30,
    }
}

/// Command job ID, ready (new) since 100, needing NEEDS.
pub fn job(id: &str, needs: &[&str]) -> Job {
    let mut spec = blank_spec(id);
    spec.command = vec!["make".into(), id.into()];
    spec.needs = needs
        .iter()
        .map(|n| forseti::JobId(n.to_string()))
        .collect();
    Job {
        id: id.into(),
        kind: Kind::Command,
        session: None,
        own: Priority::P3,
        submitted: 100,
        spec,
        place: Placement::default(),
        pending: serde_json::Value::Null,
        input: None,
        builds: None,
        shared_why: None,
        placed_why: None,
        attempt: 0,
        phase: Phase::Ready {
            why: Why::New(None),
            since: 100,
            deadline: Some(100 + LIMIT_S),
        },
    }
}

/// Build job ID of artifact KEY, and the artifact's row.
pub fn build(id: &str, key: &str) -> (Job, ArtifactRow) {
    let mut j = job(id, &[]);
    j.kind = Kind::Build;
    j.builds = Some(key.into());
    let row = ArtifactRow {
        key: key.into(),
        role: j.spec.role,
        project: String::new(),
        kind: "image".into(),
        use_: "image".into(),
        size: 0,
        builder: id.into(),
        evicted_on: Default::default(),
        pins: Default::default(),
        last_used: 100,
    };
    (j, row)
}

/// Job ID that uses the artifacts KEYS.
pub fn consumer(id: &str, keys: &[&str]) -> Job {
    let mut j = job(id, &[]);
    j.spec.artifacts = keys
        .iter()
        .map(|k| forseti::ArtifactUse {
            name: format!("a-{k}"),
            kind: "image".into(),
            use_: "image".into(),
            key: forseti::artifact::ArtifactKey(k.to_string()),
            route: None,
            build: None,
        })
        .collect();
    j
}

pub fn refusal(machine: &str, reason: WaitReason, class: Class) -> Refusal {
    Refusal {
        machine: machine.into(),
        reason,
        class,
        last_seen: None,
    }
}

/// The store on a new `runtime.db` in DIR, every migration run.
pub fn store(dir: &Path) -> Store {
    Store::open(&dir.join("runtime.db")).unwrap()
}

/// The store on DIR's `runtime.db` opened again: what a restarted hub reads.
pub fn reload(dir: &Path) -> Store {
    Store::open(&dir.join("runtime.db")).unwrap()
}

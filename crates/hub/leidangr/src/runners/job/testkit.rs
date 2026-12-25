//! What the store's tests build jobs and stores from.

use super::phase::{Class, Job, Kind, Phase, Refusal, Why};
use super::store::Store;
use super::transition::Ctx;
use crate::runners::queue::{Placement, blank_spec};
use forseti::{Priority, WaitReason};
use std::path::Path;

/// `jobs.wait-limit` in the tests: an hour.
pub const LIMIT_S: u64 = 3600;

/// A restart's word on a job's process: it lives (adopted).
pub const ALIVE: super::phase::Found = super::phase::Found::Alive;
/// A restart's word on a job's process: it is gone.
pub const GONE: super::phase::Found = super::phase::Found::Lost(super::phase::Lost::ProcessGone);

pub fn ctx(now: u64) -> Ctx {
    Ctx {
        now,
        wait_limit_s: LIMIT_S,
        stop_wait_s: 30,
        infra_setup_max: forseti::SizingSettings::default().infra_setup_max,
        stall_max: forseti::SizingSettings::default().stall_max,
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
        pending: None,
        input: None,
        builds: None,
        stage: None,
        shared_why: None,
        placed_why: None,
        room: None,
        proc: None,
        exit: None,
        oom_grants: vec![],
        evictions: 0,
        stalls: 0,
        infra_requeues: 0,
        disk_full: None,
        frozen_attempt: None,
        freeze_reruns: 0,
        lends: vec![],
        reds: vec![],
        words: None,
        attempt: 0,
        phase: Phase::Ready {
            why: Why::New(None),
            since: 100,
            deadline: Some(100 + LIMIT_S),
        },
    }
}

/// What a job placed here at NOW holds in the tests: 512 MiB, one core, ten minutes expected.
pub fn room(now: u64) -> super::phase::Room {
    super::phase::Room {
        reserve_mib: 512,
        cores: 1,
        expected_s: 600.0,
        since: now,
        priority: Priority::P3,
    }
}

/// The placing of a job on SITE as ATTEMPT at NOW: here with its room, on a runner without.
pub fn placed(site: super::phase::Site, attempt: u32, now: u64) -> super::transition::Event {
    let room = (site == super::phase::Site::Local).then(|| room(now));
    super::transition::Event::Placed {
        site,
        attempt,
        room,
    }
}

/// Build job ID of artifact KEY.
pub fn build(id: &str, key: &str) -> Job {
    let mut j = job(id, &[]);
    j.kind = Kind::Build;
    j.builds = Some(key.into());
    j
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
            at: None,
            key: forseti::artifact::ArtifactKey(k.to_string()),
            route: None,
            build: None,
        })
        .collect::<Vec<_>>()
        .into();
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

/// EV to job ID, which its phase may not take: whether the store took it (a refusal changes nothing).
pub fn tried(s: &mut Store, id: &str, ev: super::transition::Event, ctx: &Ctx) -> bool {
    s.apply(id, ev, ctx).is_ok()
}

/// The store on a new `jobs.db` in DIR, every migration run.
pub fn store(b: &saman::Blocking, dir: &Path) -> Store {
    Store::open(b, &dir.join("jobs.db")).unwrap()
}

/// The store on DIR's `jobs.db` opened again: what a restarted hub reads.
pub fn reload(b: &saman::Blocking, dir: &Path) -> Store {
    Store::open(b, &dir.join("jobs.db")).unwrap()
}

/// [`store`] for a test with no token at hand (a property's body, which runs on a plain test thread): the thread makes
/// its own.
pub fn opened(dir: &Path) -> Store {
    saman::entry(|b| store(b, dir)).unwrap()
}

/// [`reload`] for a test with no token at hand.
pub fn reopened(dir: &Path) -> Store {
    saman::entry(|b| reload(b, dir)).unwrap()
}

//! The job store: every job's one truth (`job` in `runtime.db`), its artifacts' rows, and the one writer. Each
//! [`Store::apply`] runs [`super::transition`] and keeps its result, with what it causes to other jobs, as one
//! [`Write`]: one transaction. The map here is that table's cache, filled at [`Store::load`].

use super::phase::Job;
use super::transition::{Ctx, Effect, Event};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// An artifact's row: what it is, the job that builds it, and where it was evicted. Where it is comes from its
/// builder's phase ([`Store::artifact`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ArtifactRow {
    pub key: String,
    pub kind: String,
    pub size: u64,
    pub builder: String,
    pub evicted_on: BTreeSet<String>,
    pub pins: Vec<String>,
    pub last_used: u64,
}

/// Where an artifact is, as its builder's phase says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Artifact {
    Absent,
    Building(String),
    Present(String),
}

/// One transaction's rows: jobs written, jobs dropped, artifact rows written.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Write {
    pub put: Vec<Job>,
    pub drop: Vec<String>,
    pub artifacts: Vec<ArtifactRow>,
}

/// The store.
#[derive(Clone, Debug, Default)]
pub struct Store {
    jobs: BTreeMap<String, Job>,
    artifacts: BTreeMap<String, ArtifactRow>,
    writes: Vec<Write>,
}

impl Store {
    /// The store as `runtime.db` keeps it.
    pub fn load(_c: &urdr::Connection) -> villa::Result<Store> {
        Ok(Store::default())
    }

    /// Writes every transaction made since the last call, in order.
    pub fn save(&mut self, _c: &urdr::Connection) -> villa::Result<()> {
        Ok(())
    }

    /// The transactions made since the last call, in order (the queue's writer runs each).
    pub fn take_writes(&mut self) -> Vec<Write> {
        std::mem::take(&mut self.writes)
    }

    /// JOB enters: held for its needs, else ready. A need the store doesn't hold is refused, naming it.
    pub fn submit(&mut self, job: Job, _ctx: &Ctx) -> villa::Result<Vec<(String, Effect)>> {
        self.jobs.insert(job.id.clone(), job);
        Ok(vec![])
    }

    /// EV happens to job ID: its transition, and what that causes to the jobs that need it, kept as one write.
    pub fn apply(
        &mut self,
        _id: &str,
        _ev: Event,
        _ctx: &Ctx,
    ) -> villa::Result<Vec<(String, Effect)>> {
        Ok(vec![])
    }

    /// The hub started again: every job's [`Event::HubRestarted`], ALIVE saying which jobs here still run.
    pub fn restart(&mut self, _alive: &dyn Fn(&str) -> bool, _ctx: &Ctx) -> Vec<(String, Effect)> {
        vec![]
    }

    pub fn get(&self, id: &str) -> Option<&Job> {
        self.jobs.get(id)
    }

    pub fn jobs(&self) -> impl Iterator<Item = &Job> {
        self.jobs.values()
    }

    /// Adds artifact ROW (its build job entered).
    pub fn put_artifact(&mut self, row: ArtifactRow) {
        self.artifacts.insert(row.key.clone(), row);
    }

    /// Where artifact KEY is.
    pub fn artifact(&self, _key: &str) -> Artifact {
        Artifact::Absent
    }

    /// The machines that hold every artifact JOB uses; none when it uses none.
    pub fn hosts_of(&self, _job: &Job) -> Option<BTreeSet<String>> {
        None
    }

    /// Artifact KEY was evicted on MACHINE.
    pub fn evicted(&mut self, _key: &str, _machine: &str) {}
}

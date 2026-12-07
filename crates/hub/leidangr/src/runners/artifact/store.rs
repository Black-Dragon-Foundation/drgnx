//! The artifact tables of `runtime.db` (artifact placement spec §5.2) and their one writer: `artifact`, one row per
//! `(project, key, variant)`, and `artifact_copy`, one row per copy on a machine with its [`CopyState`] as one body.
//! [`apply`] runs [`super::transition`] and keeps its result in one transaction; [`ensure`], [`pin`] and [`used`] keep
//! the artifact row's own fields. Nothing else writes these tables (the scanner's `one-writer` row).

use std::collections::BTreeSet;

use forseti::JobTrust;
use serde::{Deserialize, Serialize};

use super::Variant;
use super::state::{CopyState, Effect, Event};
use crate::runners::job::Store;

/// One artifact: what it is, the anchor digest of its first passed build, its size and cost, its strictest trust, the
/// user's pins and when a job last used it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ArtifactRow {
    pub project: String,
    pub key: String,
    pub variant: Variant,
    /// `image`, `command` or `fetch`.
    pub kind: String,
    /// The first use that asked for it: `ro`, `cow`, `image` or `toolchain`.
    #[serde(rename = "use")]
    pub use_: String,
    /// The content digest of its first passed build (none until one passed).
    pub digest: Option<String>,
    pub bytes: u64,
    /// The build's cost, `max(cpu_s, wall_s)`.
    pub cost_s: f64,
    /// The strictest trust of the builds that passed: it never goes down while the row lives (spec §9.2).
    pub trust: JobTrust,
    /// Why it may not go: each pin's reason (the user's pin, a worktree's).
    pub pins: BTreeSet<String>,
    pub last_used: u64,
}

/// One copy's key: the artifact and the machine.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CopyId {
    pub project: String,
    pub key: String,
    pub variant: Variant,
    pub machine: String,
}

/// EV happens to copy K at NOW: its transition, kept with the row in one transaction, and what the queue does after.
/// A refused event writes nothing. A copy with no row starts from [`super::state::absent`]; an artifact with no row is
/// not found (its consumer's entry made it, [`ensure`]).
pub fn apply(s: &mut Store, k: &CopyId, ev: Event, now: u64) -> villa::Result<Vec<Effect>> {
    // stub (red run): nothing is kept
    let _stub = (s, k, ev, now);
    Ok(vec![])
}

/// Artifact ROW kept when it has no row yet; one it has keeps its digest and its pins, and takes the stricter trust.
pub fn ensure(s: &mut Store, row: &ArtifactRow) -> villa::Result<()> {
    // stub (red run)
    let _stub = (s, row);
    Ok(())
}

/// The user's (or a worktree's) pin REASON on artifact (PROJECT, KEY, VARIANT) added (ON) or taken away.
pub fn pin(
    s: &mut Store,
    project: &str,
    key: &str,
    variant: Variant,
    reason: &str,
    on: bool,
) -> villa::Result<()> {
    // stub (red run)
    let _stub = (s, project, key, variant, reason, on);
    Ok(())
}

/// A job used artifact (PROJECT, KEY, VARIANT) at NOW.
pub fn used(
    s: &mut Store,
    project: &str,
    key: &str,
    variant: Variant,
    now: u64,
) -> villa::Result<()> {
    // stub (red run)
    let _stub = (s, project, key, variant, now);
    Ok(())
}

/// The row of artifact (PROJECT, KEY, VARIANT).
pub fn row(s: &Store, project: &str, key: &str, variant: Variant) -> Option<ArtifactRow> {
    // stub (red run)
    let _stub = (s, project, key, variant);
    None
}

/// Every artifact's row, by project, key and variant.
pub fn rows(s: &Store) -> Vec<ArtifactRow> {
    // stub (red run)
    let _stub = s;
    vec![]
}

/// Every copy of artifact (PROJECT, KEY, VARIANT), by machine.
pub fn copies(s: &Store, project: &str, key: &str, variant: Variant) -> Vec<(String, CopyState)> {
    // stub (red run)
    let _stub = (s, project, key, variant);
    vec![]
}

/// Every copy on MACHINE, by artifact.
pub fn on(s: &Store, machine: &str) -> Vec<(CopyId, CopyState)> {
    // stub (red run)
    let _stub = (s, machine);
    vec![]
}

/// The copies whose state waits on job JOB (its build or its copy).
pub fn by_job(s: &Store, job: &str) -> Vec<(CopyId, CopyState)> {
    // stub (red run)
    let _stub = (s, job);
    vec![]
}

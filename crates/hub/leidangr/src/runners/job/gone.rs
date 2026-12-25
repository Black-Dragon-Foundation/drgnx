//! What the memory keeps of an ended job (job record design): the facts that its readers ask for, and its record packed.
//! An ended job's record changes rarely and is read rarely, and the hub keeps thousands of them.

use super::passes::StageRef;
use super::phase::{By, Job, Kind, Phase, RedEnd};
use std::sync::Arc;

/// The level of the packing: the fastest one, as a load packs every ended job.
const LEVEL: i32 = 1;

/// An ended job in memory. A fact here is the one of its record at the last change.
#[derive(Debug)]
pub struct Gone {
    /// The job's own count ([`super::store::Entry::rev`]).
    pub rev: u64,
    pub kind: Kind,
    pub attempt: u32,
    pub session: Option<String>,
    /// How it ended.
    pub phase: Phase,
    pub stage: Option<StageRef>,
    pub input: Option<String>,
    pub name: String,
    pub project: forseti::ProjectId,
    /// The names of its keys: its logs may hold them.
    pub keys: Vec<String>,
    pub selects_rows: bool,
    /// [`Job::no_tree`].
    pub no_tree: Option<By>,
    /// [`Job::red_ends`].
    pub reds: Vec<RedEnd>,
    /// The list of the artifacts it used, one list for every job that used the same.
    artifacts: Arc<Vec<forseti::ArtifactUse>>,
    record: Record,
}

#[derive(Debug)]
enum Record {
    Packed(Box<[u8]>),
    /// A record that could not be packed stays as it is.
    Whole(Box<Job>),
}

/// J without its list, packed; J itself when it can't be.
fn pack(j: Job) -> Record {
    let packed = serde_json::to_vec(&j)
        .map_err(|e| e.to_string())
        .and_then(|b| zstd::bulk::compress(&b, LEVEL).map_err(|e| e.to_string()));
    match packed {
        Ok(p) => Record::Packed(p.into_boxed_slice()),
        Err(e) => {
            tracing::warn!("runners: job {}: its record is not packed: {e}", j.id);
            Record::Whole(Box::new(j))
        }
    }
}

impl Gone {
    /// What stays of ended job J at REV.
    pub fn of(mut j: Job, rev: u64) -> Arc<Gone> {
        j.drop_work();
        let selects_rows = crate::runners::queue::selects_rows(&j.spec, j.place.suite.as_ref());
        let (no_tree, reds) = (j.no_tree(), j.red_ends());
        let artifacts = std::mem::take(&mut j.spec.artifacts);
        Arc::new(Gone {
            rev,
            kind: j.kind,
            attempt: j.attempt,
            session: j.session.clone(),
            phase: j.phase.clone(),
            stage: j.stage.clone(),
            input: j.input.clone(),
            name: j.spec.name.clone(),
            project: j.spec.project.clone(),
            keys: j.place.keys.clone(),
            selects_rows,
            no_tree,
            reds,
            artifacts,
            record: pack(j),
        })
    }

    /// Its whole record. None: it can't be read back, which is said in the log.
    pub fn job(&self) -> Option<Job> {
        let mut j = match &self.record {
            Record::Whole(j) => (**j).clone(),
            Record::Packed(p) => {
                let read = zstd::stream::decode_all(&p[..])
                    .map_err(|e| e.to_string())
                    .and_then(|b| serde_json::from_slice::<Job>(&b).map_err(|e| e.to_string()));
                match read {
                    Ok(j) => j,
                    Err(e) => {
                        tracing::error!("runners: a packed job record does not read: {e}");
                        return None;
                    }
                }
            }
        };
        j.spec.artifacts = self.artifacts.clone();
        Some(j)
    }
}

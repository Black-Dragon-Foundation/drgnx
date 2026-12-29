//! What the memory keeps of an ended job (job record design): the facts that its readers ask for, and its record packed.
//! An ended job's record changes rarely and is read rarely, and the hub keeps thousands of them.

use super::listed::{List, Shelf};
use super::passes::StageRef;
use super::phase::{By, Job, Kind, Phase, RedEnd};
use std::sync::Arc;

/// The level of the packing: the fastest one, as a load packs every ended job.
const LEVEL: i32 = 1;

/// The bytes of every packed record of this process (the memory's owner `job records`).
static BYTES: draugr::heap::Tally = draugr::heap::Tally::new();

/// The bytes of the records that ended jobs hold.
#[must_use]
pub fn job_record_bytes() -> u64 {
    BYTES.bytes()
}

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
    pub name: String,
    pub project: forseti::ProjectId,
    /// The names of its keys: its logs may hold them.
    pub keys: Vec<String>,
    pub selects_rows: bool,
    /// [`Job::no_tree`].
    pub no_tree: Option<By>,
    /// [`Job::red_ends`].
    pub reds: Vec<RedEnd>,
    /// When it entered the store: a list's order.
    pub submitted: u64,
    /// It is a row of the lists: a job with a start request, or an artifact's build.
    pub listed: bool,
    /// The list of the artifacts it used, packed: one pack for every job that used the same.
    artifacts: List,
    record: Record,
    /// Counts the struct and the text that its facts hold, while it lives.
    _held: draugr::heap::Held,
}

/// What the facts of J take in memory: the struct, and its text by its JSON length.
fn facts_bytes(j: &Job, reds: &[RedEnd]) -> usize {
    let json = |v: Result<Vec<u8>, serde_json::Error>| v.map_or(0, |v| v.len());
    std::mem::size_of::<Gone>()
        + j.session.as_ref().map_or(0, String::len)
        + j.spec.name.len()
        + j.place
            .keys
            .iter()
            .map(|k| k.len() + std::mem::size_of::<String>())
            .sum::<usize>()
        + json(serde_json::to_vec(&j.phase))
        + json(serde_json::to_vec(&j.stage))
        + json(serde_json::to_vec(reds))
}

/// Whether J is a row of the lists: a job with no start request is one only when it is an artifact's build.
pub(crate) fn listed(j: &Job) -> bool {
    j.pending.is_some() || j.kind == Kind::Build
}

/// What a list needs of an ended job whose record the file holds, so that only a page's records are read.
#[derive(Clone, Debug)]
pub struct EndedFacts {
    pub id: String,
    pub submitted: u64,
    pub session: Option<String>,
    /// [`Gone::listed`].
    pub listed: bool,
}

#[derive(Debug)]
enum Record {
    Packed {
        bytes: Box<[u8]>,
        /// Counts `bytes` while they live.
        _held: draugr::heap::Held,
    },
    /// A record that could not be packed stays as it is.
    Whole(Box<Job>),
}

/// J without its list, packed; J itself when it can't be.
fn pack(j: Job) -> Record {
    let packed = serde_json::to_vec(&j)
        .map_err(|e| e.to_string())
        .and_then(|b| zstd::bulk::compress(&b, LEVEL).map_err(|e| e.to_string()));
    match packed {
        Ok(p) => {
            let held = BYTES.hold(p.len());
            Record::Packed {
                bytes: p.into_boxed_slice(),
                _held: held,
            }
        }
        Err(e) => {
            tracing::warn!("runners: job {}: its record is not packed: {e}", j.id);
            Record::Whole(Box::new(j))
        }
    }
}

impl Gone {
    /// What stays of ended job J at REV; SHELF packs its artifact list.
    pub(crate) fn of(mut j: Job, rev: u64, shelf: &mut Shelf) -> Arc<Gone> {
        j.drop_work();
        let selects_rows = crate::runners::queue::selects_rows(&j.spec, j.place.suite.as_ref());
        let (no_tree, reds) = (j.no_tree(), j.red_ends());
        let artifacts = shelf.keep(std::mem::take(&mut j.spec.artifacts));
        let facts = facts_bytes(&j, &reds);
        Arc::new(Gone {
            rev,
            kind: j.kind,
            attempt: j.attempt,
            session: j.session.clone(),
            phase: j.phase.clone(),
            stage: j.stage.clone(),
            name: j.spec.name.clone(),
            project: j.spec.project.clone(),
            keys: j.place.keys.clone(),
            selects_rows,
            no_tree,
            submitted: j.submitted,
            listed: listed(&j),
            reds,
            artifacts,
            record: pack(j),
            _held: BYTES.hold(facts),
        })
    }

    /// Its whole record. None: it can't be read back, which is said in the log.
    pub fn job(&self) -> Option<Job> {
        let mut j = match &self.record {
            Record::Whole(j) => (**j).clone(),
            Record::Packed { bytes: p, .. } => {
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
        j.spec.artifacts = self.artifacts.open()?;
        Some(j)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runners::job::phase::{End, How, Stop};
    use crate::runners::job::testkit::job;
    use serde_json::json;

    // [D] pure: the entry of an ended job gives its record back whole, but the pack that an ended job drops. Every field
    // holds a value of its own, so a field that the entry loses changes the record; the pattern names every field, so a new
    // one fails to compile here until it has its value
    #[test]
    fn the_entry_of_an_ended_job_gives_its_record_back_whole() {
        let mut j = job("xa", &["xb"]);
        let Job {
            id: _,
            kind,
            session,
            own,
            submitted,
            spec,
            place,
            pending,
            input,
            builds,
            stage,
            shared_why,
            placed_why,
            room,
            proc,
            exit,
            oom_grants,
            evictions,
            stalls,
            infra_requeues,
            disk_full,
            frozen_attempt,
            freeze_reruns,
            lends,
            reds,
            words,
            attempt,
            phase,
        } = &mut j;
        *kind = Kind::Build;
        *session = Some("s1".into());
        *own = forseti::Priority::P2;
        *submitted = 7;
        spec.artifacts = Arc::new(vec![
            serde_json::from_value(json!({
                "name": "art", "kind": "image", "use_": "image", "key": "0".repeat(64),
            }))
            .unwrap(),
        ]);
        place.keys = vec!["KEY".into()];
        place.tag = Some("t1".into());
        place.pack = Some(crate::runners::check::PackJob {
            stage: "clippy".into(),
            compiles: "w".into(),
            ..Default::default()
        });
        *pending = Some(
            serde_json::from_value(json!({
                "session": "s1", "cwd": "/w", "worktree": "/w", "argv": ["make"], "timebox_s": 1.5,
                "kind": "command", "container": null,
            }))
            .unwrap(),
        );
        *input = Some("in".into());
        *builds = Some("art".into());
        *stage = Some(StageRef {
            digest: "d".into(),
            tree: "t".into(),
        });
        *shared_why = Some("why".into());
        *placed_why = Some("placed".into());
        *room = Some(crate::runners::job::Room {
            reserve_mib: 1,
            cores: 2,
            expected_s: 3.5,
            since: 4,
            priority: forseti::Priority::P2,
        });
        *proc = Some(
            serde_json::from_value(json!({
                "pid": 7, "start_time": 8, "pgid": 9, "boot_id": "b", "keyed": true, "at": 1.5,
            }))
            .unwrap(),
        );
        *exit = Some(3);
        *oom_grants = vec![forseti::OomGrant {
            cap_mib: 5,
            jobs: 6,
        }];
        *evictions = 1;
        *stalls = 2;
        *infra_requeues = 3;
        *disk_full = Some(forseti::disk::hold::Full {
            free_mib: 7,
            stop_mib: 8,
            wrote_mib: 9,
        });
        *frozen_attempt = Some(4);
        *freeze_reruns = 5;
        *lends = vec![(
            1,
            serde_json::from_value(json!({"outcome": "private", "reason": "io"})).unwrap(),
        )];
        *reds = vec![RedEnd {
            input: Some("before".into()),
            error: "boom".into(),
        }];
        // the pack's two words take its place at the end
        *words = None;
        *attempt = 2;
        *phase = Phase::Ended(End {
            verdict: forseti::Verdict::Red,
            at: 11,
            how: How::Cancelled(Stop {
                by: "you".into(),
                at: 11,
            }),
            failure: None,
            cache: None,
            phases: vec![],
        });
        let mut want = j.clone();
        want.drop_work();
        let gone = Gone::of(j, 9, &mut Shelf::default());
        assert_eq!(gone.job(), Some(want.clone()));
        assert_eq!(
            (gone.rev, gone.attempt, gone.reds.clone()),
            (9, 2, want.red_ends())
        );
    }
}

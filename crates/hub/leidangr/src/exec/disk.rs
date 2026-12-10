//! The hub's job folders on the disk engine (runner disk spec §12): `<state>/hub/exec/<id>/` is one item of kind
//! `job-folder` per job, owner `exec`. The source reports what the files say and removes nothing but a whole folder;
//! whether a job still runs is the job store's, so the hub's pass hands the ids of the live jobs to the engine as its
//! active pins ([`crate::runners::disk::DiskRegister::run_sources`]) and the source keeps no state of its own.
//!
//! A finished job's folder (it holds `summary.json`) was last used when the job ended; a folder without one has no
//! recorded end, so its last use is its newest file's time. How long a folder stays, and the hour in which none goes, are
//! the policy's (`disk.kinds.job-folder`, [`forseti::disk::policy::hub_defaults`]).

use std::path::PathBuf;

use forseti::JobTrust;
use forseti::disk::{DiskItem, ItemKind};

use crate::runners::disk::DiskSource;

/// The `exec` source.
pub struct ExecSource {
    root: PathBuf,
}

impl ExecSource {
    /// The source of the job folders under ROOT (`<state>/hub/exec`).
    pub fn new(root: PathBuf) -> ExecSource {
        ExecSource { root }
    }
}

impl DiskSource for ExecSource {
    fn name(&self) -> &'static str {
        "exec"
    }

    fn items(&self, _b: &saman::Blocking, _now: u64) -> villa::Result<Vec<DiskItem>> {
        std::hint::black_box((&self.root, ItemKind::JobFolder, JobTrust::Private));
        Ok(Vec::new())
    }

    fn live(&self, _b: &saman::Blocking, _id: &str) -> bool {
        false
    }

    fn remove(&self, _b: &saman::Blocking, id: &str) -> villa::Result<u64> {
        Err(villa::Error::refused(format!("{id}: not removed")))
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (D) over a temp folder: the folders are made by hand, the time is a value the test gives, no job
    //! runs.

    use super::*;
    use crate::runners::disk::DiskRegister;
    use sleipnir::sync::guard::{self, Df};
    use std::collections::BTreeSet;
    use std::time::{Duration, UNIX_EPOCH};

    const NOW: u64 = 2_000_000_000;
    const DAY: u64 = 24 * 3600;

    /// The folder ID of a job under ROOT: one with an end recorded AGO seconds before NOW when ENDED_AGO is given, else
    /// one without (its newest file is MTIME_AGO seconds old).
    fn folder(root: &std::path::Path, id: &str, ended_ago: Option<u64>, mtime_ago: u64) {
        let dir = root.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        eitri::replace_file(&dir.join("log"), &[b'x'; 4096]).unwrap();
        if let Some(ago) = ended_ago {
            let recorded = super::super::Recorded {
                ended: (NOW - ago) as f64,
                summary: runstav::methods::exec::ExecSummary {
                    exit: None,
                    failing: vec![],
                    lines: vec![],
                    log: String::new(),
                },
                rows: vec![],
            };
            eitri::replace_file(
                &dir.join(super::super::RECORDED),
                &serde_json::to_vec(&recorded).unwrap(),
            )
            .unwrap();
        }
        let when = UNIX_EPOCH + Duration::from_secs(NOW - mtime_ago);
        std::fs::File::open(dir.join("log"))
            .unwrap()
            .set_modified(when)
            .unwrap();
        std::fs::File::open(&dir)
            .unwrap()
            .set_modified(when)
            .unwrap();
    }

    /// [D] pure (spec §12): the hub's job folders go by the engine's rules: a folder whose job ended more than 14 days ago
    /// goes; a fresh one, a job that still runs (an active pin of the store, however old its files) and a folder that ended
    /// within the hour stay; a folder nobody holds (no recorded end, old files) goes too. Nothing removes a folder but the
    /// engine's pass, and the pass is over once under the floors.
    #[test]
    fn hub_job_folders_go_by_the_engine_rules() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let root = d.path().join("exec");
            folder(&root, "xfresh", Some(5), 5);
            folder(&root, "xhour", Some(1800), 1800);
            folder(&root, "xweek", Some(7 * DAY), 7 * DAY);
            folder(&root, "xold", Some(15 * DAY), 15 * DAY);
            folder(&root, "xrunning", None, 20 * DAY);
            folder(&root, "xorphan", None, 20 * DAY);
            let mut reg = DiskRegister::new();
            reg.add_source(std::sync::Arc::new(ExecSource::new(root.clone())));
            let high = Df {
                total: 1000 * guard::GB,
                avail: 500 * guard::GB,
            };
            let policy = reg.hub_policy(high.total, None);
            let active: BTreeSet<String> = ["xrunning".to_string()].into();
            let done = reg.run_sources(b, high, &policy, &active, NOW);
            let mut gone: Vec<&str> = done.iter().map(|e| e.id.as_str()).collect();
            gone.sort_unstable();
            assert_eq!(gone, ["xold", "xorphan"], "{done:?}");
            assert!(done.iter().all(|e| e.refused.is_none()), "{done:?}");
            let mut left: Vec<String> = std::fs::read_dir(&root)
                .unwrap()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            left.sort();
            assert_eq!(left, ["xfresh", "xhour", "xrunning", "xweek"]);
            // the folders are the hub's machine's items now, each of the job-folder kind
            let hub = reg.machine(crate::runners::disk::HUB_MACHINE).unwrap();
            assert!(hub.items.values().all(|i| i.kind == ItemKind::JobFolder));
        })
        .unwrap();
    }
}

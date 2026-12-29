//! An attempt's folder on the runner, `<root>/jobs/<id>.<attempt>/`:
//!
//! - `attempt.json`: who placed it (the hub id and the `JobRef` with its nonce), the spec, the grant, the bundle its
//!   job-exec runs from, its unit;
//! - `job.json`, `log`, `result.json`, `kill_reason`: job-exec's (`linux::jobexec`);
//! - `src/`, `target/`: the job's source (when the hub synced none: an empty folder) and its target dir; a synced
//!   attempt reads its slot (`<root>/slots/<id>/`), named with its input key in `slot-hold` for job-exec's read lock
//!   (`sync::slot::hold_for_job`), or its private copy `tree/` when it writes the tree.
//!
//! The phase of the attempt (held, cancelling, kept for the hub, closed) is in `attempt.json`, the one record
//! ([`forseti::attempt::Attempt`]); no other file says where the attempt is.
//!
//! The folders are the runner's whole memory of its attempts: a new `serve` lists them at `hello`.

use forseti::{Expected, Grant, JobSpec, Priority};
use hofr::{AttemptInfo, AttemptState, JobRef};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

pub use crate::linux::jobexec::META;
pub const LOG: &str = "log";

/// Whether the hub's list NAMED names R: the whole reference, the nonce included, never the job's id and attempt alone.
pub fn is_named(named: &[JobRef], r: &JobRef) -> bool {
    named
        .iter()
        .any(|n| n.job == r.job && n.attempt == r.attempt && n.nonce == r.nonce)
}

/// What `serve` records about an attempt when it admits it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Meta {
    pub hub_id: String,
    pub r: JobRef,
    pub spec: JobSpec,
    pub priority: Priority,
    pub grant: Grant,
    /// The `{jobs}` of the grant: the units the attempt's command runs at once (0: an attempt from before sizing: one).
    #[serde(default)]
    pub jobs: u32,
    #[serde(default)]
    pub expected: Option<Expected>,
    /// The key's estimate the offer carried: the controller's figure for the job (its `owed` growth, a shed, a freeze).
    #[serde(default)]
    pub est: forseti::estimate::KeyEstimate,
    /// The `bin/<name>` folder whose `sleipnir` runs the attempt's job-exec.
    pub bundle: String,
    /// The unit, once started.
    #[serde(default)]
    pub unit: Option<String>,
    /// The attempt's reservation: the memory it holds here, and where it is (admitted, started, collecting, released).
    /// The one record of both; `serve::admit` creates it and [`forseti::attempt::Attempt::step`] is its only change.
    pub record: forseti::attempt::Attempt,
    /// The offer's frozen input key (empty: the hub sent none).
    #[serde(default)]
    pub input_key: String,
    /// The checkout slot the attempt reads (its id), once it started on one.
    #[serde(default)]
    pub slot: Option<String>,
    /// Why the attempt is not recorded (recorded keys): its slot does not hold the tree the hub keyed. Set by the checkout.
    #[serde(default)]
    pub no_trace: Option<forseti::recorded::NoTraceReason>,
    /// Its stage names a parser that reads rows: a test job, which gives its room before a build of the same priority
    /// does. Set at the launch, from the parser the hub named.
    #[serde(default)]
    pub test_job: bool,
}

impl Meta {
    /// When the attempt launched, if it has and is not over (the reservation's own phase says).
    pub fn started(&self) -> Option<u64> {
        self.record.started()
    }

    /// When the attempt was admitted (the start of the phase it was admitted in; 0 after it).
    pub fn admitted(&self) -> u64 {
        self.record.since()
    }

    /// What the folder says of the attempt, in its record (the restart story, one rule:
    /// [`forseti::attempt::Attempt::settle`]): its result is there, or it is lost, so it ended and its result is kept;
    /// an admitted one that this serve does not hold is swept; a running one stays as it is, a hold with its deadline
    /// too. `at` is now, seconds.
    pub fn settle(
        &mut self,
        state: AttemptState,
        at: u64,
    ) -> Result<(), forseti::attempt::BadStep> {
        self.record.settle(
            forseti::attempt::Seen {
                unit_alive: state == AttemptState::Running,
                result: state == AttemptState::Finished,
            },
            at,
        )
    }
}

/// `<root>/jobs`.
pub fn jobs(root: &Path) -> PathBuf {
    root.join("jobs")
}

/// The folder of attempt ATTEMPT of job ID.
pub fn dir(root: &Path, id: &str, attempt: u32) -> PathBuf {
    jobs(root).join(format!("{id}.{attempt}"))
}

pub fn read_meta(b: &saman::Blocking, dir: &Path) -> io::Result<Meta> {
    serde_json::from_slice(&eitri::fs::read(b, dir.join(META))?).map_err(io::Error::other)
}

/// Writes META by rename, so a reader sees the old record or the new one.
pub fn write_meta(b: &saman::Blocking, dir: &Path, meta: &Meta) -> io::Result<()> {
    let tmp = dir.join(format!(".{META}.tmp"));
    eitri::replace_file(
        b,
        std::path::Path::new(&tmp),
        AsRef::<[u8]>::as_ref(&serde_json::to_vec_pretty(meta).map_err(io::Error::other)?),
    )?;
    eitri::rename_file(
        b,
        std::path::Path::new(&tmp),
        std::path::Path::new(&dir.join(META)),
    )
    .map_err(io::Error::from)
}

/// Writes RECORD as the record of the attempt in DIR: the record is read again from the folder, replaced and written
/// back, so a writer of another field of the file (the launch) is not undone. The one way a phase reaches the folder.
pub fn write_record(
    b: &saman::Blocking,
    dir: &Path,
    record: &forseti::attempt::Attempt,
) -> io::Result<()> {
    let mut meta = read_meta(b, dir)?;
    meta.record = record.clone();
    write_meta(b, dir, &meta)
}

/// What an attempt (META) wrote for itself only, as paths in its folder: its `/tmp`, its layers and mount folders, its copies
/// of the tree and the private folders of its declared outputs. Nothing reads them once its record is closed. The log, the
/// result, the records and what it gives back (`returned.*`) are not scratch.
pub fn scratch(meta: &Meta) -> Vec<PathBuf> {
    use std::path::Component;
    let own = [
        "tmp",
        "cow",
        "ro",
        "tree",
        "tree.upper",
        "tree.work",
        super::BASE,
    ];
    let outputs = meta.spec.derived.outputs.iter().filter_map(|d| {
        // a declared name is one plain folder name; any other is no folder of ours
        let mut parts = Path::new(&d.name).components();
        matches!(
            (parts.next(), parts.next()),
            (Some(Component::Normal(_)), None)
        )
        .then(|| Path::new(super::platform::OUTPUTS_DIR).join(&d.name))
    });
    own.iter().map(PathBuf::from).chain(outputs).collect()
}

/// One attempt folder as `serve` finds it.
#[derive(Clone, Debug)]
pub struct Found {
    pub dir: PathBuf,
    pub meta: Meta,
    pub state: AttemptState,
    pub log_len: u64,
    /// Seconds since its record was last written.
    pub age_s: u64,
    /// The freeze the folder's marks say it is under ([`frozen_of`]).
    pub frozen: Option<hofr::FrozenInfo>,
    /// The controller's record of a running attempt ([`jobexec::Control`](crate::linux::jobexec::Control)): what a
    /// `serve` that starts again takes up (a slow, a freeze).
    pub control: crate::linux::jobexec::Control,
}

impl Found {
    /// The hub took the result, or no hub wants it: the record is closed, so the folder may go.
    pub fn collected(&self) -> bool {
        self.meta.record.over()
    }

    /// The hub has nothing to hear of it: it took the result, or it named no such attempt. A record closed by a swept
    /// start or a lost link is not: the hub may hold the attempt open and ends it by what the list says.
    pub fn settled_with_hub(&self) -> bool {
        use forseti::attempt::{Phase, Release};
        matches!(
            self.meta.record.phase,
            Phase::Closed {
                why: Release::Collected | Release::HubDropped
            }
        )
    }

    pub fn info(&self) -> AttemptInfo {
        AttemptInfo {
            r: self.meta.r.clone(),
            state: self.state,
            log_offset: self.log_len,
            frozen: self.frozen.clone(),
        }
    }
}

/// The freeze the folder DIR says the attempt is under, from its record ([`jobexec::Control`](crate::linux::jobexec::Control),
/// the one store of both): the user's (`jobs pause`, `by_user` with who) or the controller's (with the figures of the
/// freeze). The record's freeze ends when the attempt goes on, so one that stands is a freeze that stands. The time box
/// left is the whole box here: a folder says nothing of how long the job ran on the clock that its job-exec counts, and
/// the `serve` that holds the attempt says its own figure (`Serve::on_the_jobs_clock`).
pub fn frozen_of(b: &saman::Blocking, dir: &Path, meta: &Meta) -> Option<hofr::FrozenInfo> {
    use crate::linux::jobexec;
    let ctl = jobexec::Control::read(b, dir);
    let by = ctl.by_user.clone();
    if by.is_none() && ctl.frozen_since_ms.is_none() {
        return None;
    }
    Some(hofr::FrozenInfo {
        by,
        need_mib: ctl.need_mib,
        signal: ctl.signal,
        pct: ctl.pct,
        since_ms: ctl.frozen_since_ms.unwrap_or(0),
        box_left_s: meta.spec.timeout_s.max(1),
        disk_mbs: ctl.disk_mbs,
    })
}

/// Which of the units it is given run, asked of the machine once for all of them; none: the look failed.
pub type UnitsUp<'a> = &'a dyn Fn(&[&str]) -> Option<BTreeSet<String>>;

/// A scan's progress: how many folders it has read, and of how many. False: the scan stops, and gives what it has.
pub type Progress<'a> = &'a mut dyn FnMut(usize, usize) -> bool;

/// Whether the attempt in DIR has its result.
fn has_result(b: &saman::Blocking, dir: &Path) -> bool {
    eitri::fs::present(b, dir.join(crate::jobs::result::RESULT))
}

/// The state of the attempt in DIR with META, which had no result when it was read: running while its unit is up (UP; none:
/// the look failed, and an attempt is not lost for it) and, before it has a unit, while this `serve` holds it (HELD:
/// admitted here, not yet launched; a restarted `serve` holds nothing, so such an attempt is lost). An attempt that is not
/// alive may have ended since: its result is looked for again, and without one it is lost.
fn state_of(
    b: &saman::Blocking,
    dir: &Path,
    meta: &Meta,
    up: Option<&BTreeSet<String>>,
    held: bool,
) -> AttemptState {
    let alive = match meta.unit.as_deref() {
        Some(unit) => up.is_none_or(|up| up.contains(unit)),
        None => held,
    };
    if alive {
        AttemptState::Running
    } else if has_result(b, dir) {
        AttemptState::Finished
    } else {
        AttemptState::Lost
    }
}

/// Every attempt folder under ROOT with a readable record, of any hub.
///
/// A read: the records stand as they are written. The `serve` that holds the attempts settles them
/// ([`scan_held`]); a reader that does not hold them (the cleanup, the disk pass) must not end a starting attempt that
/// its owner has not yet given a unit.
pub fn scan(b: &saman::Blocking, root: &Path, up: UnitsUp<'_>) -> Vec<Found> {
    scan_with(b, root, up, &|_| false, false, &mut |_, _| true)
}

/// [`scan`] by the `serve` that holds the attempts HELD says (its own memory of what it admitted): one of those with
/// no unit yet is running. What the folders say settles the records (the restart's one rule), and what it changed is
/// written back. PROGRESS hears each folder.
pub fn scan_held(
    b2: &saman::Blocking,
    root: &Path,
    up: UnitsUp<'_>,
    held: &dyn Fn(&JobRef) -> bool,
    progress: Progress<'_>,
) -> Vec<Found> {
    scan_with(b2, root, up, held, true, progress)
}

/// The folders are read first, and the machine is asked once, for the units of the attempts that have no result: most of the
/// folders are of attempts that ended long ago, and each one cost a `systemctl`.
fn scan_with(
    b2: &saman::Blocking,
    root: &Path,
    up: UnitsUp<'_>,
    held: &dyn Fn(&JobRef) -> bool,
    settled: bool,
    progress: Progress<'_>,
) -> Vec<Found> {
    let Ok(rd) = eitri::fs::read_dir(b2, jobs(root)) else {
        return vec![];
    };
    let now = stund::wall();
    let dirs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    let all = dirs.len();
    let mut read: Vec<(PathBuf, Meta, bool)> = Vec::with_capacity(all);
    for (n, dir) in dirs.into_iter().enumerate() {
        if !progress(n, all) {
            return vec![];
        }
        if let Ok(meta) = read_meta(b2, &dir) {
            let ended = has_result(b2, &dir);
            read.push((dir, meta, ended));
        }
    }
    let units: Vec<&str> = read
        .iter()
        .filter(|(_, _, ended)| !ended)
        .filter_map(|(_, meta, _)| meta.unit.as_deref())
        .collect();
    let up = match units.is_empty() {
        true => None,
        false => up(&units),
    };
    let mut out: Vec<Found> = read
        .into_iter()
        .take_while(|_| progress(all, all))
        .map(|(dir, mut meta, ended)| {
            let state = match ended {
                true => AttemptState::Finished,
                false => state_of(b2, &dir, &meta, up.as_ref(), held(&meta.r)),
            };
            // what the folder says (its result, its unit asked of systemd) settles the record: the restart's one rule,
            // and what it changed is written back, so the file says what this scan found
            let before = meta.record.phase;
            // a build whose job ended while no `serve` ran has its artifact still to commit: its record stays as it
            // was, and the `serve` that takes it up ends it as any ended attempt (its commit, its `committed` frame)
            let owes_commit = state == AttemptState::Finished
                && !meta.record.ended()
                && meta.spec.derived.build.is_some();
            if settled
                && !owes_commit
                && let Err(e) = meta.settle(
                    state,
                    now.duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_secs()),
                )
            {
                annall::eline!("sleipnir serve: {}: {e}", dir.display());
            }
            if meta.record.phase != before
                && let Err(e) = write_record(b2, &dir, &meta.record)
            {
                annall::eline!("sleipnir serve: {}: the settled record: {e}", dir.display());
            }
            let age_s = eitri::fs::metadata(b2, dir.join(META))
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| now.duration_since(t).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let frozen = (state == AttemptState::Running)
                .then(|| frozen_of(b2, &dir, &meta))
                .flatten();
            let control = if state == AttemptState::Running {
                crate::linux::jobexec::Control::read(b2, &dir)
            } else {
                Default::default()
            };
            Found {
                frozen,
                control,
                state,
                log_len: eitri::fs::metadata(b2, dir.join(LOG))
                    .map(|m| m.len())
                    .unwrap_or(0),
                age_s,
                dir,
                meta,
            }
        })
        .collect();
    out.sort_by(|a, b| a.dir.cmp(&b.dir));
    out
}

/// test-pattern: [D] real folders under a temp root; the machine's answer is a closure of the test.
#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use forseti::attempt::{Attempt, Phase, Release};
    use std::cell::RefCell;

    /// The record of attempt 1 of JOB that runs in UNIT; COLLECTED: the hub took its result.
    pub(in crate::serve) fn meta(job: &str, unit: Option<&str>, collected: bool) -> Meta {
        let mut meta = Meta {
            hub_id: "hubA".into(),
            r: JobRef {
                job: job.into(),
                attempt: 1,
                nonce: hofr::Nonce([1; 16]),
            },
            spec: crate::serve::tests_spec(),
            priority: Priority::P3,
            grant: Grant {
                cores: 1,
                mem_cap_mib: 256,
                reserve_mib: 128,
            },
            jobs: 1,
            expected: None,
            est: Default::default(),
            bundle: "v1".into(),
            unit: unit.map(str::to_string),
            record: Attempt::restored("j", 1, 0, 0, Some(0)),
            input_key: String::new(),
            slot: None,
            no_trace: None,
            test_job: false,
        };
        if collected {
            meta.record.phase = Phase::Closed {
                why: Release::Collected,
            };
        }
        meta
    }

    /// [D] (the desktop, 2026-12-29: a start asked systemd for each of 500 folders, and each question read the whole process
    /// list) A scan asks the machine once, and only for the units of the attempts that have no result; a look that fails
    /// loses no attempt. The scan says how far it is, and it stops when it is told to.
    #[test]
    fn a_scan_asks_the_machine_once_and_only_for_attempts_with_no_result() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            for job in ["ended1", "ended2", "gone", "runs"] {
                let at = dir(d.path(), job, 1);
                eitri::fs::create_dir_all(b, &at).unwrap();
                write_meta(b, &at, &meta(job, Some(&format!("unit-{job}")), false)).unwrap();
                if job.starts_with("ended") {
                    let result = at.join(crate::jobs::result::RESULT);
                    eitri::replace_file(b, &result, b"{}").unwrap();
                }
            }
            let asked = RefCell::new(vec![]);
            let states = |answer: Option<&str>| -> Vec<(String, AttemptState)> {
                let up = |units: &[&str]| {
                    let mut units: Vec<String> = units.iter().map(|u| u.to_string()).collect();
                    units.sort();
                    asked.borrow_mut().push(units);
                    answer.map(|u| BTreeSet::from([u.to_string()]))
                };
                scan(b, d.path(), &up)
                    .into_iter()
                    .map(|f| (f.meta.r.job, f.state))
                    .collect()
            };
            let found = |gone: AttemptState| {
                vec![
                    ("ended1".to_string(), AttemptState::Finished),
                    ("ended2".to_string(), AttemptState::Finished),
                    ("gone".to_string(), gone),
                    ("runs".to_string(), AttemptState::Running),
                ]
            };
            assert_eq!(states(Some("unit-runs")), found(AttemptState::Lost));
            assert_eq!(states(None), found(AttemptState::Running), "a failed look");
            let once = vec!["unit-gone".to_string(), "unit-runs".to_string()];
            assert_eq!(*asked.borrow(), [once.clone(), once]);

            let mut heard = vec![];
            let none = |_: &[&str]| -> Option<BTreeSet<String>> { panic!("it stopped before") };
            let stopped = scan_held(b, d.path(), &none, &|_| false, &mut |n, of| {
                heard.push((n, of));
                n < 2
            });
            assert!(stopped.is_empty());
            assert_eq!(heard, [(0, 4), (1, 4), (2, 4)]);
        })
        .unwrap();
    }
}

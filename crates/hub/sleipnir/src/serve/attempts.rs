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
/// freeze). The record's freeze ends when the attempt goes on, so one that stands is a freeze that stands. The seconds of
/// the time box left are what its record says from its start, with the frozen and the paused time left out.
pub fn frozen_of(b: &saman::Blocking, dir: &Path, meta: &Meta) -> Option<hofr::FrozenInfo> {
    use crate::linux::jobexec;
    let ctl = jobexec::Control::read(b, dir);
    let by = ctl.by_user.clone();
    if by.is_none() && ctl.frozen_since_ms.is_none() {
        return None;
    }
    let now = super::now_s();
    let started = meta.started().unwrap_or(now);
    let frozen_s = ctl.frozen_total_ms(jobexec::wall_ms()) / 1000;
    Some(hofr::FrozenInfo {
        by,
        need_mib: ctl.need_mib,
        signal: ctl.signal,
        pct: ctl.pct,
        since_ms: ctl.frozen_since_ms.unwrap_or(0),
        box_left_s: (meta.spec.timeout_s + frozen_s)
            .saturating_sub(now.saturating_sub(started))
            .max(1),
        for_prio: ctl.for_prio,
        disk_mbs: ctl.disk_mbs,
    })
}

/// The state of the attempt in DIR with META: finished once its `result.json` is there, running while its unit is
/// active (ACTIVE asks systemd), and, before it has a unit, while this `serve` holds it (HELD: admitted here, not yet
/// launched; a restarted `serve` holds nothing, so such an attempt is lost), lost otherwise.
pub fn state(
    b: &saman::Blocking,
    dir: &Path,
    meta: &Meta,
    active: &dyn Fn(&str) -> bool,
    held: bool,
) -> AttemptState {
    let alive = match meta.unit.as_deref() {
        Some(unit) => active(unit),
        None => held,
    };
    if eitri::fs::present(b, dir.join(crate::jobs::result::RESULT)) {
        AttemptState::Finished
    } else if alive {
        AttemptState::Running
    } else {
        AttemptState::Lost
    }
}

/// Every attempt folder under ROOT with a readable record, of any hub.
///
/// A read: the records stand as they are written. The `serve` that holds the attempts settles them
/// ([`scan_held`]); a reader that does not hold them (the cleanup, the disk pass) must not end a starting attempt that
/// its owner has not yet given a unit.
pub fn scan(b: &saman::Blocking, root: &Path, active: &dyn Fn(&str) -> bool) -> Vec<Found> {
    scan_with(b, root, active, &|_| false, false)
}

/// [`scan`] by the `serve` that holds the attempts HELD says (its own memory of what it admitted): one of those with
/// no unit yet is running ([`state`]). What the folders say settles the records (the restart's one rule), and what it
/// changed is written back.
pub fn scan_held(
    b2: &saman::Blocking,
    root: &Path,
    active: &dyn Fn(&str) -> bool,
    held: &dyn Fn(&JobRef) -> bool,
) -> Vec<Found> {
    scan_with(b2, root, active, held, true)
}

fn scan_with(
    b2: &saman::Blocking,
    root: &Path,
    active: &dyn Fn(&str) -> bool,
    held: &dyn Fn(&JobRef) -> bool,
    settled: bool,
) -> Vec<Found> {
    let Ok(rd) = eitri::fs::read_dir(b2, jobs(root)) else {
        return vec![];
    };
    let now = stund::wall();
    let mut out: Vec<Found> = rd
        .flatten()
        .filter_map(|e| {
            let dir = e.path();
            let mut meta = read_meta(b2, &dir).ok()?;
            let state = state(b2, &dir, &meta, active, held(&meta.r));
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
            Some(Found {
                frozen,
                control,
                state,
                log_len: eitri::fs::metadata(b2, dir.join(LOG))
                    .map(|m| m.len())
                    .unwrap_or(0),
                age_s,
                dir,
                meta,
            })
        })
        .collect();
    out.sort_by(|a, b| a.dir.cmp(&b.dir));
    out
}

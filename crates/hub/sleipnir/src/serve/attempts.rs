//! An attempt's folder on the runner, `<root>/jobs/<id>.<attempt>/`:
//!
//! - `attempt.json`: who placed it (the hub id and the `JobRef` with its nonce), the spec, the grant, the bundle its
//!   job-exec runs from, its unit;
//! - `job.json`, `log`, `result.json`, `kill_reason`: job-exec's (`linux::jobexec`);
//! - `src/`, `target/`: the job's source (when the hub synced none: an empty folder) and its target dir; a synced
//!   attempt reads its slot (`<root>/slots/<id>/`), named with its input key in `slot-hold` for job-exec's read lock
//!   (`sync::slot::hold_for_job`), or its private copy `tree/` when it writes the tree;
//! - `cancelled`: the hub cancelled it; `collected`: the hub has its result, so the folder may go.
//!
//! The folders are the runner's whole memory of its attempts: a new `serve` lists them at `hello`.

use crate::proto::{AttemptInfo, AttemptState, JobRef};
use forseti::{Expected, Grant, JobSpec, Priority};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

pub const META: &str = "attempt.json";
pub const LOG: &str = "log";
pub const COLLECTED: &str = "collected";
pub const CANCELLED: &str = "cancelled";
/// The `held` file: the second (unix time) until which a running attempt that no hub names is kept ([`write_held`]).
pub const HELD: &str = "held";

/// Writes the hold of the attempt in DIR: it is kept until UNTIL (seconds), by rename, so a reader sees the whole number.
pub fn write_held(b: &saman::Blocking, dir: &Path, until: u64) -> io::Result<()> {
    Ok(eitri::replace_file(
        b,
        Path::new(&dir.join(HELD)),
        until.to_string().as_bytes(),
    )?)
}

/// Ends the hold of the attempt in DIR (the hub names it again): the file goes; one that is not there is no fault.
pub fn clear_held(b: &saman::Blocking, dir: &Path) -> io::Result<()> {
    match eitri::fs::remove_file(b, dir.join(HELD)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        done => done,
    }
}

/// The hold of the attempt in DIR: until when (seconds), none when it is not held (or its file is not a number).
pub fn read_held(b: &saman::Blocking, dir: &Path) -> Option<u64> {
    eitri::read_string(b, Path::new(&dir.join(HELD)), eitri::SMALL_FILE)
        .ok()?
        .trim()
        .parse()
        .ok()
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
    /// The attempt holds the probe slot: its whole cap is reserved, and at most `probes` such attempts run at once.
    #[serde(default)]
    pub probe: bool,
    /// What a probe's reservation follows (the hub's `probe-margin` and `probe-floor`, from the offer's sizing).
    #[serde(default)]
    pub follow: forseti::sizing::ProbeFollow,
    #[serde(default)]
    pub expected: Option<Expected>,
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

    /// What the folder says of the attempt, in its reservation (the restart story, one rule): its result is there, so
    /// it is collecting (a launched one); it is lost, so it is swept (not launched) or failed (launched). A running one
    /// stays as it is. `at` is now, seconds.
    pub fn settle(
        &mut self,
        state: AttemptState,
        at: u64,
    ) -> Result<(), forseti::attempt::BadStep> {
        use forseti::attempt::{Event, Phase, Release};
        let event = match (self.record.phase, state) {
            (Phase::Started { .. }, AttemptState::Finished) => Some(Event::Ended { at }),
            (Phase::Admitted { .. }, AttemptState::Lost) => Some(Event::Release(Release::Swept)),
            (Phase::Started { .. }, AttemptState::Lost) => Some(Event::Release(Release::Failed)),
            _ => None,
        };
        event.map_or(Ok(()), |e| self.record.step(e))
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

/// One attempt folder as `serve` finds it.
#[derive(Clone, Debug)]
pub struct Found {
    pub dir: PathBuf,
    pub meta: Meta,
    pub state: AttemptState,
    pub log_len: u64,
    /// Seconds since its record was last written.
    pub age_s: u64,
    pub collected: bool,
    /// The `held` file ([`HELD`]): until when (seconds) the attempt is kept though no hub names it.
    pub held_until: Option<u64>,
}

impl Found {
    pub fn info(&self) -> AttemptInfo {
        AttemptInfo {
            r: self.meta.r.clone(),
            state: self.state,
            log_offset: self.log_len,
        }
    }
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
    if eitri::fs::present(b, dir.join(crate::linux::result::RESULT)) {
        AttemptState::Finished
    } else if alive {
        AttemptState::Running
    } else {
        AttemptState::Lost
    }
}

/// Every attempt folder under ROOT with a readable record, of any hub.
pub fn scan(b: &saman::Blocking, root: &Path, active: &dyn Fn(&str) -> bool) -> Vec<Found> {
    scan_held(b, root, active, &|_| false)
}

/// [`scan`] by the `serve` that holds the attempts HELD says (its own memory of what it admitted): one of those with
/// no unit yet is running ([`state`]).
pub fn scan_held(
    b2: &saman::Blocking,
    root: &Path,
    active: &dyn Fn(&str) -> bool,
    held: &dyn Fn(&JobRef) -> bool,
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
            // what the folder says (its result, its unit asked of systemd) is the reservation's phase
            if let Err(e) = meta.settle(
                state,
                now.duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs()),
            ) {
                annall::eline!("sleipnir serve: {}: {e}", dir.display());
            }
            let age_s = eitri::fs::metadata(b2, dir.join(META))
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| now.duration_since(t).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            Some(Found {
                state,
                log_len: eitri::fs::metadata(b2, dir.join(LOG))
                    .map(|m| m.len())
                    .unwrap_or(0),
                collected: eitri::fs::present(b2, dir.join(COLLECTED)),
                held_until: read_held(b2, &dir),
                age_s,
                dir,
                meta,
            })
        })
        .collect();
    out.sort_by(|a, b| a.dir.cmp(&b.dir));
    out
}

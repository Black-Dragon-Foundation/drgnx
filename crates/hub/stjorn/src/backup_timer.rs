//! The nightly backup's schedule (Urdr Task 17; storage §8.1): at 03:00 local time, or at the first idle minute after
//! a missed one, the hub makes a checked copy of `work.db` (`graph::backup_now`: `VACUUM INTO`, check, rotate) and one of
//! each project's `history.db` beside it (`history::backup`, replaced, never rotated; [`record_history`]).
//!
//! [`due`] is pure (the clock is its arguments), so the catch-up is tested without waiting for a night.  The hub's
//! schema tick asks it every 2 s.  What the last copy was stays in a process-wide record that `status.store` shows
//! (`last_backup`, `backup_ok`) and the doctor judges; at start it is read from the newest `work-*.db` in the backup
//! folder, so a restart does not make a second copy the same day.
//!
//! No copy runs while an excise runs ([`excising`]) or the store is not open and ready.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

/// 03:00, in minutes after local midnight.
pub const AT_MINUTE: u32 = 3 * 60;

/// How long a hub has run before it starts a copy (seconds): a stop in a hub's first minutes does not wait for one, and
/// a hub that was down at 03:00 copies at its first tick after it has settled, not in the middle of its start (the
/// copy is a request on the store's writer, which a shutdown waits out).
pub const SETTLE: u64 = 300;

/// After a failed copy, how long before the next try (seconds).
pub const RETRY_AFTER: u64 = 3600;

/// A local calendar day (a number that differs from every other day's) and the minute in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Local {
    pub day: i64,
    pub minute: u32,
}

/// Whether a copy is due now: it is 03:00 or later and no good copy was made today, and the last try (if any) is not
/// recent.  A hub that was down at 03:00 therefore copies at its first tick after it starts.
pub fn due(now: Local, last_ok: Option<Local>, since_attempt: Option<u64>, up_secs: u64) -> bool {
    up_secs >= SETTLE
        && now.minute >= AT_MINUTE
        && last_ok.is_none_or(|l| l.day != now.day)
        && since_attempt.is_none_or(|s| s >= RETRY_AFTER)
}

/// SECS (unix) in the machine's local time.
pub fn local(secs: u64) -> Local {
    let t = secs as libc::time_t;
    // SAFETY: `tm` is plain data, zeroed is a valid value; localtime_r writes only into it.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ok = unsafe { !libc::localtime_r(&t, &mut tm).is_null() };
    if !ok {
        return Local {
            day: (secs / 86400) as i64,
            minute: ((secs % 86400) / 60) as u32,
        };
    }
    Local {
        day: i64::from(tm.tm_year) * 366 + i64::from(tm.tm_yday),
        minute: (tm.tm_hour * 60 + tm.tm_min) as u32,
    }
}

/// The last copy made or tried, and the last good one (unix seconds).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Last {
    pub attempt: Option<(u64, bool)>,
    pub ok_at: Option<u64>,
}

/// A try as one word, so a reader never sees half of it: 0 is none, else `(at << 1 | ok) + 1`.
fn pack(at: u64, ok: bool) -> u64 {
    ((at << 1) | u64::from(ok)) + 1
}

/// The try a word holds ([`pack`]).
fn unpack(word: u64) -> Option<(u64, bool)> {
    let w = word.checked_sub(1)?;
    Some((w >> 1, w & 1 == 1))
}

/// The last copy tried, and the last good one's time (unix seconds): plain words, each written whole.
static ATTEMPT: AtomicU64 = AtomicU64::new(0);
static OK_AT: AtomicU64 = AtomicU64::new(0);
static RUNNING: AtomicBool = AtomicBool::new(false);
static EXCISING: AtomicUsize = AtomicUsize::new(0);

/// The record, as it is now.
pub fn last() -> Last {
    Last {
        attempt: unpack(ATTEMPT.load(Ordering::SeqCst)),
        ok_at: unpack(OK_AT.load(Ordering::SeqCst)).map(|(at, _)| at),
    }
}

/// The last night's copies of the edit histories: when, and whether every project's copy was good.
static HISTORY: AtomicU64 = AtomicU64::new(0);

/// The edit histories were copied (or failed to be) at AT.
pub fn record_history(at: u64, ok: bool) {
    HISTORY.store(pack(at, ok), Ordering::SeqCst);
}

/// The last copy of the edit histories, as it is now.
pub fn last_history() -> Option<(u64, bool)> {
    unpack(HISTORY.load(Ordering::SeqCst))
}

/// A copy made (or failed) at AT.
pub fn record(at: u64, ok: bool) {
    ATTEMPT.store(pack(at, ok), Ordering::SeqCst);
    if ok {
        OK_AT.store(pack(at, true), Ordering::SeqCst);
    }
}

/// The nightly copies (`work-*.db`) in DIR with when each was made (unix seconds), newest
/// first (equal times: the later name first).  A folder that is not there is `NotFound`.
pub fn copies(dir: &Path) -> villa::Result<Vec<(PathBuf, u64)>> {
    let mut found = Vec::new();
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let n = e.file_name();
        let n = n.to_string_lossy();
        if !(n.starts_with("work-") && n.ends_with(".db")) {
            continue;
        }
        let at = e
            .metadata()?
            .modified()?
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        found.push((e.path(), at));
    }
    found.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
    Ok(found)
}

/// When the newest dated copy in DIR was made (unix seconds).
fn newest_copy(dir: &Path) -> Option<u64> {
    copies(dir).ok()?.first().map(|c| c.1)
}

/// At start: the newest `work-*.db` in DIR is the last good copy (only checked copies are renamed into place).
/// When this hub's timer was first looked at (its start).
static STARTED: std::sync::OnceLock<stund::real::Instant> = std::sync::OnceLock::new();

pub fn seed(dir: &Path) {
    STARTED.get_or_init(crate::clock::real_now);
    if let Some(at) = newest_copy(dir)
        && ATTEMPT
            .compare_exchange(0, pack(at, true), Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    {
        OK_AT.store(pack(at, true), Ordering::SeqCst);
    }
}

/// An excise is running while this lives: no copy starts.
pub struct Excising(());

pub fn excising() -> Excising {
    EXCISING.fetch_add(1, Ordering::SeqCst);
    Excising(())
}

impl Drop for Excising {
    fn drop(&mut self) {
        EXCISING.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Whether an excise runs now: a copy is never removed under it (the disk register's `records` source keeps them all).
pub fn is_excising() -> bool {
    EXCISING.load(Ordering::SeqCst) != 0
}

/// Take the right to run a copy: false while another runs or an excise does.  Pair with [`finish`].
pub fn begin() -> bool {
    EXCISING.load(Ordering::SeqCst) == 0
        && RUNNING
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
}

pub fn finish() {
    RUNNING.store(false, Ordering::SeqCst);
}

/// Run the copy FUT that [`begin`] allowed, then [`finish`] on every way out: a panic or a dropped task included.
pub async fn guarded<F: std::future::Future<Output = ()>>(fut: F) {
    struct Finish;
    impl Drop for Finish {
        fn drop(&mut self) {
            finish();
        }
    }
    let _finish = Finish;
    fut.await;
}

/// Whether the tick at NOW (unix seconds) should start the nightly copy.
pub fn due_at(now: u64) -> bool {
    let l = last();
    due(
        local(now),
        l.ok_at.map(local),
        l.attempt.map(|(at, _)| now.saturating_sub(at)),
        up_secs(),
    )
}

/// How long the hub has run, as [`due`] counts it.  With the `test-hooks` feature, `DRGNX_TEST_BACKUP_SETTLE_SECS=N`
/// counts a hub settled after N seconds instead of [`SETTLE`] (a live row does not wait five minutes for its copy).
fn up_secs() -> u64 {
    let up = STARTED
        .get_or_init(crate::clock::real_now)
        .elapsed()
        .as_secs();
    #[cfg(feature = "test-hooks")]
    if let Some(n) = std::env::var("DRGNX_TEST_BACKUP_SETTLE_SECS")
        .ok()
        .and_then(|n| n.parse::<u64>().ok())
    {
        return if up >= n { up.max(SETTLE) } else { 0 };
    }
    up
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(day: i64, hour: u32, minute: u32) -> Local {
        Local {
            day,
            minute: hour * 60 + minute,
        }
    }

    #[test]
    fn a_fresh_hub_waits_to_settle_before_its_copy() {
        // a missed night, past 03:00, nothing copied today: due only once the hub has run SETTLE seconds, so a stop in its
        // first minutes never waits for a copy
        assert!(!due(at(5, 14, 0), None, None, 0));
        assert!(!due(at(5, 14, 0), None, None, SETTLE - 1));
        assert!(due(at(5, 14, 0), None, None, SETTLE));
    }

    #[test]
    fn backup_timer_catches_up_after_a_missed_night() {
        // a copy was made on day 10 at 03:00; the clock is a number of minutes since then
        let ok = Some(at(10, 3, 0));
        assert!(
            !due(at(10, 3, 1), ok, Some(60), 3600),
            "already copied today"
        );
        assert!(
            !due(at(11, 2, 59), ok, Some(23 * 3600), 3600),
            "before 03:00"
        );
        assert!(due(at(11, 3, 0), ok, Some(24 * 3600), 3600), "03:00 sharp");
        // the hub was down all of day 11 and starts on day 12 at 09:12: the first tick copies
        assert!(due(at(12, 9, 12), ok, Some(54 * 3600), 3600));
        // never copied: a hub started at 14:00 copies, one started at 01:00 waits for 03:00
        assert!(due(at(5, 14, 0), None, None, 3600));
        assert!(!due(at(5, 1, 0), None, None, 3600));
        // a failed try is not repeated every tick
        assert!(!due(at(12, 9, 13), ok, Some(60), 3600));
        assert!(due(at(12, 10, 13), ok, Some(RETRY_AFTER), 3600));
    }

    /// Pattern D (pure): no clock, no order; one task whose copy panics.
    #[test]
    fn a_panicking_copy_does_not_stop_the_next_nightly() {
        let rt = saman::Executor::new(1).unwrap();
        rt.block_on(async {
            assert!(begin(), "the first nightly starts");
            let panicked = crate::clock::spawn_untracked(
                module_path!(),
                guarded(async { panic!("the copy panicked") }),
            )
            .await;
            assert!(panicked.is_err(), "the copy task panicked");
            assert!(begin(), "the next nightly can start after a panic");
            finish();
        });
    }

    #[test]
    fn local_days_differ_and_minutes_stay_in_a_day() {
        let a = local(1_700_000_000);
        let b = local(1_700_000_000 + 86400);
        assert_eq!(b.day, a.day + 1);
        assert!(a.minute < 1440);
    }

    #[test]
    fn copies_lists_the_nightlies_newest_first_and_skips_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            copies(&dir.path().join("none")).unwrap_err().kind(),
            villa::Kind::NotFound
        );
        let at = |name: &str, secs: u64| {
            let p = dir.path().join(name);
            eitri::fs::write(&p, b"x").unwrap();
            std::fs::File::open(&p)
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs))
                .unwrap();
            p
        };
        let old = at("work-20261001.db", 1_000);
        let new = at("work-20261003.db", 3_000);
        let tie = at("work-20261002.db", 3_000);
        at("notes.txt", 9_000);
        assert_eq!(
            copies(dir.path()).unwrap(),
            [(new, 3_000), (tie, 3_000), (old, 1_000)]
        );
        assert_eq!(newest_copy(dir.path()), Some(3_000));
    }

    #[test]
    fn the_newest_copy_skips_other_files() {
        let dir = tempfile::tempdir().unwrap();
        eitri::fs::write(dir.path().join("notes.txt"), b"x").unwrap();
        assert_eq!(newest_copy(dir.path()), None);
        eitri::fs::write(dir.path().join("work-20261023.db"), b"x").unwrap();
        assert!(newest_copy(dir.path()).is_some());
    }
}

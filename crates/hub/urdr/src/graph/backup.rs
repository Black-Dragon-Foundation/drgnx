//! Backups (Task 7; storage §8.1): `VACUUM INTO` from a read connection, an integrity check of the copy, rotation.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use stund::Instant;

use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};

use super::pool::ReadPool;

/// What a backup or a check did, for the doctor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub path: PathBuf,
    pub ok: bool,
    pub error: Option<String>,
    pub bytes: u64,
    pub ms: f64,
}

/// How many backups rotation keeps: the one policy of every backup that urdr rotates (runner disk spec §12). Its numbers
/// are the hub's `disk.kinds.store-backup` settings (`forseti::disk::policy::rotation`); urdr holds none of its own. The
/// nightly copies of `work.db` and the records backups (`records-backup/<date>`) keep the newest `daily` and the
/// `weekly` newest Sundays; the update's backup sets (`backup/pre-<commit>/`) keep the newest `sets`, and the oldest of
/// those goes while they use more than `max_bytes`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    pub daily: u32,
    /// The Sundays.
    pub weekly: u32,
    /// The update's backup sets kept.
    pub sets: u32,
    /// What the kept update sets may use together; the newest set stays whatever its size.
    pub max_bytes: u64,
}

/// Make DIR (and its parents) if missing, and set DIR to 0700.
pub(crate) fn private_dir(b: &saman::Blocking, dir: &Path) -> std::io::Result<()> {
    eitri::fs::create_dir_all(b, dir)?;
    eitri::fs::set_permissions(b, dir, std::fs::Permissions::from_mode(0o700))
}

/// DEST with `.tmp` appended to its file name.
pub(crate) fn tmp_of(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    dest.with_file_name(name)
}

/// Remove the file at PATH if it is there; a file that cannot be removed is logged, never the caller's error (the
/// caller is already reporting the failure that made it a leftover).
pub(crate) fn discard(b: &saman::Blocking, path: &Path) {
    match eitri::fs::remove_file(b, path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "a leftover file could not be removed")
        }
    }
}

fn size(b: &saman::Blocking, path: &Path) -> u64 {
    eitri::fs::metadata(b, path).map_or(0, |m| m.len())
}

fn report(
    b: &saman::Blocking,
    path: PathBuf,
    started: Instant,
    result: Result<(), String>,
) -> Report {
    let bytes = if result.is_ok() { size(b, &path) } else { 0 };
    report_sized(path, started, result, bytes)
}

/// [`report`] for a caller that has no token: it asked the copy's size on a pool thread.
fn report_sized(path: PathBuf, started: Instant, result: Result<(), String>, bytes: u64) -> Report {
    let ok = result.is_ok();
    Report {
        bytes,
        path,
        ok,
        error: result.err(),
        ms: started.elapsed().as_secs_f64() * 1000.0,
    }
}

/// The copies running on one pool, by destination, with the means to interrupt each (a `VACUUM INTO` of a large store
/// runs for as long as the store is big: a stop must not wait for it).  The pool they run on owns it
/// ([`ReadPool::copies`]).
#[derive(Default)]
pub struct Copies {
    running: Mutex<Vec<(PathBuf, rusqlite::InterruptHandle)>>,
    /// Set by [`Copies::interrupt_all`] (the hub stopping): no copy starts, and one running is interrupted.
    stopping: AtomicBool,
}

/// What a copy that was interrupted reports.
const INTERRUPTED: &str = "interrupted: the hub is stopping";

impl Copies {
    /// The hub stops: every copy running is interrupted (its `.tmp` is removed, no partial copy is left) and none
    /// starts after.
    pub fn interrupt_all(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        for (_, h) in saman::lock(&self.running).iter() {
            h.interrupt();
        }
    }

    /// The copy to DEST, interrupted: the connection that runs it is told to stop at its next step.
    pub fn interrupt(&self, dest: &Path) {
        for (d, h) in saman::lock(&self.running).iter() {
            if d == dest {
                h.interrupt();
            }
        }
    }

    fn stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }
}

/// A copy to a destination is running while this lives.
struct Running<'a>(&'a Copies, PathBuf);

impl<'a> Running<'a> {
    fn new(copies: &'a Copies, dest: &Path, conn: &Connection) -> Running<'a> {
        saman::lock(&copies.running).push((dest.to_path_buf(), conn.get_interrupt_handle()));
        Running(copies, dest.to_path_buf())
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let mut r = saman::lock(&self.0.running);
        if let Some(i) = r.iter().position(|(d, _)| *d == self.1) {
            r.remove(i);
        }
    }
}

/// `VACUUM INTO` DEST (through `DEST.tmp`, then renamed), from a pool connection. A copy already at DEST is replaced
/// only when the new one passed [`check`] (run on `DEST.tmp` before the rename); a failed check deletes the tmp and
/// leaves DEST as it was. DEST's directory is made 0700, the copy 0600.
pub async fn vacuum_into(pool: &ReadPool, dest: PathBuf) -> Report {
    vacuum_verified(pool, dest, check_inner).await
}

async fn vacuum_verified(
    pool: &ReadPool,
    dest: PathBuf,
    verify: fn(Option<&Copies>, &Path) -> Result<(), String>,
) -> Report {
    let started = Instant::now();
    let target = dest.clone();
    let tmp = tmp_of(&dest);
    let copies = pool.copies().clone();
    let done = pool
        .with(move |b, conn| -> Result<(), String> {
            if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
                private_dir(b, parent).map_err(|e| e.to_string())?;
            }
            match eitri::fs::remove_file(b, &tmp) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.to_string()),
            }
            if copies.stopping() {
                return Err(INTERRUPTED.to_string());
            }
            let _running = Running::new(&copies, &target, conn);
            #[cfg(test)]
            tests::hold_if_hooked(conn, &target);
            let copied = conn
                .execute("VACUUM INTO ?1", [tmp.to_string_lossy().as_ref()])
                .map_err(|e| e.to_string())
                .and_then(|_| {
                    eitri::fs::set_permissions(b, &tmp, std::fs::Permissions::from_mode(0o600))
                        .map_err(|e| e.to_string())
                })
                .and_then(|_| {
                    if copies.stopping() {
                        Err(INTERRUPTED.to_string())
                    } else {
                        verify(Some(&copies), &tmp)
                    }
                })
                .and_then(|_| eitri::rename_file(b, &tmp, &target).map_err(|e| e.to_string()));
            if copied.is_err() {
                discard(b, &tmp);
            }
            copied
        })
        .await;
    let result = match done {
        Ok(r) => r,
        Err(e) => Err(e.to_string()),
    };
    let bytes = if result.is_ok() {
        let copy = dest.clone();
        pool.with(move |b, _| size(b, &copy)).await.unwrap_or(0)
    } else {
        0
    };
    report_sized(dest, started, result, bytes)
}

fn check_inner(copies: Option<&Copies>, dest: &Path) -> Result<(), String> {
    // Read-write on our own copy: FTS5's `integrity-check` is an INSERT, which a read-only connection refuses.
    let conn = Connection::open_with_flags(
        dest,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| e.to_string())?;
    // the stop interrupts the check of a large copy too
    let _running = copies.map(|c| Running::new(c, dest, &conn));
    let mut stmt = conn
        .prepare("pragma integrity_check")
        .map_err(|e| e.to_string())?;
    let lines: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    if lines != ["ok"] {
        return Err(format!("integrity_check: {}", lines.join("; ")));
    }
    drop(stmt);
    conn.execute(
        "insert into entity_fts(entity_fts, rank) values('integrity-check', 0)",
        [],
    )
    .map_err(|e| format!("fts integrity-check: {e}"))?;
    Ok(())
}

/// `integrity_check` and the FTS index check of the copy DEST; a failed check deletes it (an older copy at another
/// name stays).
pub fn check(b: &saman::Blocking, dest: &Path) -> Report {
    let started = Instant::now();
    let result = check_inner(None, dest);
    if result.is_err() {
        discard(b, dest);
    }
    report(b, dest.to_path_buf(), started, result)
}

/// `work-YYYYMMDD.db` → (date as a number, is a Sunday).
fn parse_name(name: &str) -> Option<(u32, bool)> {
    let digits = name.strip_prefix("work-")?.strip_suffix(".db")?;
    if digits.len() != 8 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u32 = digits.parse().ok()?;
    let (y, m, d) = (
        i64::from(n / 10_000),
        i64::from(n / 100 % 100),
        i64::from(n % 100),
    );
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // 1970-01-01 was a Thursday; 0 = Sunday.
    Some((n, (stund::days_from_civil(y, m, d) + 4).rem_euclid(7) == 0))
}

/// `YYYY-MM-DD` or `YYYY-MM-DD-N` (a second backup of a day) → (the date and N as a number, is a Sunday).
fn parse_dated(name: &str) -> Option<(u64, bool)> {
    let (date, seq) = match name.split('-').collect::<Vec<_>>().as_slice() {
        [y, m, d] => (format!("{y}{m}{d}"), 0),
        [y, m, d, n] => (
            format!("{y}{m}{d}"),
            n.parse::<u64>().ok().filter(|n| *n < 100)?,
        ),
        _ => return None,
    };
    let whole = name.split('-').take(3).map(str::len).collect::<Vec<_>>();
    if whole != [4, 2, 2] {
        return None;
    }
    let (n, sunday) = parse_name(&format!("work-{date}.db"))?;
    Some((u64::from(n) * 100 + seq, sunday))
}

/// The paths in ITEMS (newest first: their key, whether a Sunday) that POLICY does not keep: the newest `daily`, and the
/// newest `weekly` Sundays among the rest too.
fn unkept(mut items: Vec<(u64, bool, PathBuf)>, policy: Policy) -> Vec<PathBuf> {
    items.sort_by_key(|a| std::cmp::Reverse(a.0));
    let mut sundays = 0;
    let mut out = Vec::new();
    for (i, (_, sunday, path)) in items.into_iter().enumerate() {
        let mut keep = i < policy.daily as usize;
        if sunday {
            if sundays < policy.weekly {
                keep = true;
            }
            sundays += 1;
        }
        if !keep {
            out.push(path);
        }
    }
    out
}

/// Keep POLICY's `work-YYYYMMDD.db` copies in DIR (made 0700), never touching other names; the files removed.
/// Kept: the newest `daily` copies, and the newest `weekly` Sundays among the rest too.
pub fn rotate(b: &saman::Blocking, dir: &Path, policy: Policy) -> std::io::Result<Vec<PathBuf>> {
    private_dir(b, dir)?;
    let mut copies: Vec<(u64, bool, PathBuf)> = Vec::new();
    for entry in eitri::fs::read_dir(b, dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if let Some((n, sunday)) = name.to_str().and_then(parse_name) {
            copies.push((u64::from(n), sunday, entry.path()));
        }
    }
    let removed = unkept(copies, policy);
    for path in &removed {
        eitri::fs::remove_file(b, path)?;
    }
    Ok(removed)
}

/// The entries of DIR; none for a folder that is not there.
fn entries_of(b: &saman::Blocking, dir: &Path) -> std::io::Result<Vec<std::fs::DirEntry>> {
    match eitri::fs::read_dir(b, dir) {
        Ok(rd) => rd.collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// Removes the folder NAME of DIR whole (the engine's one removal, no link followed).
fn remove_folder(b: &saman::Blocking, dir: &Path, path: &Path) -> std::io::Result<()> {
    let name = path.file_name().unwrap_or_default();
    eitri::remove_tree(b, dir, Path::new(name))
}

/// Keep POLICY's records backups in DIR (`<date>` and `<date>-<n>` folders, as `YYYY-MM-DD`): the same rule as
/// [`rotate`]. Other names stay untouched. The folders removed.
pub fn rotate_dated(
    b: &saman::Blocking,
    dir: &Path,
    policy: Policy,
) -> std::io::Result<Vec<PathBuf>> {
    let mut backups: Vec<(u64, bool, PathBuf)> = Vec::new();
    for entry in entries_of(b, dir)? {
        let name = entry.file_name();
        let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
        if let (true, Some((key, sunday))) = (is_dir, name.to_str().and_then(parse_dated)) {
            backups.push((key, sunday, entry.path()));
        }
    }
    let removed = unkept(backups, policy);
    for path in &removed {
        remove_folder(b, dir, path)?;
    }
    Ok(removed)
}

/// The bytes the files under PATH say they have (their length, no link followed).
fn apparent_bytes(b: &saman::Blocking, path: &Path) -> u64 {
    let Ok(md) = eitri::fs::symlink_metadata(b, path) else {
        return 0;
    };
    if !md.is_dir() {
        return md.len();
    }
    entries_of(b, path)
        .unwrap_or_default()
        .iter()
        .map(|e| apparent_bytes(b, &e.path()))
        .sum()
}

/// Keep POLICY's update backup sets in DIR (`pre-<commit>` folders): the newest `sets` (by their time), then the oldest
/// of those goes while they use more than `max_bytes` (the newest never goes). The folders removed.
pub fn rotate_sets(
    b: &saman::Blocking,
    dir: &Path,
    policy: Policy,
) -> std::io::Result<Vec<PathBuf>> {
    use std::os::unix::fs::MetadataExt;
    // (time, path, bytes), newest first
    let mut sets: Vec<(i64, PathBuf, u64)> = Vec::new();
    for entry in entries_of(b, dir)? {
        let is_set = entry.file_type().is_ok_and(|t| t.is_dir())
            && entry
                .file_name()
                .to_str()
                .is_some_and(|n| n.starts_with("pre-"));
        if is_set && let Ok(md) = entry.metadata() {
            let path = entry.path();
            let bytes = apparent_bytes(b, &path);
            sets.push((md.mtime(), path, bytes));
        }
    }
    sets.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let mut removed: Vec<PathBuf> = Vec::new();
    while sets.len() > policy.sets.max(1) as usize {
        removed.extend(sets.pop().map(|s| s.1));
    }
    while sets.len() > 1 && sets.iter().map(|s| s.2).sum::<u64>() > policy.max_bytes {
        removed.extend(sets.pop().map(|s| s.1));
    }
    for path in &removed {
        remove_folder(b, dir, path)?;
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A test's hold on the copy to a destination: its first progress step signals `started` and waits for `go`.
    pub(super) struct Hold {
        started: std::sync::mpsc::Sender<()>,
        go: std::sync::Arc<(Mutex<bool>, std::sync::Condvar)>,
    }

    pub(super) static HOLDS: Mutex<Vec<(PathBuf, std::sync::Arc<Hold>)>> = Mutex::new(Vec::new());

    pub(super) fn hold_if_hooked(conn: &mut Connection, dest: &Path) {
        let Some(h) = saman::lock(&HOLDS)
            .iter()
            .find(|(d, _)| d == dest)
            .map(|(_, h)| h.clone())
        else {
            return;
        };
        let first = AtomicBool::new(true);
        conn.progress_handler(
            1,
            Some(move || {
                if first.swap(false, Ordering::SeqCst) {
                    saman::delivered(h.started.send(()), "test: the copy started");
                    let (m, c) = &*h.go;
                    let mut go = saman::lock(m);
                    while !*go {
                        go = c.wait(go).unwrap();
                    }
                }
                false
            }),
        )
        .expect("the test's progress handler installs (without it the copy is never held)");
    }
    use crate::graph::tx::{Class, TxMeta};
    use crate::graph::writer::Writer;
    use crate::graph::writer::tests::{opts, rule};

    #[test]
    fn vacuum_into_from_a_read_connection_under_writes() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("work.db");
                let (w, h) = Writer::spawn(b, &path, opts(256, 1), rule()).unwrap();
                h.write(TxMeta::new("u", Class::User, "t"), |tx| {
                    tx.sql().execute(
                        "insert into t (v, tx) values (0, ?1)",
                        rusqlite::params![tx.id()],
                    )?;
                    Ok(())
                })
                .await
                .unwrap();
                let pool = ReadPool::open(&path, 2);
                let writes = {
                    let h = h.clone();
                    saman::spawn("urdr-test", async move {
                        for i in 0..1_000i64 {
                            h.write(TxMeta::new("u", Class::User, "t"), move |tx| {
                                tx.sql().execute(
                                    "insert into t (v, tx) values (?1, ?2)",
                                    rusqlite::params![i, tx.id()],
                                )?;
                                Ok(())
                            })
                            .await
                            .unwrap();
                        }
                    })
                };
                let dest = dir.path().join("backup").join("work-20261023.db");
                let r = vacuum_into(&pool, dest.clone()).await;
                assert!(r.ok, "{r:?}");
                assert!(r.bytes > 0);
                writes.await.unwrap();
                let c = check(b, &dest);
                assert!(c.ok, "{c:?}");
                assert!(eitri::fs::present_async(&dest).await);
                assert!(!eitri::fs::present_async(&tmp_of(&dest)).await);
                let mode = eitri::fs::metadata_async(dest.parent().unwrap())
                    .await
                    .unwrap()
                    .permissions()
                    .mode();
                assert_eq!(mode & 0o777, 0o700);
                let copy = Connection::open(&dest).unwrap();
                let n: i64 = copy
                    .query_row("select count(*) from t", [], |r| r.get(0))
                    .unwrap();
                assert!((1..=1_001).contains(&n));
                drop(h);
                w.shutdown();
            })
        })
        .unwrap();
    }

    /// A copy that runs long (held in its first step here) is interrupted by `interrupt`: it returns at once as failed
    /// and leaves nothing behind, no `.tmp` and no half copy at its destination; the stop does not wait for it.
    #[test]
    fn an_interrupted_copy_ends_at_once_and_leaves_no_partial_file() {
        saman::entry(|b2| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("work.db");
                let (w, h) = Writer::spawn(b2, &path, opts(256, 1), rule()).unwrap();
                h.tick().await;
                let pool = ReadPool::open(&path, 1);
                let dest = dir.path().join("backup").join("work-20261024.db");
                let (started, seen) = std::sync::mpsc::channel();
                let go = std::sync::Arc::new((Mutex::new(false), std::sync::Condvar::new()));
                saman::lock(&HOLDS).push((
                    dest.clone(),
                    std::sync::Arc::new(Hold {
                        started,
                        go: go.clone(),
                    }),
                ));
                let d = dest.clone();
                let p = pool.clone();
                let copy = saman::spawn("urdr-test", async move { vacuum_into(&p, d).await });
                // the copy is in its first step, held: it cannot finish by itself now
                saman::spawn_blocking("urdr-test", move |b| saman::recv(b, &seen).unwrap())
                    .await
                    .unwrap();
                pool.copies().interrupt(&dest);
                {
                    let (m, c) = &*go;
                    *saman::lock(m) = true;
                    c.notify_all();
                }
                let r = copy.await.unwrap();
                assert!(!r.ok, "{r:?}");
                assert!(
                    r.error.as_deref().unwrap_or("").contains("interrupt"),
                    "{r:?}"
                );
                assert!(
                    !eitri::fs::present_async(&dest).await,
                    "no copy at the destination"
                );
                assert!(
                    !eitri::fs::present_async(&tmp_of(&dest)).await,
                    "no partial file"
                );
                drop(h);
                w.shutdown();
            })
        })
        .unwrap();
    }

    #[test]
    fn a_failed_check_keeps_the_previous_copy() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("work.db");
                let (w, h) = Writer::spawn(b, &path, opts(256, 1), rule()).unwrap();
                h.tick().await;
                let pool = ReadPool::open(&path, 1);
                let backups = dir.path().join("backup");
                let old = backups.join("work-20261022.db");
                let new = backups.join("work-20261023.db");
                assert!(vacuum_into(&pool, old.clone()).await.ok);
                assert!(check(b, &old).ok);
                assert!(vacuum_into(&pool, new.clone()).await.ok);
                // Damage the new copy: zero a run of pages after the header.
                {
                    let mut bytes = eitri::read_file_async(&new, crate::graph::READ_CAP)
                        .await
                        .unwrap();
                    if bytes.len() < 4096 + 8192 {
                        bytes.resize(4096 + 8192, 0);
                    }
                    bytes[4096..4096 + 8192].fill(0xAB);
                    eitri::replace_file_async(&new, &bytes).await.unwrap();
                }
                let c = check(b, &new);
                assert!(!c.ok);
                assert!(c.error.is_some());
                assert!(
                    !eitri::fs::present_async(&new).await,
                    "the failed copy is deleted"
                );
                assert!(
                    eitri::fs::present_async(&old).await,
                    "the previous copy stays"
                );
                assert!(check(b, &old).ok);
                drop(h);
                w.shutdown();
            })
        })
        .unwrap();
    }

    #[test]
    fn a_same_day_backup_that_fails_its_check_keeps_the_existing_copy() {
        saman::entry(|b| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("work.db");
                let (w, h) = Writer::spawn(b, &path, opts(256, 1), rule()).unwrap();
                h.tick().await;
                let pool = ReadPool::open(&path, 1);
                let dest = dir.path().join("backup").join("work-20261023.db");
                assert!(vacuum_into(&pool, dest.clone()).await.ok);
                let before = eitri::fs::read_async(&dest).await.unwrap();
                let r = vacuum_verified(&pool, dest.clone(), |_, _| Err("bad copy".into())).await;
                assert!(!r.ok);
                assert_eq!(r.error.as_deref(), Some("bad copy"));
                assert_eq!(eitri::fs::read_async(&dest).await.unwrap(), before);
                assert!(!eitri::fs::present_async(&tmp_of(&dest)).await);
                drop(h);
                w.shutdown();
            })
        })
        .unwrap();
    }

    /// A policy the tests give: urdr has none of its own.
    fn policy() -> Policy {
        Policy {
            daily: 7,
            weekly: 4,
            sets: 3,
            max_bytes: 5 << 30,
        }
    }

    #[test]
    fn rotation_keeps_7_daily_4_weekly() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let backups = dir.path().join("backup");
            eitri::fs::create_dir_all(b, &backups).unwrap();
            // 60 days from 2026-09-01 (a Tuesday) to 2026-10-30.
            let mut names = Vec::new();
            let first = stund::days_from_civil(2026, 9, 1);
            for d in first..first + 60 {
                let (y, m, dd) = stund::civil_from_days(d);
                names.push(format!("work-{y:04}{m:02}{dd:02}.db"));
            }
            for n in &names {
                eitri::replace_file(b, &backups.join(n), b"x").unwrap();
            }
            eitri::replace_file(b, &backups.join("notes.txt"), b"x").unwrap();
            let removed = rotate(b, &backups, policy()).unwrap();
            let mut left: Vec<String> = eitri::fs::read_dir(b, &backups)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            left.sort();
            assert!(left.contains(&"notes.txt".to_string()));
            let dated: Vec<&String> = left.iter().filter(|n| parse_name(n).is_some()).collect();
            // The newest 7 days are all kept.
            for n in names.iter().rev().take(7) {
                assert!(left.contains(n), "{n} should stay");
            }
            // Plus the 4 newest Sundays; the dated set is exactly daily ∪ 4 Sundays.
            let sundays: Vec<&String> = names
                .iter()
                .rev()
                .filter(|n| parse_name(n).unwrap().1)
                .take(4)
                .collect();
            let mut want: Vec<&String> = names.iter().rev().take(7).chain(sundays).collect();
            want.sort();
            want.dedup();
            assert_eq!(dated, want);
            assert_eq!(removed.len(), 60 - want.len());
            // Idempotent.
            assert!(rotate(b, &backups, policy()).unwrap().is_empty());
            let mode = eitri::fs::metadata(b, &backups)
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700);
        })
        .unwrap();
    }

    fn names_in(b: &saman::Blocking, dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = eitri::fs::read_dir(b, dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        v.sort();
        v
    }

    /// The set DIR/NAME, a sparse file of BYTES apparent bytes inside, its folder time SECS seconds after a fixed start.
    fn set(b: &saman::Blocking, dir: &Path, name: &str, bytes: u64, secs: u64) {
        let d = dir.join(name);
        eitri::fs::create_dir_all(b, &d).unwrap();
        eitri::fs::append(b, d.join("t.db"), true)
            .unwrap()
            .set_len(bytes)
            .unwrap();
        let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000 + secs);
        eitri::fs::open(b, &d).unwrap().set_modified(when).unwrap();
    }

    /// [D] a temp folder (runner disk spec §12): one policy (7 daily, 4 weekly, 3 sets, 5 GiB) rotates the nightly
    /// copies, the records backups (`<date>` folders, a second one of a day as `<date>-2`) and the update's sets; each
    /// leaves the names that are not its own alone, and the newest set stays whatever its size.
    #[test]
    fn one_backup_policy_serves_nightly_records_and_update_sets() {
        saman::entry(one_policy_serves_all).unwrap();
    }

    fn one_policy_serves_all(b: &saman::Blocking) {
        let p = policy();
        let d = tempfile::tempdir().unwrap();
        // 2026-10-01 is a Thursday: the Sundays are the 4th and the 11th
        let nightly = d.path().join("nightly");
        let records = d.path().join("records");
        eitri::fs::create_dir_all(b, &records).unwrap();
        eitri::fs::create_dir_all(b, &nightly).unwrap();
        for day in 1..=12u32 {
            eitri::replace_file(b, &nightly.join(format!("work-202610{day:02}.db")), b"x").unwrap();
            eitri::fs::create_dir_all(b, records.join(format!("2026-10-{day:02}"))).unwrap();
        }
        eitri::fs::create_dir_all(b, records.join("2026-10-12-2")).unwrap();
        eitri::fs::create_dir_all(b, records.join("notes")).unwrap();
        // the newest 7 days, plus the Sundays among the rest: the 4th and the 11th are within or newest; 6 down to 1 go
        // but the 4th (a Sunday) stays
        let gone_nightly = rotate(b, &nightly, p).unwrap();
        assert_eq!(gone_nightly.len(), 4, "{gone_nightly:?}");
        assert_eq!(
            names_in(b, &nightly),
            [
                "work-20261004.db",
                "work-20261006.db",
                "work-20261007.db",
                "work-20261008.db",
                "work-20261009.db",
                "work-20261010.db",
                "work-20261011.db",
                "work-20261012.db"
            ]
        );
        let gone_records = rotate_dated(b, &records, p).unwrap();
        assert_eq!(gone_records.len(), 5, "{gone_records:?}");
        assert_eq!(
            names_in(b, &records),
            [
                "2026-10-04",
                "2026-10-07",
                "2026-10-08",
                "2026-10-09",
                "2026-10-10",
                "2026-10-11",
                "2026-10-12",
                "2026-10-12-2",
                "notes"
            ]
        );
        // the sets: the newest 3 stay; of those the oldest goes while they use over 5 GiB; a set alone over it stays
        let sets = d.path().join("sets");
        let gib = 1u64 << 30;
        for (n, name) in ["pre-a", "pre-b", "pre-c", "pre-d", "pre-e"]
            .iter()
            .enumerate()
        {
            set(b, &sets, name, 2 * gib, n as u64 + 1);
        }
        eitri::fs::create_dir_all(b, sets.join("other")).unwrap();
        let gone_sets = rotate_sets(b, &sets, p).unwrap();
        assert_eq!(gone_sets.len(), 3, "{gone_sets:?}");
        assert_eq!(names_in(b, &sets), ["other", "pre-d", "pre-e"]);
        let alone = d.path().join("alone");
        set(b, &alone, "pre-x", 6 * gib, 1);
        assert!(rotate_sets(b, &alone, p).unwrap().is_empty());
        assert_eq!(names_in(b, &alone), ["pre-x"]);
    }
}

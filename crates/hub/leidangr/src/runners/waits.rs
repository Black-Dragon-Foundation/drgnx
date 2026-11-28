//! The operator's view of waits (Task 33): what a waiting job says when its wait starts, changes and goes on, the wait
//! history in `runtime.db` (`rq_wait`, migration 18) that `jobs why` shows, a waiter's place line, and the stuck report a
//! guard stop leaves as a file.
//!
//! The log is pure: it is told what each waiting job waits for and when, and answers with what to say and which rows
//! to keep. The queue feeds it; the storage functions take a connection, so a test runs them on a fresh `runtime.db`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// How often a wait that goes on is said again, seconds (the user, 2026-11-06).
pub const REPEAT_S: u64 = 300;

/// How long the history keeps a wait after it ended, seconds.
pub const KEEP_S: u64 = 14 * 24 * 3600;

/// One wait of one job, as `rq_wait` keeps it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitRow {
    pub job: String,
    /// When it began (epoch seconds).
    pub at: u64,
    /// What it waited for, in words that do not change with the numbers in them.
    pub kind: String,
    /// The reason as it was when the wait began.
    pub reason: String,
    /// When it ended; none while it goes on.
    pub ended: Option<u64>,
}

/// What a reason text is about: the text without its digits, so "needs 8000 MiB, 4000 free" and "needs 8000 MiB, 4100
/// free" are one kind and a move to "the machine is on battery" is another.
pub fn kind_of(reason: &str) -> String {
    let bare: String = reason
        .chars()
        .map(|c| if c.is_ascii_digit() { ' ' } else { c })
        .collect();
    bare.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What one look at a waiting job came to: the line to say (if any) and the rows to write.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    pub say: Option<String>,
    pub rows: Vec<WaitRow>,
}

struct Open {
    at: u64,
    kind: String,
    reason: String,
    said: u64,
}

/// The most closed waits kept in memory per job (the database keeps them all for 14 days).
const RECENT: usize = 8;

/// The waits that go on now, and each job's last closed ones (what `why` shows without a read of the database).
#[derive(Default)]
pub struct WaitLog {
    open: BTreeMap<String, Open>,
    closed: BTreeMap<String, Vec<WaitRow>>,
}

impl WaitLog {
    /// JOB waits for REASON at NOW. The first look says it (start), a look at another kind says it again (change), and
    /// a wait that goes on is said every [`REPEAT_S`] seconds.
    pub fn observe(&mut self, job: &str, reason: &str, now: u64) -> Seen {
        let kind = kind_of(reason);
        match self.open.get_mut(job) {
            None => {
                self.open.insert(
                    job.to_string(),
                    Open {
                        at: now,
                        kind: kind.clone(),
                        reason: reason.to_string(),
                        said: now,
                    },
                );
                Seen {
                    say: Some(format!("job {job} waits: {reason}")),
                    rows: vec![row(job, now, &kind, reason, None)],
                }
            }
            Some(o) if o.kind != kind => {
                let closed = row(job, o.at, &o.kind, &o.reason, Some(now));
                *o = Open {
                    at: now,
                    kind: kind.clone(),
                    reason: reason.to_string(),
                    said: now,
                };
                let list = self.closed.entry(job.to_string()).or_default();
                list.push(closed.clone());
                if list.len() > RECENT {
                    list.remove(0);
                }
                Seen {
                    say: Some(format!("job {job} now waits: {reason}")),
                    rows: vec![closed, row(job, now, &kind, reason, None)],
                }
            }
            Some(o) if now.saturating_sub(o.said) >= REPEAT_S => {
                o.said = now;
                Seen {
                    say: Some(format!(
                        "job {job} still waits ({} min): {reason}",
                        now.saturating_sub(o.at) / 60
                    )),
                    rows: vec![],
                }
            }
            Some(_) => Seen::default(),
        }
    }

    /// JOB no longer waits at NOW (it started, or ended): its open wait is closed.
    pub fn end(&mut self, job: &str, now: u64) -> Option<WaitRow> {
        let closed = self
            .open
            .remove(job)
            .map(|o| row(job, o.at, &o.kind, &o.reason, Some(now)))?;
        let list = self.closed.entry(job.to_string()).or_default();
        list.push(closed.clone());
        if list.len() > RECENT {
            list.remove(0);
        }
        Some(closed)
    }

    /// JOB's closed waits, then the one that goes on, as `jobs why` words them.
    pub fn lines(&self, job: &str, now: u64) -> Vec<String> {
        let mut rows = self.closed.get(job).cloned().unwrap_or_default();
        if let Some(o) = self.open.get(job) {
            rows.push(row(job, o.at, &o.kind, &o.reason, None));
        }
        history_lines(&rows, now)
    }

    /// The jobs whose wait goes on.
    pub fn open_jobs(&self) -> Vec<String> {
        self.open.keys().cloned().collect()
    }

    /// Forgets the jobs not in LIVE (their rows are in the database).
    pub fn retain(&mut self, live: &[String]) {
        self.closed.retain(|j, _| live.contains(j));
    }
}

fn row(job: &str, at: u64, kind: &str, reason: &str, ended: Option<u64>) -> WaitRow {
    WaitRow {
        job: job.to_string(),
        at,
        kind: kind.to_string(),
        reason: reason.to_string(),
        ended,
    }
}

/// Keeps ROWS (an open wait is written again when it closes).
pub fn save(c: &urdr::Connection, rows: &[WaitRow]) -> Result<(), urdr::Error> {
    for r in rows {
        c.execute(
            "insert or replace into rq_wait(job, at, kind, reason, ended) values (?1, ?2, ?3, ?4, ?5)",
            (&r.job, r.at as i64, &r.kind, &r.reason, r.ended.map(|e| e as i64)),
        )?;
    }
    Ok(())
}

/// JOB's waits, oldest first.
pub fn history(c: &urdr::Connection, job: &str) -> Result<Vec<WaitRow>, urdr::Error> {
    let mut st =
        c.prepare("select job, at, kind, reason, ended from rq_wait where job = ?1 order by at")?;
    let rows = st
        .query_map([job], |r| {
            Ok(WaitRow {
                job: r.get(0)?,
                at: r.get::<_, i64>(1)?.max(0) as u64,
                kind: r.get(2)?,
                reason: r.get(3)?,
                ended: r.get::<_, Option<i64>>(4)?.map(|e| e.max(0) as u64),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Drops the waits that ended more than [`KEEP_S`] before NOW.
pub fn prune(c: &urdr::Connection, now: u64) -> Result<usize, urdr::Error> {
    Ok(c.execute(
        "delete from rq_wait where ended is not null and ended < ?1",
        [now.saturating_sub(KEEP_S) as i64],
    )?)
}

/// `jobs why`'s history lines: each wait with its length ("waited 12 min for ...", "waits since ...").
pub fn history_lines(rows: &[WaitRow], now: u64) -> Vec<String> {
    rows.iter()
        .map(|r| match r.ended {
            Some(e) => format!("waited {} for: {}", span(e.saturating_sub(r.at)), r.reason),
            None => format!(
                "waiting for {}: {}",
                span(now.saturating_sub(r.at)),
                r.reason
            ),
        })
        .collect()
}

fn span(s: u64) -> String {
    if s < 60 {
        format!("{s} s")
    } else {
        format!("{} min", s / 60)
    }
}

/// A waiter's place line: "3rd of 7, oldest first; the head needs 8000 MiB". PLACE counts from 1; the head's need is
/// said for every waiter but the head itself.
pub fn place_line(place: usize, total: usize, head_need_mib: Option<u64>) -> String {
    let ord = ordinal(place);
    match (place, head_need_mib) {
        (p, Some(n)) if p > 1 => {
            format!("{ord} of {total}, oldest first; the head needs {n} MiB")
        }
        _ => format!("{ord} of {total}, oldest first"),
    }
}

fn ordinal(n: usize) -> String {
    let suffix = match (n % 100, n % 10) {
        (11..=13, _) => "th",
        (_, 1) => "st",
        (_, 2) => "nd",
        (_, 3) => "rd",
        _ => "th",
    };
    format!("{n}{suffix}")
}

/// Waiters' places: for each job of WAITING (`(id, submitted)`), its place among the waiters, oldest first (ties by
/// id). Returns `(id, place, total)`.
pub fn places(waiting: &[(String, u64)]) -> Vec<(String, usize, usize)> {
    let mut order: Vec<&(String, u64)> = waiting.iter().collect();
    order.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    let total = order.len();
    order
        .into_iter()
        .enumerate()
        .map(|(i, (id, _))| (id.clone(), i + 1, total))
        .collect()
}

/// Where a stuck report for JOB at NOW is kept: `<DIR>/<time>-<job>.txt`.
pub fn report_path(dir: &Path, now: u64, job: &str) -> PathBuf {
    let safe: String = job
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    dir.join(format!("{now}-{safe}.txt"))
}

/// The line `jobs --once` shows for local job JOB under the progress guard.
pub fn guard_line(job: &str, silent_s: u64, cpu_pct: u64, left_s: u64) -> String {
    format!(
        "guard {job}: silent {} min, cpu {cpu_pct}%, {} min left",
        silent_s / 60,
        left_s / 60
    )
}

/// A stuck report written: BODY in [`report_path`], the folder made as needed; the path, and the one notice line that
/// names it.
pub fn write_report(
    dir: &Path,
    now: u64,
    job: &str,
    why: &str,
    body: &str,
) -> villa::Result<(PathBuf, String)> {
    std::fs::create_dir_all(dir)?;
    let path = report_path(dir, now, job);
    eitri::replace_file(
        &path,
        format!("job {job} stopped: {why}\n\n{body}\n").as_bytes(),
    )
    .map_err(|e| villa::Error::io(format!("the stuck report {}: {e}", path.display())))?;
    let notice = format!("job {job} stopped: {why} (report: {})", path.display());
    Ok((path, notice))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db(dir: &Path) -> urdr::Connection {
        let (store, _h) = crate::runtime_db::open(dir).unwrap();
        store.shutdown();
        urdr::Connection::open(dir.join("runtime.db")).unwrap()
    }

    /// [D] pure: a wait is said when it starts, when its kind changes and every five minutes while it lasts, and not
    /// in between; a change of numbers inside one kind is no change.
    #[test]
    fn a_wait_is_announced_at_start_on_a_change_and_every_five_minutes() {
        let mut w = WaitLog::default();
        let s = w.observe("j1", "needs 8000 MiB, 1000 free", 1000);
        assert_eq!(
            s.say.as_deref(),
            Some("job j1 waits: needs 8000 MiB, 1000 free")
        );
        assert_eq!(s.rows.len(), 1);
        // the numbers move, the kind does not: silent
        assert_eq!(
            w.observe("j1", "needs 8000 MiB, 2000 free", 1060),
            Seen::default()
        );
        // a new kind: said, and the old row closes
        let s = w.observe("j1", "the machine is on battery", 1100);
        assert_eq!(
            s.say.as_deref(),
            Some("job j1 now waits: the machine is on battery")
        );
        assert_eq!(s.rows[0].ended, Some(1100));
        assert_eq!(s.rows[1].ended, None);
        // five minutes after the last saying: again, with the length of the wait
        assert_eq!(w.observe("j1", "the machine is on battery", 1399).say, None);
        let s = w.observe("j1", "the machine is on battery", 1400);
        assert_eq!(
            s.say.as_deref(),
            Some("job j1 still waits (5 min): the machine is on battery")
        );
        // ended: its last row closes, and the next wait is a start again
        let closed = w.end("j1", 1500).unwrap();
        assert_eq!((closed.at, closed.ended), (1100, Some(1500)));
        assert!(w.observe("j1", "x", 1600).say.unwrap().contains("waits:"));
    }

    /// [D] a fresh runtime.db: the history keeps each wait, `why` reads it back oldest first, and the 14-day prune
    /// drops only waits that ended before it.
    #[test]
    fn the_wait_history_is_kept_and_pruned() {
        let d = tempfile::tempdir().unwrap();
        let c = db(d.path());
        let mut w = WaitLog::default();
        let mut all = w.observe("j", "needs 100 MiB", 100).rows;
        all.extend(w.observe("j", "the machine is on battery", 200).rows);
        all.extend(w.end("j", 300));
        save(&c, &all).unwrap();
        let h = history(&c, "j").unwrap();
        assert_eq!(h.len(), 2);
        assert_eq!((h[0].at, h[0].ended), (100, Some(200)));
        assert_eq!((h[1].at, h[1].ended), (200, Some(300)));
        assert_eq!(
            history_lines(&h, 400),
            [
                "waited 1 min for: needs 100 MiB",
                "waited 1 min for: the machine is on battery"
            ]
        );
        // an open wait is never pruned
        let mut open = w.observe("k", "needs 5 MiB", 150).rows;
        save(&c, &open.split_off(0)).unwrap();
        assert_eq!(
            prune(&c, 300 + KEEP_S - 1).unwrap(),
            1,
            "only the one ended before the cut"
        );
        assert_eq!(prune(&c, 300 + KEEP_S + 1).unwrap(), 1);
        assert_eq!(history(&c, "k").unwrap().len(), 1);
    }

    /// [D] pure: places count oldest first and the head's need is said to everyone behind it.
    #[test]
    fn the_place_line_counts_older_waiters_first() {
        let waiting: Vec<(String, u64)> = [("c", 30), ("a", 10), ("b", 20)]
            .iter()
            .map(|(i, s)| (i.to_string(), *s))
            .collect();
        let p = places(&waiting);
        assert_eq!(
            p,
            [("a".into(), 1, 3), ("b".into(), 2, 3), ("c".into(), 3, 3)]
        );
        assert_eq!(
            place_line(3, 7, Some(8000)),
            "3rd of 7, oldest first; the head needs 8000 MiB"
        );
        assert_eq!(place_line(1, 7, Some(8000)), "1st of 7, oldest first");
        assert_eq!(place_line(2, 2, None), "2nd of 2, oldest first");
        assert_eq!(place_line(11, 20, None), "11th of 20, oldest first");
        assert_eq!(place_line(22, 30, None), "22nd of 30, oldest first");
    }

    /// [D] a temp folder: a stop writes one report file named `<time>-<job>.txt` and one notice naming it.
    #[test]
    fn a_stop_writes_a_report_and_one_notice() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("reports");
        let (path, notice) = write_report(
            &dir,
            1234,
            "a/b",
            "silent for 20 min",
            "last lines\nof the log",
        )
        .unwrap();
        assert_eq!(path, dir.join("1234-a_b.txt"));
        let text = crate::fsio::read_to_string(&path).unwrap();
        assert!(
            text.starts_with("job a/b stopped: silent for 20 min"),
            "{text}"
        );
        assert!(text.contains("last lines"));
        assert_eq!(
            notice,
            format!(
                "job a/b stopped: silent for 20 min (report: {})",
                path.display()
            )
        );
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    }
}

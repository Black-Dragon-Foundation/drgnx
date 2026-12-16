//! The operator's view of waits (Task 33): what a waiting job says when its wait starts, changes and goes on, the wait
//! history `jobs why` shows (a view of the job store's phase history, `job_event`), a waiter's place line, and the
//! stuck report a guard stop leaves as a file.
//!
//! Both are pure. A job's waits are read off its phase history ([`rows`]); the queue keeps no wait of its own. What the
//! announcements said last is the one thing kept beside the store ([`Said`]): it is no job's state, only what the user
//! was told, and a job leaves it when it no longer waits.

use super::job::render::kind;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// How often a wait that goes on is said again, seconds (the user, 2026-11-06).
pub const REPEAT_S: u64 = 300;

/// One wait of one job, as its phase history has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitRow {
    /// When it began (epoch seconds).
    pub at: u64,
    /// The reason as it was when the wait began.
    pub reason: String,
    /// When it ended; none while it goes on.
    pub ended: Option<u64>,
}

/// A job's waits from its phase HISTORY (each step's time, and its wait's words when it was queued then; none when it
/// was not), oldest first: steps of one kind ([`kind`]) are one wait, which ends at the next step of another.
pub fn rows(history: &[(u64, Option<String>)]) -> Vec<WaitRow> {
    let mut out: Vec<WaitRow> = vec![];
    for (at, text) in history {
        if let Some(open) = out.last_mut().filter(|r| r.ended.is_none()) {
            if text.as_deref().map(kind) == Some(kind(&open.reason)) {
                continue;
            }
            open.ended = Some(*at);
        }
        if let Some(t) = text {
            out.push(WaitRow {
                at: *at,
                reason: t.clone(),
                ended: None,
            });
        }
    }
    out
}

/// What the announcements said last of each waiting job: the kind of its wait and when.
#[derive(Default)]
pub struct Said {
    last: BTreeMap<String, (String, u64)>,
}

impl Said {
    /// JOB waits for REASON since SINCE, at NOW: the line to say, if any. A wait not said yet is said (start), one of
    /// another kind is said again (change), and one that goes on is said every [`REPEAT_S`] seconds.
    pub fn say(&mut self, job: &str, reason: &str, since: u64, now: u64) -> Option<String> {
        let k = kind(reason);
        let line = match self.last.get(job) {
            None => format!("job {job} waits: {reason}"),
            Some((was, _)) if *was != k => format!("job {job} now waits: {reason}"),
            Some((_, said)) if now.saturating_sub(*said) >= REPEAT_S => format!(
                "job {job} still waits ({} min): {reason}",
                now.saturating_sub(since) / 60
            ),
            Some(_) => return None,
        };
        self.last.insert(job.to_string(), (k, now));
        Some(line)
    }

    /// Only the jobs of WAITING still wait: the rest leave (a job that waits again later is a start again).
    pub fn retain(&mut self, waiting: &[String]) {
        self.last.retain(|j, _| waiting.contains(j));
    }
}

/// `jobs why`'s history lines: each wait with its length ("waited 12 min for ...", "waits since ...").
///
/// Ended waits of one kind ([`kind`]), one after the other, are one line: their whole length and `(N times)` (a job that
/// is offered and sent back again and again says so once, not once for each offer). A wait that goes on is a line of its
/// own.
pub fn history_lines(rows: &[WaitRow], now: u64) -> Vec<String> {
    // each line: the first wait's words, the length of all of them, how many
    let mut ended: Vec<(&str, u64, u32)> = vec![];
    let mut out = vec![];
    let flush = |ended: &mut Vec<(&str, u64, u32)>, out: &mut Vec<String>| {
        for (reason, len, n) in ended.drain(..) {
            let times = if n > 1 {
                format!(" ({n} times)")
            } else {
                String::new()
            };
            out.push(format!("waited {} for: {reason}{times}", span(len)));
        }
    };
    for r in rows {
        match r.ended {
            Some(e) => {
                let len = e.saturating_sub(r.at);
                let same = ended
                    .last()
                    .is_some_and(|(first, _, _)| kind(first) == kind(&r.reason));
                if same && let Some((_, total, n)) = ended.last_mut() {
                    *total += len;
                    *n += 1;
                } else {
                    flush(&mut ended, &mut out);
                    ended.push((&r.reason, len, 1));
                }
            }
            None => {
                flush(&mut ended, &mut out);
                out.push(format!(
                    "waiting for {}: {}",
                    span(now.saturating_sub(r.at)),
                    r.reason
                ));
            }
        }
    }
    flush(&mut ended, &mut out);
    out
}

fn span(s: u64) -> String {
    if s < 60 {
        format!("{s} s")
    } else {
        format!("{} min", s / 60)
    }
}

/// The word of the scheduler's priority number N (1 to 5): `urgent`, `gate`, `author`, `bulk` (a plan's work) or
/// `background`.
pub fn priority_word(n: u8) -> &'static str {
    match n {
        0 | 1 => "urgent",
        2 => "gate",
        3 => "author",
        4 => "bulk",
        _ => "background",
    }
}

/// A waiter's place line: "3rd of 7 (priority gate, then shortest first); the head is xh, it needs 8000 MiB". PLACE
/// counts from 1 in the order the scheduler reads (priority, then the shortest expected job first); PRIORITY is the
/// priority that order reads for the job; the head (its id and need) is said for every waiter but the head itself.
pub fn place_line(place: usize, total: usize, priority: u8, head: Option<(&str, u64)>) -> String {
    let ord = ordinal(place);
    let word = priority_word(priority);
    match head {
        Some((id, mib)) if place > 1 => format!(
            "{ord} of {total} (priority {word}, then shortest first); the head is {id}, it needs {mib} MiB"
        ),
        _ => format!("{ord} of {total} (priority {word}, then shortest first)"),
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
    b: &saman::Blocking,
    dir: &Path,
    now: u64,
    job: &str,
    why: &str,
    body: &str,
) -> villa::Result<(PathBuf, String)> {
    eitri::fs::create_dir_all(b, dir)?;
    let path = report_path(dir, now, job);
    eitri::replace_file(
        b,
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

    /// [D] pure: a wait is said when it starts, when its kind changes and every five minutes while it lasts, and not
    /// in between; a change of numbers inside one kind is no change; a job that stopped waiting starts again.
    #[test]
    fn a_wait_is_announced_at_start_on_a_change_and_every_five_minutes() {
        let mut w = Said::default();
        assert_eq!(
            w.say("j1", "needs 8000 MiB, 1000 free", 1000, 1000)
                .as_deref(),
            Some("job j1 waits: needs 8000 MiB, 1000 free")
        );
        // the numbers move, the kind does not: silent
        assert_eq!(w.say("j1", "needs 8000 MiB, 2000 free", 1000, 1060), None);
        // a new kind: said
        assert_eq!(
            w.say("j1", "the machine is on battery", 1100, 1100)
                .as_deref(),
            Some("job j1 now waits: the machine is on battery")
        );
        // five minutes after the last saying: again, with the length of the wait
        assert_eq!(w.say("j1", "the machine is on battery", 1100, 1399), None);
        assert_eq!(
            w.say("j1", "the machine is on battery", 1100, 1400)
                .as_deref(),
            Some("job j1 still waits (5 min): the machine is on battery")
        );
        // it no longer waits: the next wait is a start again
        w.retain(&[]);
        assert!(w.say("j1", "x", 1600, 1600).unwrap().contains("waits:"));
    }

    /// [D] pure: a job's waits are its phase history's queued steps, one per kind, each ended by the next step of
    /// another kind (or by the job leaving the queue); `why` words them oldest first.
    #[test]
    fn the_wait_history_is_read_off_the_phase_history() {
        let w = |t: &str| Some(t.to_string());
        let history = [
            (100, w("needs 100 MiB")),
            (150, w("needs 120 MiB")),
            (200, w("the machine is on battery")),
            (300, None),
            (400, w("r1: unreachable")),
        ];
        let r = rows(&history);
        assert_eq!(
            r.iter().map(|r| (r.at, r.ended)).collect::<Vec<_>>(),
            [(100, Some(200)), (200, Some(300)), (400, None)]
        );
        assert_eq!(
            history_lines(&r, 460),
            [
                "waited 1 min for: needs 100 MiB",
                "waited 1 min for: the machine is on battery",
                "waiting for 1 min: r1: unreachable"
            ]
        );
    }

    /// [D] pure: waits of one kind, one after the other, are one line with their count and their whole length (a job
    /// offered and sent back again and again says so once), and a wait of another kind between them splits the line.
    #[test]
    fn repeated_waits_of_one_kind_are_one_line_with_a_count() {
        let back = "back in the queue: its runner could not take it now: it waits there";
        let mut history = vec![];
        for n in 0..5u64 {
            history.push((100 + n, Some(back.to_string())));
            history.push((100 + n, None));
        }
        history.push((110, Some("needs 100 MiB".to_string())));
        history.push((130, None));
        history.push((140, Some(back.to_string())));
        history.push((141, None));
        let r = rows(&history);
        assert_eq!(
            history_lines(&r, 200),
            [
                format!("waited 0 s for: {back} (5 times)"),
                "waited 20 s for: needs 100 MiB".to_string(),
                format!("waited 1 s for: {back}"),
            ]
        );
    }

    /// [D] pure: the place line names the priority the order reads and the head, with its need, to everyone behind it.
    #[test]
    fn the_place_line_names_the_priority_and_the_head() {
        assert_eq!(
            place_line(3, 7, 2, Some(("xh", 8000))),
            "3rd of 7 (priority gate, then shortest first); the head is xh, it needs 8000 MiB"
        );
        assert_eq!(
            place_line(1, 7, 1, Some(("xh", 8000))),
            "1st of 7 (priority urgent, then shortest first)"
        );
        assert_eq!(
            place_line(2, 2, 5, None),
            "2nd of 2 (priority background, then shortest first)"
        );
        assert_eq!(
            place_line(11, 20, 3, None),
            "11th of 20 (priority author, then shortest first)"
        );
        assert_eq!(
            place_line(22, 30, 4, None),
            "22nd of 30 (priority bulk, then shortest first)"
        );
    }

    /// [D] a temp folder: a stop writes one report file named `<time>-<job>.txt` and one notice naming it.
    #[test]
    fn a_stop_writes_a_report_and_one_notice() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let dir = d.path().join("reports");
            let (path, notice) = write_report(
                b,
                &dir,
                1234,
                "a/b",
                "silent for 20 min",
                "last lines\nof the log",
            )
            .unwrap();
            assert_eq!(path, dir.join("1234-a_b.txt"));
            let text = eitri::fs::read_to_string(b, &path).unwrap();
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
            assert_eq!(eitri::fs::read_dir(b, &dir).unwrap().count(), 1);
        })
        .unwrap();
    }
}

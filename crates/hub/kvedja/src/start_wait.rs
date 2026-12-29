//! The wait for a hub that was just started: a bound on the SILENCE of the hub's start progress, not on the total time
//! (the user, 2026-12-18).  The hub logs a `start: …` line when each start phase begins and when it ends
//! (`Phases` in `holl/src/server.rs`).  The wait goes on while those lines come, and fails when none came for the
//! bound.  `ensure` and `recording start` share it.  No stall credit: a phase that stays silent past the bound fails the
//! wait, with the last line the hub wrote.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::Duration;

use runstav::paths::{self, Env};

use crate::supervise::{For, Wake};

/// The folder of the hub's daily log files (`<state>/hub/log/*.jsonl`).
pub fn log_dir(env: &Env) -> PathBuf {
    paths::state_dir(env).join("hub").join("log")
}

/// The newest log file of DIR (the file names are dates), none when there is none.
pub fn newest_log(b: &saman::Blocking, dir: &Path) -> Option<PathBuf> {
    let mut files = log_files(b, dir);
    files.pop()
}

/// The `.jsonl` files of DIR, oldest first.
fn log_files(b: &saman::Blocking, dir: &Path) -> Vec<PathBuf> {
    let Ok(read) = eitri::fs::read_dir(b, dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = read
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .collect();
    files.sort();
    files
}

/// What the hub's start log says so far.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Seen {
    /// How many `start:` lines this start wrote.
    pub count: usize,
    /// The text of the last one.
    pub last: Option<String>,
}

/// The log of ONE start: the size of each log file when the hub was spawned, so only what the hub wrote after that
/// counts (an older hub's lines, in the same file, are before the mark; a file made by a day roll has no mark and is
/// read whole).
pub struct StartLog {
    dir: PathBuf,
    marks: BTreeMap<PathBuf, u64>,
}

impl StartLog {
    /// The mark, taken before the hub is spawned.
    pub fn mark(b: &saman::Blocking, dir: PathBuf) -> StartLog {
        let marks = log_files(b, &dir)
            .into_iter()
            .filter_map(|f| eitri::fs::metadata(b, &f).ok().map(|m| (f, m.len())))
            .collect();
        StartLog { dir, marks }
    }

    /// The `start:` lines written since the mark.
    pub fn seen(&self, b: &saman::Blocking) -> Seen {
        let mut seen = Seen::default();
        for file in log_files(b, &self.dir) {
            let Ok(bytes) = eitri::fs::read(b, &file) else {
                continue;
            };
            let from = usize::try_from(self.marks.get(&file).copied().unwrap_or(0)).unwrap_or(0);
            let Some(new) = bytes.get(from..) else {
                continue;
            };
            for line in String::from_utf8_lossy(new).lines() {
                if let Some(m) = start_message(line) {
                    seen.count += 1;
                    seen.last = Some(m);
                }
            }
        }
        seen
    }
}

/// The message of a log LINE when it is a start line (`start: …`).
fn start_message(line: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    let m = v["fields"]["message"].as_str()?;
    m.starts_with("start:").then(|| m.to_owned())
}

/// Why the wait failed.
#[derive(Debug, PartialEq, Eq)]
pub struct Silent {
    /// The child's exit status when it ended (it cannot start, or it lost a race to another `ensure`).
    pub ended: Option<ExitStatus>,
    /// The last start line the hub wrote, none when it wrote none.
    pub last: Option<String>,
}

/// Wait for a hub to answer (ANSWERS), looking again at each wake.  The wait fails when the hub's start log (LOOK) shows
/// no new line for BOUND (NOW is the clock).  With STOP_ON_EXIT it fails at once when CHILD ended; else it goes on
/// to the bound (a lost race: the other hub then answers).
pub fn await_progress(
    answers: &mut dyn FnMut() -> bool,
    child: &mut Option<draugr::StdChild>,
    bound: Duration,
    stop_on_exit: bool,
    now: &dyn Fn() -> stund::real::Instant,
    look: &mut dyn FnMut() -> Seen,
    wake: &mut dyn Wake,
) -> Result<(), Silent> {
    let mut quiet_since = now();
    let mut seen = Seen::default();
    let mut ended = None;
    // the watches are armed before the first look and kept: a line or a socket that comes between a look and the next
    // wake is kept in them, never lost
    annall::done(wake.arm(For::Files, Duration::ZERO), "arm the wait");
    wake.say(&format!(
        "the wait for the started hub begins (at most {bound:?} of silence)"
    ));
    loop {
        if answers() {
            wake.say(&format!(
                "the hub answers ({} start lines seen)",
                seen.count
            ));
            return Ok(());
        }
        if ended.is_none()
            && let Some(c) = child.as_mut()
            && let Ok(Some(status)) = c.try_wait()
        {
            ended = Some(status);
        }
        let now_seen = look();
        if now_seen.count > seen.count {
            // a new line: the hub is alive, the silence starts again
            quiet_since = now();
            seen = now_seen;
        }
        let deadline = quiet_since + bound;
        if (stop_on_exit && ended.is_some()) || now() >= deadline {
            wake.say(&format!(
                "silent for {bound:?} or the child ended ({} start lines seen, last {:?})",
                seen.count, seen.last
            ));
            return Err(Silent {
                ended,
                last: seen.last,
            });
        }
        let watched = child
            .as_ref()
            .filter(|_| ended.is_none())
            .map_or(For::Files, |c| For::End(c.id()));
        wake.wake(watched, deadline.saturating_duration_since(now()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn base() -> stund::real::Instant {
        stund::real::instant()
    }

    /// A fake clock that the fake wake moves: each wake takes the whole time asked for (the bound, no event) or the
    /// step the script gives.
    struct Fake<'a> {
        at: &'a Cell<Duration>,
        woke: &'a Cell<usize>,
        step: Duration,
    }

    impl Wake for Fake<'_> {
        fn wake(&mut self, _what: For<'_>, within: Duration) -> bool {
            self.woke.set(self.woke.get() + 1);
            self.at.set(self.at.get() + self.step.min(within));
            self.step < within
        }
    }

    fn run(
        bound: Duration,
        step: Duration,
        script: Vec<usize>,
        answers_after: Duration,
    ) -> (Result<(), Silent>, Duration) {
        let origin = base();
        let at = Cell::new(Duration::ZERO);
        let woke = Cell::new(0);
        let r = {
            let mut fake = Fake {
                at: &at,
                woke: &woke,
                step,
            };
            let now = || origin + at.get();
            await_progress(
                &mut || at.get() >= answers_after,
                &mut None,
                bound,
                false,
                &now,
                &mut || {
                    let i = woke.get().min(script.len().saturating_sub(1));
                    let count = script.get(i).copied().unwrap_or(0);
                    Seen {
                        count,
                        last: (count > 0).then(|| format!("start: begin phase {count}")),
                    }
                },
                &mut fake,
            )
        };
        (r, at.get())
    }

    // [D] pure: a start that is slow but keeps writing lines passes the old fixed bound and ends ok
    #[test]
    fn a_slow_start_that_keeps_writing_passes_the_bound() {
        let (r, at) = run(
            Duration::from_secs(10),
            Duration::from_secs(6),
            (1..=20).collect(),
            Duration::from_secs(60),
        );
        assert_eq!(r, Ok(()));
        assert!(at >= Duration::from_secs(60), "{at:?}");
    }

    // [D] pure: a start that wrote lines and then went silent fails at the silence bound after the last line, naming it
    #[test]
    fn a_silent_start_fails_at_the_silence_bound_and_names_the_last_line() {
        // lines at wakes 1 and 2 (6 s steps), then none
        let (r, at) = run(
            Duration::from_secs(10),
            Duration::from_secs(6),
            vec![0, 1, 2],
            Duration::from_secs(600),
        );
        let e = r.unwrap_err();
        assert_eq!(e.last.as_deref(), Some("start: begin phase 2"));
        // the last line was seen at 12 s: the bound ends it at 22 s (not at 10 s, not later)
        assert_eq!(at, Duration::from_secs(22));
    }

    // [D] pure: a start with no line at all fails at the bound with no line named
    #[test]
    fn a_start_with_no_line_fails_at_the_bound() {
        let (r, at) = run(
            Duration::from_secs(10),
            Duration::from_secs(60),
            vec![0],
            Duration::from_secs(600),
        );
        assert_eq!(r.unwrap_err().last, None);
        assert_eq!(at, Duration::from_secs(10));
    }

    fn line(msg: &str) -> String {
        format!("{{\"level\":\"INFO\",\"fields\":{{\"message\":\"{msg}\"}}}}\n")
    }

    // [D] files in a temp dir: only the lines after the mark count; a file made after the mark (a day roll) is read whole
    #[test]
    fn the_log_of_this_start_skips_older_lines_and_follows_a_roll() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let old = dir.path().join("2026-12-18.jsonl");
            eitri::fs::write(b, &old, line("start: the stores opened") + &line("serving")).unwrap();
            let log = StartLog::mark(b, dir.path().to_path_buf());
            assert_eq!(
                log.seen(b),
                Seen::default(),
                "an older start's lines are ignored"
            );
            let mut text = eitri::fs::read_to_string(b, &old).unwrap();
            text += &line("start: begin the stores");
            eitri::fs::write(b, &old, text).unwrap();
            let s = log.seen(b);
            assert_eq!(s.count, 1);
            assert_eq!(s.last.as_deref(), Some("start: begin the stores"));
            // the day rolls: the new file holds the rest of this start
            eitri::fs::write(
                b,
                dir.path().join("2026-12-19.jsonl"),
                line("start: begin the settings") + &line("not a start line"),
            )
            .unwrap();
            let s = log.seen(b);
            assert_eq!(s.count, 2);
            assert_eq!(s.last.as_deref(), Some("start: begin the settings"));
        })
        .unwrap();
    }
}

//! The row watchdog: a row that passes its own wall bound (`bound_s`, [`crate::scenario::DEFAULT_BOUND_S`]) ends the
//! run with a named FAIL, even while one of its steps still waits. A step's wait is bounded by its own window, but a
//! wait that a host keeps from charging (a hub on its disk), a helper that never ends or a hub that never stops
//! would hold the run until the stage's progress guard stops the shard with no row named; the watchdog names it first.
//!
//! The pure part is [`Dog`] (what the run is in, and when its bound ends); [`spawn`] runs it on its own thread.

use std::sync::mpsc;
use std::time::Duration;

/// What the run tells the watchdog.
#[derive(Clone, Debug, PartialEq)]
pub enum Note {
    /// A row began, with its wall bound.
    Row { name: String, bound: Duration },
    /// The row's step N (1-based) began.
    Step { n: usize, verb: String },
    /// The row ended (passed, failed or skipped).
    Done,
}

/// The row the run is in: its name, the ms at which its bound ends, and its step.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Dog {
    row: Option<(String, u64, Duration)>,
    step: Option<(usize, String)>,
}

impl Dog {
    /// Takes NOTE, heard at NOW_MS.
    pub fn heard(&mut self, note: Note, now_ms: u64) {
        match note {
            Note::Row { name, bound } => {
                let end =
                    now_ms.saturating_add(u64::try_from(bound.as_millis()).unwrap_or(u64::MAX));
                self.row = Some((name, end, bound));
                self.step = None;
            }
            Note::Step { n, verb } => self.step = Some((n, verb)),
            Note::Done => {
                self.row = None;
                self.step = None;
            }
        }
    }

    /// When the current row's bound ends, ms; none: no row runs.
    pub fn due_ms(&self) -> Option<u64> {
        self.row.as_ref().map(|(_, end, _)| *end)
    }

    /// The FAIL line for a row whose bound ended by NOW_MS; none while it is within it, or when no row runs.
    pub fn overrun(&self, now_ms: u64) -> Option<String> {
        let (name, end, bound) = self.row.as_ref()?;
        if now_ms < *end {
            return None;
        }
        let at = self.step.as_ref().map_or_else(
            || "before its first step".to_string(),
            |(n, verb)| format!("in step {n} ({verb})"),
        );
        Some(format!(
            "FAIL {name}: the row ran past its bound of {} s (\"bound_s\" in its header), {at}: the run ends here, \
             so no stage guard stops the shard with no row named",
            bound.as_secs()
        ))
    }
}

/// A sender of notes to a watchdog thread.
pub type Watch = mpsc::Sender<Note>;

/// A watchdog on a thread of its own: ON_OVERRUN gets the FAIL line of the first row that passes its bound (it ends the
/// run). The thread ends when every sender is gone.
pub fn spawn(
    on_overrun: impl FnOnce(&saman::Blocking, String) + Send + 'static,
) -> villa::Result<Watch> {
    let (tx, rx) = mpsc::channel::<Note>();
    saman::spawn_thread("domr-watchdog", move |b| {
        let start = stund::Instant::now();
        let now = || u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        let mut dog = Dog::default();
        loop {
            let heard = match dog.due_ms() {
                // timer: deadline — the row's own bound (`bound_s`): a step that waits on a peer that never answers
                // sends no event
                Some(due) => {
                    saman::recv_timeout(b, &rx, Duration::from_millis(due.saturating_sub(now())))
                }
                None => saman::recv(b, &rx).map_err(|_| mpsc::RecvTimeoutError::Disconnected),
            };
            match heard {
                Ok(note) => dog.heard(note, now()),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if let Some(line) = dog.overrun(now()) {
                        on_overrun(b, line);
                        return;
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
    })?;
    Ok(tx)
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] pure: a row past its bound is named with the step it waits in, while the step still runs
    #[test]
    fn a_row_past_its_bound_is_named_with_the_step_it_waits_in() {
        let mut d = Dog::default();
        assert_eq!(d.due_ms(), None);
        d.heard(
            Note::Row {
                name: "recording/x".into(),
                bound: Duration::from_secs(2),
            },
            1_000,
        );
        d.heard(
            Note::Step {
                n: 5,
                verb: "run".into(),
            },
            1_100,
        );
        assert_eq!(d.due_ms(), Some(3_000));
        assert_eq!(d.overrun(2_999), None, "within its bound");
        let line = d.overrun(3_000).expect("past its bound");
        assert!(
            line.starts_with("FAIL recording/x: ")
                && line.contains("2 s")
                && line.contains("step 5 (run)"),
            "{line}"
        );
        d.heard(Note::Done, 3_100);
        assert_eq!(d.overrun(9_000), None, "no row runs");
    }

    // [D] pure: a row's default bound ends before the stage's progress guard can stop a shard (its shortest window,
    // 3 min): the row is named, never the shard stopped with none
    #[test]
    fn the_default_bound_ends_a_row_before_a_stage_guard_window() {
        let mut d = Dog::default();
        d.heard(
            Note::Row {
                name: "r/slow".into(),
                bound: Duration::from_secs(crate::scenario::DEFAULT_BOUND_S),
            },
            0,
        );
        assert!(
            d.overrun(179_999).is_some(),
            "a row with the default bound is named before a 3 min guard window ends"
        );
    }
}

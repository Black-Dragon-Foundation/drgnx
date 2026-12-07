//! The test progress of one attempt: its log's lines go through a [`Reader`] (`linux::testrun`), and `serve` sends the
//! hub the result as `tests` frames, at most one a second, the last state of each second, and one more when the attempt
//! ends. The feed lives in memory only: a `serve` that restarts, or a hub that reattaches, reads the log again from its
//! start ([`TestFeed::prime`]), so the progress is never kept anywhere else.

use super::Live;
use super::attempts::{LOG, Meta};
use super::now_ms;
use crate::linux::jobexec;
use crate::linux::testrun::{Reader, TestProgress};
use crate::proto::{Frame, JobRef};
use std::fs;
use std::io::Read;
use std::path::Path;
use std::time::Duration;
use stund::Instant;

/// The most often a `tests` frame goes for one attempt.
pub(super) const EVERY: Duration = Duration::from_secs(1);
/// The longest line kept while it waits for its end; a longer one is cut (status lines are far shorter).
const LINE_MAX: usize = 64 * 1024;
/// How much of the log one read takes when the feed is primed.
const PRIME_CHUNK: usize = 1 << 20;

pub(super) struct TestFeed {
    reader: Reader,
    /// The start of a line whose end has not come.
    carry: Vec<u8>,
    last_sent: Option<Instant>,
    /// The progress changed since the last frame.
    pending: bool,
}

impl TestFeed {
    /// A feed for the reader NAME; none when no reader has that name.
    pub(super) fn new(name: &str) -> Option<TestFeed> {
        Some(TestFeed {
            reader: Reader::named(name)?,
            carry: vec![],
            last_sent: None,
            pending: false,
        })
    }

    /// Reads the log's first UPTO bytes: the hub that reattaches at an offset still gets the whole progress.
    pub(super) fn prime(&mut self, log: &Path, upto: u64, now_ms: u64) {
        let Ok(mut f) = fs::File::open(log) else {
            return;
        };
        let mut left = upto;
        while left > 0 {
            let mut buf = vec![0u8; (left as usize).min(PRIME_CHUNK)];
            let n = f.read(&mut buf).unwrap_or(0);
            if n == 0 {
                break;
            }
            self.feed(&buf[..n], now_ms);
            left -= n as u64;
        }
    }

    /// Reads BYTES of the log, which came at NOW_MS.
    pub(super) fn feed(&mut self, bytes: &[u8], now_ms: u64) {
        self.carry.extend_from_slice(bytes);
        while let Some(end) = self.carry.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.carry.drain(..=end).collect();
            let text = String::from_utf8_lossy(&line[..end]);
            if self.reader.line(text.trim_end_matches('\r'), now_ms) {
                self.pending = true;
            }
        }
        if self.carry.len() > LINE_MAX {
            self.carry.clear();
        }
    }

    /// The progress to send now: when it changed and a second has passed since the last frame, or FORCE (the attempt
    /// ends).
    pub(super) fn due(&mut self, force: bool) -> Option<TestProgress> {
        if !self.pending {
            return None;
        }
        if !force && self.last_sent.is_some_and(|t| t.elapsed() < EVERY) {
            return None;
        }
        self.pending = false;
        self.last_sent = Some(Instant::now());
        Some(self.reader.now().clone())
    }
}

/// What the hub is told of one attempt's tests and CPU life, kept with its record in `serve`.
#[derive(Default)]
pub(super) struct Attempt {
    feed: Option<TestFeed>,
    /// The feed was looked for (a stage with no reader has none).
    made: bool,
    /// The time in job-exec's `active` file the hub was last told.
    active_sent: u128,
}

/// The test feed of attempt L, taken out for one pump; made at the first one, from the stage's `progress`. An attempt
/// the hub reattaches at OFFSET (a new hub, a new link) has the log's start read again.
pub(super) fn take(l: Option<&mut Live>, dir: &Path, meta: &Meta, offset: u64) -> Option<TestFeed> {
    l?.tests.take(dir, meta, offset)
}

/// The frames this pump owes the hub for attempt L ([`Attempt::frames`]).
pub(super) fn frames(
    l: Option<&mut Live>,
    feed: Option<TestFeed>,
    dir: &Path,
    r: &JobRef,
    finished: bool,
) -> Vec<Frame> {
    l.map_or(vec![], |l| l.tests.frames(feed, dir, r, finished))
}

impl Attempt {
    fn take(&mut self, dir: &Path, meta: &Meta, offset: u64) -> Option<TestFeed> {
        if !self.made {
            self.made = true;
            self.feed = meta
                .spec
                .derived
                .progress
                .as_deref()
                .and_then(TestFeed::new);
            if let (Some(f), true) = (self.feed.as_mut(), offset > 0) {
                f.prime(&dir.join(LOG), offset, now_ms());
            }
        }
        self.feed.take()
    }

    /// The frames this pump owes the hub: the tests (FEED, given back here) when due, and `active` when job-exec's file
    /// says a time the hub was not told. FINISHED: the attempt's log is all sent and it has its result.
    fn frames(
        &mut self,
        mut feed: Option<TestFeed>,
        dir: &Path,
        r: &JobRef,
        finished: bool,
    ) -> Vec<Frame> {
        let mut out = vec![];
        if let Some(progress) = feed.as_mut().and_then(|f| f.due(finished)) {
            out.push(Frame::Tests {
                r: r.clone(),
                progress,
            });
        }
        self.feed = feed;
        let at = fs::read(dir.join(jobexec::ACTIVE))
            .ok()
            .and_then(|b| String::from_utf8_lossy(&b).trim().parse::<u128>().ok())
            .unwrap_or(0);
        if at != 0 && at != self.active_sent {
            self.active_sent = at;
            out.push(Frame::Active {
                r: r.clone(),
                cpu: true,
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] pure: lines split across chunks are read whole, and a frame is due once, then not before a change
    #[test]
    fn lines_across_chunks_are_read_whole_and_a_frame_is_due_once() {
        let mut f = TestFeed::new("nextest").unwrap();
        assert!(f.due(false).is_none());
        f.feed(b"    Starting 2 tests acro", 1);
        f.feed(b"ss 1 binary\n        PASS [   0.006s] (1/2) b t1\n", 2);
        let p = f.due(false).expect("a change is due");
        assert_eq!((p.ran, p.total), (1, Some(2)));
        assert!(f.due(true).is_none(), "nothing changed since");
        f.feed(b"        PASS [   0.006s] (2/2) b t2\n", 3);
        assert!(f.due(false).is_none(), "a second has not passed");
        assert_eq!(f.due(true).map(|p| p.ran), Some(2), "the end forces it");
    }
}

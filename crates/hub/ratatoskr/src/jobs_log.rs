//! `jobs log -f`: a job's log as the hub pushes it (docs/guide/jobs.md, "jobs log"; docs/develop/hub.md, "The log
//! feed"). The client subscribes (`exec/log/subscribe`) and prints each chunk the hub sends, so it never polls; on a
//! resync it reads the bytes the hub dropped with `exec/log` (`at`, `max_bytes`), then goes on; at `exec/log-end` it is
//! done.

use runstav::methods::exec::{LogChunk, LogEnd, LogResync, LogSlice, LogSubscribed};

/// The line a client prints where the hub holds no earlier bytes of a log.
pub const REMOVED: &str = "── earlier lines removed ──";

/// What the hub sent for a followed log.
#[derive(Clone, Debug, PartialEq)]
pub enum LogEvent {
    Chunk(LogChunk),
    Resync(LogResync),
    End(LogEnd),
}

/// The hub as `follow` needs it: the client's connection, or a test's fake.
pub trait LogSource {
    /// `exec/log/subscribe` of job ID from byte AT.
    fn subscribe(&mut self, id: &str, at: u64) -> villa::Result<LogSubscribed>;
    /// The next `exec/log-chunk`, `exec/log-resync` or `exec/log-end` the hub sends (any other event is skipped).
    fn next(&mut self) -> villa::Result<LogEvent>;
    /// `exec/log` of job ID by bytes: at most MAX bytes from byte AT.
    fn read(&mut self, id: &str, at: u64, max: u64) -> villa::Result<LogSlice>;
}

/// Follows job ID's log to its end: every byte of it goes to OUT once and in order (OUT gets text as the hub cut it,
/// lines are not added). The exit code: 0 at the end of the log.
pub fn follow(
    _client: &mut impl LogSource,
    _id: &str,
    _out: &mut dyn FnMut(&str),
) -> villa::Result<i32> {
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use runstav::methods::exec::ExecStatus;
    use std::collections::VecDeque;

    /// A hub that sends EVENTS in order and answers a read of bytes AT.. from TEXT (one read: at most MAX bytes).
    struct Fake {
        subscribed: LogSubscribed,
        events: VecDeque<LogEvent>,
        /// The log's bytes the hub holds, from byte `base`.
        base: u64,
        text: String,
        reads: Vec<(u64, u64)>,
    }

    impl LogSource for Fake {
        fn subscribe(&mut self, _: &str, _: u64) -> villa::Result<LogSubscribed> {
            Ok(self.subscribed.clone())
        }

        fn next(&mut self) -> villa::Result<LogEvent> {
            self.events
                .pop_front()
                .ok_or_else(|| villa::Error::unavailable("the hub sent nothing more"))
        }

        fn read(&mut self, id: &str, at: u64, max: u64) -> villa::Result<LogSlice> {
            self.reads.push((at, max));
            let from = (at - self.base) as usize;
            let to = (from + max as usize).min(self.text.len());
            let text = self.text[from..to].to_string();
            Ok(LogSlice {
                id: id.into(),
                from: None,
                lines: vec![],
                next: None,
                running: true,
                at: Some(at),
                next_at: Some(at + text.len() as u64),
                first: Some(self.base),
                text: Some(text),
                times: vec![],
            })
        }
    }

    fn chunk(from: u64, text: &str) -> LogEvent {
        LogEvent::Chunk(LogChunk {
            id: "j".into(),
            attempt: 1,
            from,
            to: from + text.len() as u64,
            at_ms: 0,
            text: text.into(),
        })
    }

    fn end(end: u64) -> LogEvent {
        LogEvent::End(LogEnd {
            id: "j".into(),
            end,
            status: ExecStatus::Done,
        })
    }

    fn run(fake: &mut Fake) -> (String, i32) {
        let mut out = String::new();
        let code = follow(fake, "j", &mut |s| out.push_str(s)).unwrap();
        (out, code)
    }

    // [D] a chunk, a resync, the gap read from the hub, the next chunk, the end: bytes 0 to 40 are printed once, in
    // order, and the exit is 0
    #[test]
    fn follow_prints_each_byte_once_across_a_resync() {
        let whole = "0123456789abcdefghijklmnopqrstuvwxyz!@#$";
        let mut fake = Fake {
            subscribed: LogSubscribed {
                id: "j".into(),
                from: 0,
                pruned: None,
            },
            events: VecDeque::from([
                chunk(0, &whole[..10]),
                LogEvent::Resync(LogResync {
                    id: "j".into(),
                    end: 30,
                }),
                chunk(30, &whole[30..]),
                end(40),
            ]),
            base: 0,
            text: whole.to_string(),
            reads: vec![],
        };
        let (out, code) = run(&mut fake);
        assert_eq!(out, whole);
        assert_eq!(code, 0);
        // the gap, and only the gap, was read
        assert_eq!(fake.reads.first().map(|r| r.0), Some(10));
        assert!(
            fake.reads.iter().all(|(at, _)| (10..30).contains(at)),
            "{:?}",
            fake.reads
        );
    }

    // [D] the hub holds no earlier bytes: one mark line, then the text
    #[test]
    fn follow_marks_removed_lines_once() {
        let mut fake = Fake {
            subscribed: LogSubscribed {
                id: "j".into(),
                from: 4096,
                pruned: Some(4096),
            },
            events: VecDeque::from([
                chunk(4096, "tail one\n"),
                chunk(4105, "tail two\n"),
                end(4114),
            ]),
            base: 4096,
            text: String::new(),
            reads: vec![],
        };
        let (out, code) = run(&mut fake);
        assert_eq!(out, format!("{REMOVED}\ntail one\ntail two\n"));
        assert_eq!(out.matches(REMOVED).count(), 1);
        assert_eq!(code, 0);
    }
}

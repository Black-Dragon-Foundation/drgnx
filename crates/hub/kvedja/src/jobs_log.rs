//! `jobs log -f`: a job's log as the hub pushes it (docs/guide/jobs.md, "jobs log"; docs/develop/hub.md, "The log
//! feed"). The client subscribes (`exec/log/subscribe`) and prints each chunk the hub sends, so it never polls; on a
//! resync it reads the bytes the hub dropped with `exec/log` (`at`, `max_bytes`), then goes on; at `exec/log-end` it is
//! done.

use crate::jobs_cli::{Hub, resume};
use runstav::methods::exec::{ExecStatus, LogChunk, LogEnd, LogResync, LogSlice, LogSubscribed};

use std::collections::VecDeque;
use std::time::Duration;

/// The line a client prints where the hub holds no earlier bytes of a log.
pub const REMOVED: &str = "── earlier lines removed ──";

/// What the hub sent for a followed log.
#[derive(Clone, Debug, PartialEq)]
pub enum LogEvent {
    Chunk(LogChunk),
    Resync(LogResync),
    End(LogEnd),
    /// Nothing came for a while (not an event of the hub): the client asks whether the job ended.
    Quiet,
}

/// The hub as `follow` needs it: the client's connection, or a test's fake.
pub trait LogSource {
    /// `exec/log/subscribe` of job ID from byte AT.
    fn subscribe(&mut self, id: &str, at: u64) -> villa::Result<LogSubscribed>;
    /// The next `exec/log-chunk`, `exec/log-resync` or `exec/log-end` the hub sends (any other event is skipped).
    fn next(&mut self) -> villa::Result<LogEvent>;
    /// `exec/log` of job ID by bytes: at most MAX bytes from byte AT.
    fn read(&mut self, id: &str, at: u64, max: u64) -> villa::Result<LogSlice>;
    /// Where job ID is now (asked after a quiet time only).
    fn status(&mut self, _id: &str) -> villa::Result<ExecStatus> {
        Ok(ExecStatus::Running)
    }
    /// After E, the error of a call or a wait: unavailable is waited out until the hub and its jobs service run again (the
    /// subscription is then gone). An error: E, or why they do not come back.
    fn back(&mut self, e: villa::Error) -> villa::Result<()>;
}

/// How long the client waits for an event before it asks the hub whether the job ended (an end the hub could not
/// deliver is not sent again).
const SILENT: Duration = Duration::from_secs(30);

/// The hub's side of a followed log as a user connection gives it: events that come while a call waits are kept, so
/// none is lost.
pub(crate) struct Wire<'a, 'p, 'b> {
    hub: &'a mut Hub<'p, 'b>,
    held: VecDeque<LogEvent>,
}

impl<'a, 'p, 'b> Wire<'a, 'p, 'b> {
    pub(crate) fn new(hub: &'a mut Hub<'p, 'b>) -> Wire<'a, 'p, 'b> {
        Wire {
            hub,
            held: Default::default(),
        }
    }

    /// METHOD with PARAMS; the log events that come before the answer are held.
    fn call(
        &mut self,
        method: &str,
        params: serde_json::Value,
    ) -> villa::Result<serde_json::Value> {
        let held = &mut self.held;
        self.hub.call_keeping(method, params, &mut |name, data| {
            held.extend(event_of(&name, data));
        })
    }
}

/// An event of the hub: its name and its data.
type HubEvent = (String, serde_json::Value);

/// Waits for the hub's next event, at most the time given; the log events that come while something else is asked are added
/// to the queue.
type Hear<'a> =
    dyn FnMut(Duration, &mut VecDeque<LogEvent>) -> villa::Result<Option<HubEvent>> + 'a;

/// The next log event: the first of HELD, or what EVENT hears. Quiet when no log event came in SILENT, whatever else came:
/// this connection also hears of every other job.
fn next_of(
    held: &mut VecDeque<LogEvent>,
    silent: Duration,
    event: &mut Hear<'_>,
) -> villa::Result<LogEvent> {
    let deadline = eykt::clock::real_now() + silent;
    loop {
        if let Some(e) = held.pop_front() {
            return Ok(e);
        }
        let left = deadline.saturating_duration_since(eykt::clock::real_now());
        if left.is_zero() {
            return Ok(LogEvent::Quiet);
        }
        if let Some((name, data)) = event(left, held)? {
            held.extend(event_of(&name, data));
        }
    }
}

/// The log event that the hub's event NAME with DATA is; none for any other event.
fn event_of(name: &str, data: serde_json::Value) -> Option<LogEvent> {
    match name {
        "exec/log-chunk" => serde_json::from_value(data).ok().map(LogEvent::Chunk),
        "exec/log-resync" => serde_json::from_value(data).ok().map(LogEvent::Resync),
        "exec/log-end" => serde_json::from_value(data).ok().map(LogEvent::End),
        _ => None,
    }
}

fn decode<T: serde::de::DeserializeOwned>(v: serde_json::Value) -> villa::Result<T> {
    serde_json::from_value(v).map_err(|e| villa::Error::invalid(format!("the hub's answer: {e}")))
}

impl LogSource for Wire<'_, '_, '_> {
    fn subscribe(&mut self, id: &str, at: u64) -> villa::Result<LogSubscribed> {
        // the connection hears the hub's events only once it asked for them
        self.call("subscribe", serde_json::json!({}))?;
        decode(self.call(
            "exec/log/subscribe",
            serde_json::json!({"id": id, "at": at}),
        )?)
    }

    fn next(&mut self) -> villa::Result<LogEvent> {
        let hub = &mut *self.hub;
        next_of(&mut self.held, SILENT, &mut |within, held| {
            hub.event(within, &mut |name, data| held.extend(event_of(&name, data)))
        })
    }

    fn read(&mut self, id: &str, at: u64, max: u64) -> villa::Result<LogSlice> {
        decode(self.call(
            "exec/log",
            serde_json::json!({"id": id, "at": at, "max_bytes": max}),
        )?)
    }

    fn status(&mut self, id: &str) -> villa::Result<ExecStatus> {
        let row: serde_json::Value = self.call("exec/get", serde_json::json!({"id": id}))?;
        decode(row["status"].clone())
    }

    fn back(&mut self, e: villa::Error) -> villa::Result<()> {
        // what the last subscription sent is sent again by the next one
        self.held.clear();
        resume(self.hub, e)
    }
}

/// Follows job ID's log to its end: every byte of it goes to OUT once and in order (OUT gets text as the hub cut it,
/// lines are not added), also when the hub or its jobs service ends and comes back meanwhile. The exit code: 0 at the end
/// of the log.
pub fn follow(
    client: &mut impl LogSource,
    id: &str,
    out: &mut dyn FnMut(&str),
) -> villa::Result<i32> {
    // the next byte to print
    let mut pos = 0;
    loop {
        match follow_from(client, id, &mut pos, out) {
            Ok(()) => return Ok(0),
            Err(e) => client.back(e)?,
        }
    }
}

/// Job ID's log from byte POS to its end, by one subscription; POS is the next byte to print at each moment.
fn follow_from(
    client: &mut impl LogSource,
    id: &str,
    pos: &mut u64,
    out: &mut dyn FnMut(&str),
) -> villa::Result<()> {
    let subscribed = client.subscribe(id, *pos)?;
    if subscribed.pruned.is_some() {
        out(&format!("{REMOVED}\n"));
        *pos = subscribed.from;
    }
    loop {
        match client.next()? {
            LogEvent::Chunk(c) => {
                // a chunk the client has printed already (a resync read it) is skipped
                if c.to > *pos && c.from <= *pos {
                    out(skip_chars(&c.text, *pos - c.from));
                    *pos = c.to;
                }
            }
            LogEvent::Resync(r) => read_to(client, id, pos, r.end, out)?,
            LogEvent::End(e) => {
                // what the end names and the client did not print (an event the hub dropped)
                return read_to(client, id, pos, e.end, out);
            }
            LogEvent::Quiet => {
                if !matches!(client.status(id)?, ExecStatus::Queued | ExecStatus::Running) {
                    // the job ended and its end was not sent: every byte is read (an empty read ends it)
                    return read_to(client, id, pos, u64::MAX, out);
                }
            }
        }
    }
}

/// The text of TEXT after its first SKIP bytes (none when SKIP is not a character start, which the hub never cuts).
fn skip_chars(text: &str, skip: u64) -> &str {
    text.get(skip as usize..).unwrap_or("")
}

/// Reads the bytes from POS to END of job ID's log with `exec/log` and prints them; POS is then the byte to print next.
fn read_to(
    client: &mut impl LogSource,
    id: &str,
    pos: &mut u64,
    end: u64,
    out: &mut dyn FnMut(&str),
) -> villa::Result<()> {
    const READ: u64 = 64 * 1024;
    while *pos < end {
        let slice = client.read(id, *pos, (end - *pos).min(READ))?;
        let at = slice.at.unwrap_or(*pos);
        if at > *pos {
            // the hub holds no bytes before `at` any more
            out(&format!("{REMOVED}\n"));
        }
        let next = slice.next_at.unwrap_or(at);
        if next <= at.max(*pos) {
            break;
        }
        out(slice.text.as_deref().unwrap_or(""));
        *pos = next;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hub that sends EVENTS in order and answers a read of bytes AT.. from TEXT (one read: at most MAX bytes).
    struct Fake {
        subscribed: LogSubscribed,
        events: VecDeque<LogEvent>,
        /// The log's bytes the hub holds, from byte `base`.
        base: u64,
        text: String,
        reads: Vec<(u64, u64)>,
        /// The read (counted from 0) at which the jobs service ends.
        ends_at_read: Option<usize>,
        /// The most bytes that one read answers.
        most: u64,
        /// What the next processes of the service send, each after a new subscription; none is left: it is down.
        lives: VecDeque<Vec<LogEvent>>,
        /// The byte of each subscription.
        asked: Vec<u64>,
    }

    impl LogSource for Fake {
        fn subscribe(&mut self, _: &str, at: u64) -> villa::Result<LogSubscribed> {
            self.asked.push(at);
            Ok(LogSubscribed {
                from: self.subscribed.from.max(at),
                pruned: self.subscribed.pruned.filter(|first| at < *first),
                ..self.subscribed.clone()
            })
        }

        fn back(&mut self, e: villa::Error) -> villa::Result<()> {
            if e.kind() != villa::Kind::Unavailable {
                return Err(e);
            }
            let life = self.lives.pop_front();
            self.events = life
                .ok_or_else(|| villa::Error::unavailable("down until `services restart runners`"))?
                .into();
            Ok(())
        }

        fn next(&mut self) -> villa::Result<LogEvent> {
            self.events
                .pop_front()
                .ok_or_else(|| villa::Error::unavailable("the hub sent nothing more"))
        }

        fn read(&mut self, id: &str, at: u64, max: u64) -> villa::Result<LogSlice> {
            if self.ends_at_read == Some(self.reads.len()) {
                self.ends_at_read = None;
                return Err(villa::Error::unavailable("the link ended"));
            }
            self.reads.push((at, max));
            let max = max.min(self.most);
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
            ends_at_read: None,
            most: u64::MAX,
            lives: VecDeque::new(),
            asked: vec![],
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
            ends_at_read: None,
            most: u64::MAX,
            lives: VecDeque::new(),
            asked: vec![],
        };
        let (out, code) = run(&mut fake);
        assert_eq!(out, format!("{REMOVED}\ntail one\ntail two\n"));
        assert_eq!(out.matches(REMOVED).count(), 1);
        assert_eq!(code, 0);
    }

    /// Bytes 0 to 40 of a log whose service sends FIRST, then ends; the next processes send LIVES.
    fn lives(first: Vec<LogEvent>, lives: Vec<Vec<LogEvent>>) -> Fake {
        Fake {
            subscribed: LogSubscribed {
                id: "j".into(),
                from: 0,
                pruned: None,
            },
            events: first.into(),
            base: 0,
            text: WHOLE.to_string(),
            reads: vec![],
            ends_at_read: None,
            most: u64::MAX,
            lives: lives.into(),
            asked: vec![],
        }
    }

    const WHOLE: &str = "0123456789abcdefghijklmnopqrstuvwxyz!@#$";

    // [D] other jobs change all the time while this log is silent: the client still asks for its job after its silence. A log
    // event that came while something else was asked is not lost
    #[test]
    fn the_changes_of_other_jobs_do_not_end_the_silence_of_a_log() {
        let mut held = VecDeque::new();
        let mut heard = 0;
        let got = next_of(&mut held, Duration::from_millis(20), &mut |_, _| {
            heard += 1;
            assert!(heard < 1000, "the silence never ended");
            stund::real::sleep_blocking(Duration::from_millis(5));
            Ok(Some((
                "bus/change".into(),
                serde_json::json!({"store": "jobs"}),
            )))
        });
        assert_eq!(got.unwrap(), LogEvent::Quiet);

        let got = next_of(&mut held, Duration::from_secs(5), &mut |_, held| {
            held.push_back(end(40));
            Ok(Some((
                "bus/change".into(),
                serde_json::json!({"store": "services"}),
            )))
        });
        assert_eq!(got.unwrap(), end(40));
    }

    // [D] the jobs service ends while its log is followed, and comes back: the view goes on at the next byte, no byte is
    // lost and none is printed two times, also when the new process sends some of them again
    #[test]
    fn follow_goes_on_at_the_next_byte_when_the_service_comes_back() {
        let mut fake = lives(
            vec![chunk(0, &WHOLE[..10])],
            vec![
                vec![],
                vec![chunk(5, &WHOLE[5..20]), chunk(20, &WHOLE[20..]), end(40)],
            ],
        );
        let (out, code) = run(&mut fake);
        assert_eq!(out, WHOLE);
        assert_eq!(code, 0);
        assert_eq!(fake.asked, [0, 10, 10]);
    }

    // [D] the service ends in the middle of the read of a gap: what the first part of that read printed is not printed again
    #[test]
    fn follow_goes_on_at_the_next_byte_when_a_read_is_cut() {
        let gap = LogEvent::Resync(LogResync {
            id: "j".into(),
            end: 40,
        });
        let mut fake = lives(vec![gap], vec![vec![chunk(8, &WHOLE[8..]), end(40)]]);
        fake.most = 8;
        fake.ends_at_read = Some(1);
        let (out, _) = run(&mut fake);
        assert_eq!(out, WHOLE);
        assert_eq!(fake.asked, [0, 8]);
    }

    // [D] the service is down: the view ends with the reason, after what it had
    #[test]
    fn follow_ends_with_the_reason_when_the_service_is_down() {
        let mut fake = lives(vec![chunk(0, &WHOLE[..10])], vec![]);
        let mut out = String::new();
        let e = follow(&mut fake, "j", &mut |s| out.push_str(s)).unwrap_err();
        assert_eq!(e.kind(), villa::Kind::Unavailable);
        assert!(e.message().contains("services restart runners"), "{e:?}");
        assert_eq!(out, WHOLE[..10]);
    }
}

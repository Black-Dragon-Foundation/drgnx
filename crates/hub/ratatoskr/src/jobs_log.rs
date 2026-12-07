//! `jobs log -f`: a job's log as the hub pushes it (docs/guide/jobs.md, "jobs log"; docs/develop/hub.md, "The log
//! feed"). The client subscribes (`exec/log/subscribe`) and prints each chunk the hub sends, so it never polls; on a
//! resync it reads the bytes the hub dropped with `exec/log` (`at`, `max_bytes`), then goes on; at `exec/log-end` it is
//! done.

use runstav::methods::exec::{ExecStatus, LogChunk, LogEnd, LogResync, LogSlice, LogSubscribed};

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
}

/// How long one call to the hub may take.
const CALL: std::time::Duration = std::time::Duration::from_secs(30);
/// How long the client waits for an event before it asks the hub whether the job ended (an end the hub could not
/// deliver is not sent again).
const SILENT: std::time::Duration = std::time::Duration::from_secs(30);

/// The hub's side of a followed log as a user connection gives it: events that come while a call waits are kept, so
/// none is lost.
pub struct Wire<'a> {
    client: &'a mut crate::client::Client,
    held: std::collections::VecDeque<LogEvent>,
}

impl<'a> Wire<'a> {
    pub fn new(client: &'a mut crate::client::Client) -> Wire<'a> {
        Wire {
            client,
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
        self.client
            .call_keeping(method, params, CALL, &mut |name, data| {
                if let Some(e) = event_of(&name, data) {
                    held.push_back(e);
                }
            })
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

impl LogSource for Wire<'_> {
    fn subscribe(&mut self, id: &str, at: u64) -> villa::Result<LogSubscribed> {
        // the connection hears the hub's events only once it asked for them
        self.call("subscribe", serde_json::json!({}))?;
        decode(self.call(
            "exec/log/subscribe",
            serde_json::json!({"id": id, "at": at}),
        )?)
    }

    fn next(&mut self) -> villa::Result<LogEvent> {
        loop {
            if let Some(e) = self.held.pop_front() {
                return Ok(e);
            }
            match self.client.event(SILENT)? {
                Some((name, data)) => {
                    if let Some(e) = event_of(&name, data) {
                        return Ok(e);
                    }
                }
                None => return Ok(LogEvent::Quiet),
            }
        }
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
}

/// Follows job ID's log to its end: every byte of it goes to OUT once and in order (OUT gets text as the hub cut it,
/// lines are not added). The exit code: 0 at the end of the log.
pub fn follow(
    client: &mut impl LogSource,
    id: &str,
    out: &mut dyn FnMut(&str),
) -> villa::Result<i32> {
    let subscribed = client.subscribe(id, 0)?;
    if subscribed.pruned.is_some() {
        out(&format!("{REMOVED}\n"));
    }
    // the next byte to print
    let mut pos = subscribed.from;
    loop {
        match client.next()? {
            LogEvent::Chunk(c) => {
                // a chunk the client has printed already (a resync read it) is skipped
                if c.to > pos && c.from <= pos {
                    out(skip_chars(&c.text, pos - c.from));
                    pos = c.to;
                }
            }
            LogEvent::Resync(r) => pos = read_to(client, id, pos, r.end, out)?,
            LogEvent::End(e) => {
                // what the end names and the client did not print (an event the hub dropped)
                read_to(client, id, pos, e.end, out)?;
                return Ok(0);
            }
            LogEvent::Quiet => {
                if !matches!(client.status(id)?, ExecStatus::Queued | ExecStatus::Running) {
                    // the job ended and its end was not sent: every byte is read (an empty read ends it)
                    read_to(client, id, pos, u64::MAX, out)?;
                    return Ok(0);
                }
            }
        }
    }
}

/// The text of TEXT after its first SKIP bytes (none when SKIP is not a character start, which the hub never cuts).
fn skip_chars(text: &str, skip: u64) -> &str {
    text.get(skip as usize..).unwrap_or("")
}

/// Reads the bytes from POS to END of job ID's log with `exec/log` and prints them; the byte to print next.
fn read_to(
    client: &mut impl LogSource,
    id: &str,
    mut pos: u64,
    end: u64,
    out: &mut dyn FnMut(&str),
) -> villa::Result<u64> {
    const READ: u64 = 64 * 1024;
    while pos < end {
        let slice = client.read(id, pos, (end - pos).min(READ))?;
        let at = slice.at.unwrap_or(pos);
        if at > pos {
            // the hub holds no bytes before `at` any more
            out(&format!("{REMOVED}\n"));
        }
        let next = slice.next_at.unwrap_or(at);
        if next <= at.max(pos) {
            break;
        }
        out(slice.text.as_deref().unwrap_or(""));
        pos = next;
    }
    Ok(pos)
}

#[cfg(test)]
mod tests {
    use super::*;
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

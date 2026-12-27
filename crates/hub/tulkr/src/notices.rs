//! What a server says by itself, for the one owner of the connection. The reader of the connection never waits for the
//! owner, and the queue is limited in number and in bytes. Over a limit it loses what the owner can do without: log lines
//! and progress reports, and diagnostics, which the owner can ask for again ([`Heard::DiagnosticsLost`]). It never loses
//! a status or the start or the end of a progress: a flood of those ends the connection.

use serde_json::Value;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

/// What the server said: a notification of its own, or a request whose effect the owner must see (a refresh, a change of
/// its registrations), then with null parameters.
#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub method: String,
    pub params: Value,
}

impl Notice {
    /// A line of the server's log, or one step of a progress: the next one says as much.
    fn droppable(&self) -> bool {
        match self.method.as_str() {
            "window/logMessage" | "window/showMessage" | "$/logTrace" | "telemetry/event" => true,
            "$/progress" => {
                self.params.pointer("/value/kind").and_then(Value::as_str) == Some("report")
            }
            _ => false,
        }
    }

    /// The file whose diagnostics this is.
    fn diagnosed(&self) -> Option<&str> {
        if self.method != "textDocument/publishDiagnostics" {
            return None;
        }
        self.params.get("uri").and_then(Value::as_str)
    }
}

/// What the owner takes from the queue.
#[derive(Clone, Debug, PartialEq)]
pub enum Heard {
    Notice(Notice),
    /// Diagnostics of one file or more were over the limit and are gone: the owner does not have all of them, and asks
    /// the server again.
    DiagnosticsLost,
}

/// The limits of a queue.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Sizes {
    pub notices: usize,
    pub notice_bytes: usize,
    pub diagnostic_bytes: usize,
}

struct Waiting {
    /// Its place in the order of all that waits.
    seq: u64,
    size: usize,
    notice: Notice,
}

#[derive(Default)]
struct Queue {
    seq: u64,
    others: VecDeque<Waiting>,
    other_bytes: usize,
    /// The newest diagnostics of each file.
    files: HashMap<String, Waiting>,
    /// The files of `files` in the order of their `seq`.
    order: BTreeMap<u64, String>,
    file_bytes: usize,
    lost: bool,
    ended: bool,
}

impl Queue {
    fn waiting(&mut self, size: usize, notice: Notice) -> Waiting {
        self.seq += 1;
        Waiting {
            seq: self.seq,
            size,
            notice,
        }
    }

    fn take_other(&mut self, at: usize) -> Option<Notice> {
        let waiting = self.others.remove(at)?;
        self.other_bytes -= waiting.size;
        Some(waiting.notice)
    }

    fn take_file(&mut self, uri: &str) -> Option<Notice> {
        let waiting = self.files.remove(uri)?;
        self.order.remove(&waiting.seq);
        self.file_bytes -= waiting.size;
        Some(waiting.notice)
    }

    fn pop(&mut self) -> Option<Heard> {
        if std::mem::take(&mut self.lost) {
            return Some(Heard::DiagnosticsLost);
        }
        let other = self.others.front().map(|w| w.seq);
        match self.order.first_key_value() {
            Some((seq, uri)) if other.is_none_or(|other| *seq < other) => {
                let uri = uri.clone();
                self.take_file(&uri).map(Heard::Notice)
            }
            _ => self.take_other(0).map(Heard::Notice),
        }
    }
}

struct Shared {
    sizes: Sizes,
    queue: Mutex<Queue>,
    arrived: Notify,
}

impl Shared {
    fn pop(&self) -> Option<Heard> {
        saman::lock(&self.queue).pop()
    }
}

/// The reader's end of the queue. Its drop says that no more notices come.
pub(crate) struct Sink(Arc<Shared>);

/// The owner's end of the queue. There is one: it cannot be copied, and a take needs it to itself.
pub struct Notices(Arc<Shared>);

pub(crate) fn queue(sizes: Sizes) -> (Sink, Notices) {
    let shared = Arc::new(Shared {
        sizes,
        queue: Mutex::default(),
        arrived: Notify::new(),
    });
    (Sink(shared.clone()), Notices(shared))
}

impl Sink {
    /// NOTICE of SIZE bytes, without a wait. False when the queue can neither hold it nor drop it.
    pub(crate) fn push(&self, notice: Notice, size: usize) -> bool {
        let sizes = self.0.sizes;
        let mut queue = saman::lock(&self.0.queue);
        if let Some(uri) = notice.diagnosed().map(str::to_owned) {
            // the older word on this file is stale, whether the new one fits or not
            queue.take_file(&uri);
            if queue.file_bytes.saturating_add(size) > sizes.diagnostic_bytes {
                queue.lost = true;
            } else {
                let waiting = queue.waiting(size, notice);
                queue.file_bytes += size;
                queue.order.insert(waiting.seq, uri.clone());
                queue.files.insert(uri, waiting);
            }
        } else {
            while queue.others.len() >= sizes.notices
                || queue.other_bytes.saturating_add(size) > sizes.notice_bytes
            {
                let Some(at) = queue.others.iter().position(|w| w.notice.droppable()) else {
                    return notice.droppable();
                };
                queue.take_other(at);
            }
            let waiting = queue.waiting(size, notice);
            queue.other_bytes += size;
            queue.others.push_back(waiting);
        }
        drop(queue);
        self.0.arrived.notify_one();
        true
    }

    /// As [`Sink::push`], for a notice of which one that waits says as much as many.
    pub(crate) fn tell(&self, method: &str) -> bool {
        {
            let mut queue = saman::lock(&self.0.queue);
            if let Some(at) = queue.others.iter().position(|w| w.notice.method == method) {
                queue.take_other(at);
            }
        }
        let notice = Notice {
            method: method.to_owned(),
            params: Value::Null,
        };
        self.push(notice, method.len())
    }
}

impl Drop for Sink {
    fn drop(&mut self) {
        saman::lock(&self.0.queue).ended = true;
        self.0.arrived.notify_one();
    }
}

impl Notices {
    /// The oldest that waits.
    pub fn take(&mut self) -> Option<Heard> {
        self.0.pop()
    }

    /// The oldest, when one is there. `None` once the connection ended and the queue is empty; why it ended is
    /// [`crate::client::Client::ended`].
    pub async fn next(&mut self) -> Option<Heard> {
        loop {
            // made before the look, so that a push between the look and the wait is not lost
            let arrived = self.0.arrived.notified();
            {
                let mut queue = saman::lock(&self.0.queue);
                if let Some(heard) = queue.pop() {
                    return Some(heard);
                }
                if queue.ended {
                    return None;
                }
            }
            arrived.await;
        }
    }
}

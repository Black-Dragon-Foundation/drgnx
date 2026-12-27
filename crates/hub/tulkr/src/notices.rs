//! What a server says by itself, in the queue of the connection's owner. The reader of the connection never waits for
//! the owner: a full queue loses what the owner can do without (log lines and progress reports), and never a status, the
//! start or the end of a progress, or the newest diagnostics of a file.

use serde_json::Value;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

/// A queue holds at most this many times its size in notices that it cannot drop: more ends the connection.
const HARD: usize = 16;

/// A notification of the server's.
#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub method: String,
    pub params: Value,
}

impl Notice {
    /// A line of the server's log, or one step of a progress: the next one says as much.
    pub(crate) fn droppable(&self) -> bool {
        match self.method.as_str() {
            "window/logMessage" | "window/showMessage" | "$/logTrace" | "telemetry/event" => true,
            "$/progress" => {
                self.params.pointer("/value/kind").and_then(Value::as_str) == Some("report")
            }
            _ => false,
        }
    }

    /// The file whose diagnostics this is.
    pub(crate) fn diagnosed(&self) -> Option<&str> {
        if self.method != "textDocument/publishDiagnostics" {
            return None;
        }
        self.params.get("uri").and_then(Value::as_str)
    }
}

#[derive(Default)]
struct Queue {
    waiting: VecDeque<Notice>,
    ended: bool,
}

/// The bounded queue between the reader of a connection and its one owner.
pub struct Notices {
    size: usize,
    queue: Mutex<Queue>,
    arrived: Notify,
}

impl Notices {
    pub fn new(size: usize) -> Arc<Notices> {
        Arc::new(Notices {
            size,
            queue: Mutex::default(),
            arrived: Notify::new(),
        })
    }

    /// NOTICE put at the end, without a wait. False when the queue can neither hold it nor drop it.
    pub(crate) fn push(&self, notice: Notice) -> bool {
        let mut queue = saman::lock(&self.queue);
        if let Some(uri) = notice.diagnosed() {
            queue.waiting.retain(|n| n.diagnosed() != Some(uri));
        }
        if queue.waiting.len() >= self.size {
            match queue.waiting.iter().position(Notice::droppable) {
                Some(at) => {
                    queue.waiting.remove(at);
                }
                None if notice.droppable() => return true,
                None => {}
            }
        }
        if queue.waiting.len() >= self.size.saturating_mul(HARD) {
            return false;
        }
        queue.waiting.push_back(notice);
        drop(queue);
        self.arrived.notify_one();
        true
    }

    /// No more notices come: the connection ended.
    pub(crate) fn end(&self) {
        saman::lock(&self.queue).ended = true;
        self.arrived.notify_one();
    }

    /// The oldest notice that waits.
    pub fn take(&self) -> Option<Notice> {
        saman::lock(&self.queue).waiting.pop_front()
    }

    /// The oldest notice, when one is there. `None` once the connection ended and the queue is empty.
    pub async fn next(&self) -> Option<Notice> {
        loop {
            // made before the look, so that a push between the look and the wait is not lost
            let arrived = self.arrived.notified();
            {
                let mut queue = saman::lock(&self.queue);
                if let Some(notice) = queue.waiting.pop_front() {
                    return Some(notice);
                }
                if queue.ended {
                    return None;
                }
            }
            arrived.await;
        }
    }
}

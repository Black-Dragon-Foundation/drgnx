//! One end of the link between the hub and a service it runs as a process (docs/develop/hub.md, "Services"): the lines of
//! [`runstav::service`] over one end of a socket pair. Both sides use it.
//!
//! - A call waits for its answer in one table; an answer finds its call by the link's own id.
//! - At most [`IN_FLIGHT`] calls wait; the next one is refused at once.
//! - The link ends once: at the peer's end of file, at a line that is no link line, at a queue over its limit or a write
//!   with no progress (`kall`'s rules), or at [`Link::close`]. Then each waiting call ends with no answer, and nothing
//!   more is sent.
//!
//! The order that holds, and the one that does not. Requests and events reach the other side in one queue, in the order
//! that they were sent. An answer does not go into that queue: it goes to its caller at once, so it can overtake an event
//! that was sent before it. An answer that depends on state therefore carries the generation or version of that state,
//! and its reader waits for it, with a bound. The one other way is for an owner of the queue to take what is queued
//! when the answer arrives, which holds all that was sent before it.

use bytes::BytesMut;
use kall::Outbox;
use runstav::line::MAX_HUB_LINE;
use runstav::service::{
    GONE, LinkCaller, LinkEvent, LinkFailure, LinkLine, LinkRequest, decode, encode,
};
use runstav::wire;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::io::AsyncReadExt;
use tokio::net::UnixStream;
use tokio::net::unix::OwnedReadHalf;
use tokio::sync::{mpsc, oneshot};
use tokio_util::codec::{Decoder, LinesCodec};

pub use runstav::service::{IN_FLIGHT, LinkAnswer};

/// How a call ended, when it did end with an answer.
pub type Reply = Result<LinkAnswer, wire::Error>;

/// Why a call was not sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotSent {
    /// The link has ended.
    Ended,
    /// [`IN_FLIGHT`] calls wait already.
    Full,
    /// Its line is over the wire's limit.
    TooLong,
}

/// What the other side asks or tells.
#[derive(Debug)]
pub enum Incoming {
    Request(LinkRequest),
    Event(LinkEvent),
}

/// One end of a link. Dropping it ends it.
pub struct Link {
    out: Arc<Outbox>,
    calls: Arc<Mutex<Calls>>,
}

/// One call this end made.
struct Waiting {
    /// The client's connection it is for.
    conn: Option<u64>,
    /// It may write, so it runs to its end when its client goes.
    writes: bool,
    /// Where its answer goes; none when nobody waits for it.
    answer: Option<oneshot::Sender<Reply>>,
    /// What [`Link::call_held`] keeps while the call is open: it drops with the call, so at its answer and at the end
    /// of the link too.
    held: Held,
}

/// What a caller of [`Link::call_held`] keeps for as long as its call is open.
pub type Held = Option<Box<dyn std::any::Any + Send>>;

/// The calls this end made and waits for.
#[derive(Default)]
struct Calls {
    next: u64,
    /// The calls by their id. One holds its place until the other side answers it or, for one that only reads, until
    /// its client goes.
    waiting: HashMap<u64, Waiting>,
    ended: bool,
}

impl Calls {
    /// The link has ended: each waiting call ends with no answer (its sender drops).
    fn end(&mut self) {
        self.ended = true;
        self.waiting.clear();
    }
}

impl Link {
    /// The link over STREAM, and what the other side asks and tells, in the order of its lines. The channel closes when
    /// the link ends. Runs inside a tokio runtime.
    pub fn open(stream: UnixStream) -> (Link, mpsc::Receiver<Incoming>) {
        let (read, write) = stream.into_split();
        let out = Arc::new(Outbox::new(0));
        let calls: Arc<Mutex<Calls>> = Arc::default();
        let (tell, incoming) = mpsc::channel(IN_FLIGHT);
        let (queue, ours) = (out.clone(), calls.clone());
        saman::spawn("link:write", async move {
            let whole = crate::conn::write_loop(write, queue).await;
            saman::lock(&ours).end();
            drop(whole);
        })
        .detach(
            "ends with the link's queue, which its end closes; a write with no progress is cut",
        );
        let (queue, ours) = (out.clone(), calls.clone());
        saman::spawn("link:read", async move {
            read_lines(read, &queue, &ours, &tell).await;
            saman::lock(&ours).end();
            queue.finish();
        })
        .detach("ends at the other side's end of file or with the link's queue");
        (Link { out, calls }, incoming)
    }

    /// Sends the call METHOD with PARAMS, made by CALLER. The receiver gives its answer, or closes with none when the
    /// link ends first. Calls cross in the order they are made.
    pub fn call(
        &self,
        method: &str,
        params: Value,
        caller: Option<LinkCaller>,
    ) -> Result<oneshot::Receiver<Reply>, NotSent> {
        self.call_held(method, params, caller, |_| None)
    }

    /// [`Link::call`], with OPENED run on the call's id before its line is queued: what it gives is held until the call
    /// is over, so the other side can name an open call only.
    pub fn call_held(
        &self,
        method: &str,
        params: Value,
        caller: Option<LinkCaller>,
        opened: impl FnOnce(u64) -> Held,
    ) -> Result<oneshot::Receiver<Reply>, NotSent> {
        // the line is queued under the lock that gives the id, so the calls cross in the order of their ids
        let mut calls = saman::lock(&self.calls);
        if calls.ended {
            return Err(NotSent::Ended);
        }
        if calls.waiting.len() >= IN_FLIGHT {
            return Err(NotSent::Full);
        }
        calls.next += 1;
        let id = calls.next;
        let held = opened(id);
        let conn = caller.as_ref().map(|c| c.conn_id);
        let line = LinkLine::Request(LinkRequest {
            id,
            method: method.to_string(),
            params,
            caller,
        });
        let text = encode(&line);
        // the other side would end the link at such a line
        if text.len() >= MAX_HUB_LINE {
            return Err(NotSent::TooLong);
        }
        if !self.push_text(text) {
            return Err(NotSent::Ended);
        }
        let (answer, waiting) = oneshot::channel();
        // a method of no row may write
        let writes = runstav::registry::find(method).is_none_or(|m| m.writes);
        calls.waiting.insert(
            id,
            Waiting {
                conn,
                writes,
                answer: Some(answer),
                held,
            },
        );
        Ok(waiting)
    }

    fn push(&self, line: &LinkLine) -> bool {
        self.push_text(encode(line))
    }

    fn push_text(&self, mut text: String) -> bool {
        text.push('\n');
        // at once, also under the test-hooks sequencer: that holds what clients are sent, and a link has none
        self.out.push_now(text.into())
    }

    /// Answers the request ID. An answer that is longer than a line may be is a `too-large` failure.
    pub fn answer(&self, id: u64, reply: Reply) {
        if saman::lock(&self.calls).ended {
            return;
        }
        let line = match reply {
            Ok(answer) => LinkLine::Answer(LinkAnswer { id, ..answer }),
            Err(error) => LinkLine::Failure(LinkFailure { id, error }),
        };
        let text = encode(&line);
        let line = if text.len() < MAX_HUB_LINE {
            line
        } else {
            let error =
                wire::Error::too_large(None, text.len() as u64, MAX_HUB_LINE as u64, Vec::new());
            LinkLine::Failure(LinkFailure { id, error })
        };
        self.push(&line);
    }

    /// Tells the other side EVENT. False when the link has ended, or the event is over the line limit.
    pub fn event(&self, event: &str, data: Value) -> bool {
        if saman::lock(&self.calls).ended {
            return false;
        }
        let text = encode(&LinkLine::Event(LinkEvent {
            event: event.to_string(),
            data,
        }));
        text.len() < MAX_HUB_LINE && self.push_text(text)
    }

    /// The client's connection CONN is gone: nobody waits for its calls any more. A call that only reads gives its
    /// place back, and the other side is told to end it; one that may write holds its place until it is answered, so
    /// that a client that comes and goes starts no writes without a limit.
    pub fn forget(&self, conn: u64) {
        // the line is queued under the lock that gives the ids, after each call that it names
        let mut calls = saman::lock(&self.calls);
        let mut ids = Vec::new();
        calls.waiting.retain(|id, call| {
            if call.conn != Some(conn) {
                return true;
            }
            call.answer = None;
            if !call.writes {
                ids.push(*id);
            }
            call.writes
        });
        if !ids.is_empty() {
            ids.sort_unstable();
            self.push(&LinkLine::Event(LinkEvent {
                event: GONE.to_string(),
                data: serde_json::json!({"ids": ids}),
            }));
        }
    }

    /// Whether the link has ended: a call that it still had is ended after this is true.
    pub fn has_ended(&self) -> bool {
        saman::lock(&self.calls).ended
    }

    /// Ends the link from this side: what is queued is written, then the other side reads the end.
    pub fn close(&self) {
        saman::lock(&self.calls).end();
        self.out.finish();
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.close();
    }
}

/// Reads the other side's lines until its end of file, a line that is no link line, or the end of this side's queue.
async fn read_lines(
    mut read: OwnedReadHalf,
    out: &Outbox,
    calls: &Mutex<Calls>,
    tell: &mpsc::Sender<Incoming>,
) {
    let mut codec = LinesCodec::new_with_max_length(MAX_HUB_LINE);
    let mut buf = BytesMut::with_capacity(8192);
    loop {
        loop {
            let line = match codec.decode(&mut buf) {
                Ok(Some(line)) => line,
                Ok(None) => break,
                Err(e) => {
                    tracing::warn!("a link ends: {e}");
                    return;
                }
            };
            let incoming = match decode(&line) {
                Ok(LinkLine::Request(r)) => Incoming::Request(r),
                Ok(LinkLine::Event(e)) => Incoming::Event(e),
                Ok(LinkLine::Answer(a)) => {
                    answered(calls, a.id, Ok(a));
                    continue;
                }
                Ok(LinkLine::Failure(f)) => {
                    answered(calls, f.id, Err(f.error));
                    continue;
                }
                Err(bad) => {
                    tracing::warn!("a link ends: {bad}");
                    return;
                }
            };
            // a side that takes no requests still gets its answers
            if tell.send(incoming).await.is_err() {
                tracing::debug!("a link's request had no taker");
            }
        }
        tokio::select! {
            read = read.read_buf(&mut buf) => if !matches!(read, Ok(n) if n > 0) {
                return;
            },
            () = out.closed() => return,
        }
    }
}

/// Gives the call ID its answer. A late one, after the caller went, is dropped.
fn answered(calls: &Mutex<Calls>, id: u64, reply: Reply) {
    let Some(call) = saman::lock(calls).waiting.remove(&id) else {
        return;
    };
    // the call is over before its caller hears of it
    drop(call.held);
    if let Some(waiting) = call.answer {
        saman::delivered(waiting.send(reply), "link: a call's answer");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pair() -> (
        (Link, mpsc::Receiver<Incoming>),
        (Link, mpsc::Receiver<Incoming>),
    ) {
        let (a, b) = UnixStream::pair().expect("a socket pair");
        (Link::open(a), Link::open(b))
    }

    async fn request(from: &mut mpsc::Receiver<Incoming>) -> LinkRequest {
        match from.recv().await {
            Some(Incoming::Request(r)) => r,
            other => panic!("no request: {other:?}"),
        }
    }

    // calls cross in order, each answer reaches its own call whatever the order of the answers, and an event crosses
    #[test]
    fn an_answer_reaches_its_call() {
        saman::block_on_current(async {
            let ((hub, _from_service), (service, mut from_hub)) = pair();
            let first = hub.call("a/one", json!({"n": 1}), None).expect("sent");
            let second = hub.call("a/two", json!({"n": 2}), None).expect("sent");
            let one = request(&mut from_hub).await;
            let two = request(&mut from_hub).await;
            assert_eq!(
                (one.method.as_str(), two.method.as_str()),
                ("a/one", "a/two")
            );
            service.answer(
                two.id,
                Err(wire::Error::new(wire::ErrorCode::NoMethod, "no")),
            );
            service.answer(
                one.id,
                Ok(LinkAnswer {
                    id: 0,
                    result: json!("first"),
                    ignored: vec!["x".into()],
                    generation: 0,
                }),
            );
            let got = first.await.expect("answered").expect("a result");
            assert_eq!(
                (got.result, got.ignored),
                (json!("first"), vec!["x".to_string()])
            );
            assert_eq!(
                second.await.expect("answered").expect_err("a failure").code,
                wire::ErrorCode::NoMethod
            );
        })
    }

    // the client that goes ends its wait for every call; a call that writes holds its place until its service ends it
    #[test]
    fn a_write_keeps_its_place_until_the_service_ends_it() {
        saman::block_on_current(async {
            let ((hub, mut from_service), (service, mut from_hub)) = pair();
            let caller = || {
                Some(LinkCaller {
                    class: runstav::registry::Class::User,
                    sid: None,
                    job: None,
                    conn_id: 7,
                })
            };
            let call = || hub.call("runners/add", json!({}), caller());
            let mut waiting = Vec::new();
            let mut asked = Vec::new();
            for _ in 0..IN_FLIGHT {
                waiting.push(call().expect("a place"));
                asked.push(request(&mut from_hub).await);
            }
            hub.forget(7);
            for one in waiting {
                assert!(one.await.is_err(), "the client's wait ends");
            }
            assert_eq!(call().err(), Some(NotSent::Full), "each keeps its place");
            service.answer(
                asked[0].id,
                Ok(LinkAnswer {
                    id: 0,
                    result: json!(1),
                    ignored: Vec::new(),
                    generation: 0,
                }),
            );
            // the hub reads this line after the answer
            service.call("b/after", json!({}), None).expect("sent");
            request(&mut from_service).await;
            call().expect("the ended call gave its place back");
        })
    }

    // the end of the link ends each waiting call with no answer, a later call is not sent, and nothing more crosses
    #[test]
    fn an_ended_link_answers_nothing() {
        saman::block_on_current(async {
            let ((hub, mut from_service), (service, mut from_hub)) = pair();
            let waiting = hub.call("a/one", json!({}), None).expect("sent");
            let asked = request(&mut from_hub).await;
            hub.close();
            assert!(waiting.await.is_err(), "no answer after the end");
            assert!(from_hub.recv().await.is_none(), "the service reads the end");
            service.answer(
                asked.id,
                Ok(LinkAnswer {
                    id: 0,
                    result: json!(1),
                    ignored: Vec::new(),
                    generation: 0,
                }),
            );
            assert!(from_service.recv().await.is_none());
            assert_eq!(
                hub.call("a/one", json!({}), None).err(),
                Some(NotSent::Ended)
            );
            assert!(
                !service.event("e", json!({})),
                "an ended link tells nothing"
            );
        })
    }

    // the call over the limit is refused at once; an answer makes room for one
    #[test]
    fn the_calls_in_flight_have_a_limit() {
        saman::block_on_current(async {
            let ((hub, _from_service), (service, mut from_hub)) = pair();
            let mut waiting = Vec::new();
            for _ in 0..IN_FLIGHT {
                waiting.push(hub.call("a/b", json!({}), None).expect("sent"));
            }
            assert_eq!(hub.call("a/b", json!({}), None).err(), Some(NotSent::Full));
            let one = request(&mut from_hub).await;
            service.answer(
                one.id,
                Err(wire::Error::new(wire::ErrorCode::NoMethod, "no")),
            );
            assert!(waiting.remove(0).await.is_ok());
            assert!(hub.call("a/b", json!({}), None).is_ok());
        })
    }

    // a line that is no link line ends the link: a peer that writes garbage is not trusted further
    #[test]
    fn a_bad_line_ends_the_link() {
        saman::block_on_current(async {
            let (a, mut b) = UnixStream::pair().expect("a socket pair");
            let (hub, mut from_service) = Link::open(a);
            let waiting = hub.call("a/b", json!({}), None).expect("sent");
            tokio::io::AsyncWriteExt::write_all(&mut b, b"not a line\n")
                .await
                .expect("written");
            assert!(from_service.recv().await.is_none());
            assert!(waiting.await.is_err());
        })
    }

    // a line over the wire's limit would end the link at the other side: it is not sent, and the link goes on
    #[test]
    fn a_line_over_the_limit_is_not_sent_and_the_link_stays() {
        saman::block_on_current(async {
            let ((hub, _from_service), (_service, mut from_hub)) = pair();
            let big = json!("x".repeat(MAX_HUB_LINE));
            assert_eq!(
                hub.call("a/b", big.clone(), None).err(),
                Some(NotSent::TooLong)
            );
            assert!(!hub.event("e", big), "nor is an event");
            let _waiting = hub.call("a/b", json!({}), None).expect("sent");
            assert_eq!(request(&mut from_hub).await.method, "a/b");
        })
    }
}

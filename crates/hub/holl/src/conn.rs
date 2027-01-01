//! One connection (design 4.1, 5.3): the peer-uid check first, then the hub's challenge, then lines in through the
//! 1 MiB codec to [`Front::line`], and lines out through a writer task
//! of its own with a queue that drops a client that stopped reading (16 MiB queued, or 10 s without the write making
//! progress), so one stopped client never stalls another.  With the `test-hooks` feature a line calling
//! `__test_flood`, `__test_owner_gone`, `__test_advance`, `__test_runner_line`, `__test_runner_rest`, `__test_matrix_ask`,
//! `__test_browser_endpoint`, `__test_sql` (among others below) is served
//! here, before the dispatcher (none is a method of the registry), and under `serve --test-sequencer` lines are read and
//! served in the order the `sequencer` gives (`__test_barrier` is its own).
//!
//! The queue and the choice between reading and stopping are a pure core (`kall::pure`, tested in every order) behind
//! `kall::Outbox`; this file is the shell that does the I/O and feeds the core every event.
//!
//! After `mcp/attach` is answered (an outside agent's bridge), the connection is MCP's: the answer and any call in
//! flight are written, and the bytes after the attach line go to [`crate::sessions::Sessions::serve_outside`].

#[cfg(test)]
mod tests;

use crate::clock;
use crate::front::Front;
use crate::hello::{Handoff, Session, Socket};
use bytes::BytesMut;
use runstav::line;
use runstav::proof;
use serde_json::json;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio_util::codec::Decoder;

pub use kall::{MAX_QUEUED, Outbox, STUCK_AFTER};
pub use stofn::caller::peer_allowed;

/// The writer task: lines in order, each write given [`STUCK_AFTER`] on the hub's clock to make progress.  It reports
/// a line written only after writing it all (a `Written` follows its `Push`), and at most one of a refused and a stuck
/// write, then ends.  When the queue was finished and written whole (never closed), the write half comes back:
/// `mcp/attach` hands it on.
pub(crate) async fn write_loop(mut w: OwnedWriteHalf, out: Arc<Outbox>) -> Option<OwnedWriteHalf> {
    while let Some(line) = out.next().await {
        let mut rest = line.as_bytes();
        while !rest.is_empty() {
            let step = tokio::select! {
                // timer: peer-may-vanish — a client that stops reading sends no notice; a write with no progress is stuck
                r = clock::timeout(STUCK_AFTER, w.write(rest)) => r,
                () = out.closed() => return None,
            };
            match step {
                Ok(Ok(n)) if n > 0 => rest = &rest[n..],
                Ok(Ok(_)) | Ok(Err(_)) => {
                    out.gone("closed a client whose socket refused a write");
                    return None;
                }
                Err(_) => {
                    out.stuck("dropped a client that stopped reading: no progress for 10 s");
                    return None;
                }
            }
        }
        out.written(line.len());
    }
    let whole = out.whole();
    out.close("closed a connection");
    whole.then_some(w)
}

/// A connection's reading side: its socket's bytes, decoded into lines.
struct Reader {
    codec: tokio_util::codec::LinesCodec,
    buf: BytesMut,
}

impl Reader {
    fn new() -> Reader {
        Reader {
            codec: line::codec(),
            buf: BytesMut::with_capacity(8192),
        }
    }

    /// The next line to serve, read from R: none once reading stops (the client's EOF, which is the last read event, a
    /// read error, a malformed line, or a close).  Whether a line read is served is the core's choice.
    async fn next(&mut self, r: &mut OwnedReadHalf, out: &Outbox) -> Option<String> {
        loop {
            match self.codec.decode(&mut self.buf) {
                Ok(Some(l)) => return out.line_read().then_some(l),
                Ok(None) => {}
                Err(e) => {
                    out.close(&format!("closed a connection: {e}"));
                    return None;
                }
            }
            if !out.reading() {
                return None;
            }
            let n = tokio::select! {
                n = r.read_buf(&mut self.buf) => n,
                () = out.closed() => return None,
            };
            match n {
                // EOF: a partial line is dropped with the connection; what is queued is still written
                Ok(0) => {
                    out.finish();
                    return None;
                }
                Ok(_) => {}
                Err(e) => {
                    out.read_error(&format!("closed a connection: {e}"));
                    return None;
                }
            }
        }
    }
}

/// Serve one connection accepted on SOCKET until it closes.
pub async fn serve(stream: UnixStream, front: Arc<Front>, socket: Socket) {
    // under the sequencer the connection's own writes are serving steps: its challenge, its answers, what its
    // requests broadcast
    #[cfg(feature = "test-hooks")]
    if crate::sequencer::current().is_some() {
        return crate::sequencer::in_serving_step(serve_conn(stream, front, socket)).await;
    }
    serve_conn(stream, front, socket).await
}

async fn serve_conn(stream: UnixStream, front: Arc<Front>, socket: Socket) {
    let id = front.next_conn();
    let cred = match stream.peer_cred() {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(
                conn = id,
                "refused a connection whose peer cannot be read: {e}"
            );
            return;
        }
    };
    if !peer_allowed(cred.uid(), front.uid) {
        tracing::warn!(
            conn = id,
            peer_pid = cred.pid(),
            peer_uid = cred.uid(),
            "refused a connection from another uid"
        );
        return;
    }
    tracing::debug!(conn = id, peer_pid = cred.pid(), "accepted a connection");
    let (mut r, w) = stream.into_split();
    let out = Arc::new(Outbox::new(id));
    // known to the front until it is gone: the hub's end closes it
    front.serving(id, &out);
    // its slow calls run beside the line, so they share the front
    front.know_self();
    // known to the sequencer before its challenge: every line on it comes after
    #[cfg(feature = "test-hooks")]
    let sequencer = crate::sequencer::current().map(|s| {
        let mail = s.register(id, out.clone());
        (s, mail)
    });
    let writer = clock::spawn("conn:write", write_loop(w, out.clone()));
    let mut session = Session::new(id, socket);
    session.peer_pid = cred.pid();
    // read now: a parent that ends later is not seen
    let peer = cred.pid();
    session.peer = saman::blocking::FS
        .run("holl-origin", move |b| crate::origin::Peer::read(b, peer))
        .await
        .unwrap_or_default();
    // the hub's challenge, the first line on every connection (design 4.2)
    match proof::nonce() {
        Ok(n) => {
            session.hub_nonce = n;
            out.event("challenge", json!({"nonce": session.hub_nonce}));
        }
        Err(e) => out.close(&format!("closed a connection: {e}")),
    }
    let mut reader = Reader::new();
    // `mcp/attach` answered: the identity the rest of the connection's bytes are MCP for
    let mut attached = None;
    #[cfg(feature = "test-hooks")]
    let sequenced = match sequencer {
        Some((seq, mail)) => {
            attached = sequenced(
                &seq,
                mail,
                &r,
                (&mut reader.codec, &mut reader.buf),
                &front,
                &out,
                &mut session,
            )
            .await;
            seq.unregister(id);
            true
        }
        None => false,
    };
    #[cfg(not(feature = "test-hooks"))]
    let sequenced = false;
    if !sequenced {
        while let Some(l) = reader.next(&mut r, &out).await {
            #[cfg(feature = "test-hooks")]
            if said_origin::serve(&front, &mut session, &out, &l)
                || flood::serve(&out, &l).await
                || owner_gone::serve(&front, &out, &l).await
                || advance::serve(&front, &out, &l).await
                || runner_line::serve(&front, &out, &l).await
                || probe::serve(&front, &out, &l, session.conn).await
                || matrix_ask::serve(&front, &out, &l).await
                || browser_endpoint::serve(&out, &l).await
                || real_wait::serve(&out, &l)
                || block_workers::serve(&out, &l)
                || test_group::serve(&out, &l).await
                || nofile::serve(&out, &l).await
                || buffer_views::serve(&front, &out, &l)
                || services_run::serve(&front, &out, &l).await
                || of_the_search::serve(&front, &out, &l).await
                || hold_fsync::serve(&front, &out, &l).await
                || test_sql::serve(&front, &out, &l).await
                || barrier_refused(&out, &l)
            {
                continue;
            }
            front.line(&mut session, &out, &l).await;
            if let Some(handoff) = session.take_handoff() {
                // what follows the line in the reader's buffer is the first MCP bytes, never a hub line
                attached = Some(handoff);
                break;
            }
        }
    }
    front.gone(id);
    let Some(a) = attached else {
        annall::done(writer.await, "conn");
        return;
    };
    // the answer written first, then the connection is MCP's from its next byte
    out.attached();
    let Ok(Some(w)) = writer.await else {
        return;
    };
    let rest = std::io::Cursor::new(reader.buf.to_vec());
    let Handoff::Agent(a) = a;
    front
        .mcp
        .serve_outside(a.who, a.guard, a.tier, rest.chain(r), w)
        .await;
}

/// The read loop under the sequencer (test-hooks): the socket is read when the sequencer asks (each readable socket
/// asks it to), and a line is served when it hands it back.  The identity `mcp/attach` answered, if it was.
#[cfg(feature = "test-hooks")]
async fn sequenced(
    seq: &crate::sequencer::Sequencer,
    mut mail: tokio::sync::mpsc::UnboundedReceiver<crate::sequencer::Msg>,
    r: &tokio::net::unix::OwnedReadHalf,
    (codec, buf): (&mut tokio_util::codec::LinesCodec, &mut BytesMut),
    front: &Front,
    out: &Arc<Outbox>,
    session: &mut Session,
) -> Option<Handoff> {
    use crate::sequencer::{End, Msg};
    // asked to be read and not read since; read EOF; an `mcp/attach` handed over and not served
    let (mut kicked, mut ended, mut attaching) = (false, false, false);
    loop {
        tokio::select! {
            biased;
            m = mail.recv() => match m {
                None => return None,
                Some(Msg::Drain(reply)) => {
                    kicked = false;
                    let d = drain(r, codec, buf, out, attaching);
                    ended |= d.end.is_some();
                    attaching |= d.lines.last().is_some_and(|l| l.attach);
                    let closed = d.end == Some(End::Closed);
                    annall::done(reply.send(d), "reply send");
                    if closed {
                        return None;
                    }
                }
                Some(Msg::Serve(l, done)) => {
                    if out.line_read()
                        && !(said_origin::serve(front, session, out, &l)
                            || flood::serve(out, &l).await
                            || owner_gone::serve(front, out, &l).await
                            || advance::serve(front, out, &l).await
                            || runner_line::serve(front, out, &l).await
                            || probe::serve(front, out, &l, session.conn).await
                            || matrix_ask::serve(front, out, &l).await
                            || browser_endpoint::serve(out, &l).await
                            || real_wait::serve(out, &l)
                            || buffer_views::serve(front, out, &l)
                            || services_run::serve(front, out, &l).await)
                    {
                        front.line(session, out, &l).await;
                    }
                    if crate::sequencer::Line::read(l).attach {
                        attaching = false;
                    }
                    let handoff = session.take_handoff();
                    annall::done(done.send(()), "done send");
                    if handoff.is_some() {
                        return handoff;
                    }
                }
                Some(Msg::Finish) => {
                    // EOF, and every line served: what is queued is still written
                    out.finish();
                    return None;
                }
            },
            _ = r.readable(), if !kicked && !ended => {
                kicked = true;
                seq.kick();
            }
            () = out.closed() => return None,
        }
    }
}

/// R read to `WouldBlock` (or EOF, or an error, which closes OUT), and the complete lines in BUF decoded: none after
/// an `mcp/attach` (ATTACHING: one is waiting to be served), whose bytes may be MCP's.
#[cfg(feature = "test-hooks")]
fn drain(
    r: &tokio::net::unix::OwnedReadHalf,
    codec: &mut tokio_util::codec::LinesCodec,
    buf: &mut BytesMut,
    out: &Outbox,
    attaching: bool,
) -> crate::sequencer::Drained {
    use crate::sequencer::{Drained, End, Line};
    use rustix::io::Errno;
    let mut end = None;
    // read(2) itself first: tokio's `try_read` answers WouldBlock without reading while the reactor has not yet seen
    // the socket readable, and a line the client finished writing must be in this drain (the sequencer's premise)
    let mut chunk = [0u8; 8192];
    loop {
        match rustix::io::read(r.as_ref(), &mut chunk[..]) {
            Ok(0) => {
                end = Some(End::Eof);
                break;
            }
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e == Errno::AGAIN || e == Errno::WOULDBLOCK => break,
            Err(e) if e == Errno::INTR => {}
            Err(e) => {
                out.close(&format!("closed a connection: {e}"));
                end = Some(End::Closed);
                break;
            }
        }
    }
    // then tokio's own read to WouldBlock, which clears its readiness (so `readable()` waits for new bytes rather than
    // firing at once), with whatever came meanwhile
    while end.is_none() {
        // room first: a read into no room returns 0, which is EOF
        buf.reserve(8192);
        match r.try_read_buf(buf) {
            Ok(0) => end = Some(End::Eof),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(e) => {
                out.close(&format!("closed a connection: {e}"));
                end = Some(End::Closed);
            }
        }
    }
    let mut lines: Vec<Line> = Vec::new();
    let mut waiting = attaching;
    while end != Some(End::Closed) && !waiting {
        match codec.decode(buf) {
            Ok(Some(l)) => {
                let l = Line::read(l);
                waiting = l.attach;
                lines.push(l);
            }
            Ok(None) => break,
            Err(e) => {
                out.close(&format!("closed a connection: {e}"));
                end = Some(End::Closed);
            }
        }
    }
    Drained {
        partial: !waiting && !buf.is_empty(),
        lines,
        end,
    }
}

/// A test hook's answer to the request ID of METHOD, through the hub's one answer writer
/// ([`crate::front::answer_line`]), as every other answer.
#[cfg(feature = "test-hooks")]
fn hook_answer(out: &Outbox, method: &str, id: runstav::wire::Id, result: serde_json::Value) {
    out.push(crate::front::answer_line(
        0,
        Some(method),
        id,
        Ok(result),
        vec![],
    ));
}

/// `__test_barrier` on a hub without `--test-sequencer` (test-hooks): refused (true), else left to the dispatcher.
#[cfg(feature = "test-hooks")]
fn barrier_refused(out: &Outbox, line: &str) -> bool {
    use runstav::wire::{Error, ErrorAnswer, ErrorCode, Request};
    let Ok(req) = serde_json::from_str::<Request>(line) else {
        return false;
    };
    if req.method != "__test_barrier" {
        return false;
    }
    if let Some(id) = req.id {
        let a = serde_json::to_string(&ErrorAnswer {
            id,
            error: Error::new(
                ErrorCode::NotAllowed,
                "the hub runs without a sequencer (serve --test-sequencer)",
            ),
        })
        .expect("an answer serializes");
        out.push(format!("{a}\n").into());
    }
    true
}

/// `__test_services_run` (test-hooks): answered `true` once the process of each service runs
/// ([`crate::services::Services::all_run`]). The conformance harness waits on it under the sequencer.
#[cfg(feature = "test-hooks")]
mod services_run {
    use super::Outbox;
    use crate::front::Front;
    use runstav::wire::Request;

    /// Serve LINE when it is a `__test_services_run` request (true), else leave it to the dispatcher.
    pub(super) async fn serve(front: &Front, out: &Outbox, line: &str) -> bool {
        let Ok(req) = serde_json::from_str::<Request>(line) else {
            return false;
        };
        if req.method != "__test_services_run" {
            return false;
        }
        front.services.all_run().await;
        if let Some(id) = req.id {
            super::hook_answer(out, &req.method, id, serde_json::Value::Bool(true));
        }
        true
    }
}

/// `__test_buffer_views` (test-hooks): the editors' buffer views open now and the frame bodies built so far
/// ([`crate::editor::Buffers::counts`]), answered `{views, built}`.
#[cfg(feature = "test-hooks")]
mod buffer_views {
    use super::Outbox;
    use crate::front::Front;
    use runstav::wire::Request;
    use serde_json::json;

    /// Serve LINE when it is a `__test_buffer_views` request (true), else leave it to the dispatcher.
    pub(super) fn serve(front: &Front, out: &Outbox, line: &str) -> bool {
        let Ok(req) = serde_json::from_str::<Request>(line) else {
            return false;
        };
        if req.method != "__test_buffer_views" {
            return false;
        }
        let (views, built) = front.core.buffers.counts();
        if let Some(id) = req.id {
            super::hook_answer(
                out,
                &req.method,
                id,
                json!({"views": views, "built": built}),
            );
        }
        true
    }
}

/// What the process of the search says of itself (test-hooks): `__test_projects_ended`, how many open projects it ended
/// (store closed and awaited) so far, as `{ended}`; `__test_env {names}`, which of these variables it has, as `{set}`.
#[cfg(feature = "test-hooks")]
mod of_the_search {
    use super::Outbox;
    use crate::front::Front;
    use runstav::wire::Request;

    /// Serve LINE when it is one of these requests (true), else leave it to the dispatcher.
    pub(super) async fn serve(front: &Front, out: &Outbox, line: &str) -> bool {
        let Ok(req) = serde_json::from_str::<Request>(line) else {
            return false;
        };
        if !matches!(req.method.as_str(), "__test_projects_ended" | "__test_env") {
            return false;
        }
        let answer = front.search.test_call(&req.method, req.params).await;
        if let Some(id) = req.id {
            let method = Some(req.method.as_str());
            out.push(crate::front::answer_line(0, method, id, answer, vec![]));
        }
        true
    }
}

/// `__test_sql {store, sql: [statement, ...]}` (test-hooks): a harness's write into a store while the hub runs, made by
/// the store's own writer in one transaction, so no outside connection writes a live store (the store standard's seed
/// doors: `urdr::seed` makes a new file, `urdr::seed_into` writes one between a stop and a start, and this is the third).
/// `work.db` writes through the graph's writer and answers `{store, version}`, the version the transaction's `tx` id;
/// `search.db` writes through its store's writer and answers `{store}`. Any other store is `invalid-params`.
/// `__test_origin {origin}` (test-hooks): a test says where this connection comes from (`editor`, `other`, `program`;
/// none: as the system says, and the answer is the words for it). The tests of the hub answer cards from a test program,
/// below the agents they attach. The installed build has no such door.
#[cfg(feature = "test-hooks")]
mod said_origin {
    use super::Outbox;
    use crate::front::Front;
    use crate::hello::Session;
    use crate::origin::Origin;
    use runstav::wire::Request;
    use serde_json::json;

    /// Serve LINE when it is a `__test_origin` request (true), else leave it to the dispatcher.
    pub(super) fn serve(front: &Front, session: &mut Session, out: &Outbox, line: &str) -> bool {
        let Ok(req) = serde_json::from_str::<Request>(line) else {
            return false;
        };
        if req.method != "__test_origin" {
            return false;
        }
        let word = req.params["origin"].as_str();
        session.peer.said = match word {
            Some("editor") => Some(Origin::Editor),
            Some("other") => Some(Origin::Other),
            Some("program") => Some(Origin::Program { agent: None }),
            _ => None,
        };
        let answer = match word {
            Some(_) => json!(true),
            None => json!(front.origin(session).words()),
        };
        if let Some(id) = req.id {
            out.push(crate::front::answer_line(
                0,
                Some(&req.method),
                id,
                Ok(answer),
                vec![],
            ));
        }
        true
    }
}

#[cfg(feature = "test-hooks")]
mod test_sql {
    use super::Outbox;
    use crate::front::Front;
    use runstav::wire::{Error, ErrorCode, Request};
    use serde_json::{Value, json};

    /// Serve LINE when it is a `__test_sql` request (true), else leave it to the dispatcher.
    pub(super) async fn serve(front: &Front, out: &Outbox, line: &str) -> bool {
        let Ok(req) = serde_json::from_str::<Request>(line) else {
            return false;
        };
        if req.method != "__test_sql" {
            return false;
        }
        let script = req.params["sql"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(";\n")
            })
            .unwrap_or_default();
        let store = req.params["store"].as_str().unwrap_or_default().to_owned();
        let answer = write(front, &store, script).await;
        if let Some(id) = req.id {
            out.push(crate::front::answer_line(
                0,
                Some(&req.method),
                id,
                answer,
                vec![],
            ));
        }
        true
    }

    /// SCRIPT run by STORE's writer: the answer, or why not.
    async fn write(front: &Front, store: &str, script: String) -> Result<Value, Error> {
        let failed = |e: String| Error::new(ErrorCode::InvalidParams, e);
        match store {
            "work.db" => {
                // the hub's own class: the transaction's `tx` row names the hub, as a timer's write does
                let hub = stofn::caller::Caller {
                    class: runstav::registry::Class::Service,
                    sid: None,
                    job: None,
                    conn_id: 0,
                };
                let version = front
                    .writer
                    .write(&hub, "__test_sql", move |tx| {
                        tx.sql().execute_batch(&script)?;
                        Ok(tx.id())
                    })
                    .await
                    .map_err(|e| failed(e.to_string()))?;
                Ok(json!({"store": store, "version": version}))
            }
            "search.db" => {
                let params = json!({"sql": script});
                front.search.test_call("__test_sql", params).await
            }
            other => Err(failed(format!(
                "{other}: no store with a test write door (work.db, search.db)"
            ))),
        }
    }
}

/// `__test_hold_fsync {on?, ask?, service?}` (test-hooks): the fault drill's hold of the flush. With `on`, every sync thread
/// of the hub's stores (the stores on the hub's `Disks`) waits before its next checkpoint while `on` is true; with
/// `ask: true` each is asked for a checkpoint now, so each waits in the hold. With neither, nothing changes. With `service`
/// (`runners`), all this is about the stores of that service's process and not the hub's. Answered `{asked, held}`: the
/// sync threads asked, and the ones that wait in the hold now; `{error}` when the service does not answer.
#[cfg(feature = "test-hooks")]
pub(crate) mod hold_fsync {
    use super::Outbox;
    use crate::front::Front;
    use runstav::service::Service;
    use runstav::wire::Request;
    use serde_json::{Value, json};

    /// The hub's call to a service about the stores of its process, with the same params.
    pub(crate) const IN_SERVICE: &str = "test/hold-fsync";

    /// What PARAMS ask for of DISKS, done, and the answer.
    pub(crate) fn on(disks: &urdr::disk::Disks, params: &Value) -> Value {
        let asked = match params["on"].as_bool() {
            Some(on) => disks.hold_sync(on, params["ask"].as_bool().unwrap_or(false)),
            None => 0,
        };
        json!({"asked": asked, "held": disks.held_syncs()})
    }

    /// Serve LINE when it is a `__test_hold_fsync` request (true), else leave it to the dispatcher.
    pub(super) async fn serve(front: &Front, out: &Outbox, line: &str) -> bool {
        let Ok(req) = serde_json::from_str::<Request>(line) else {
            return false;
        };
        if req.method != "__test_hold_fsync" {
            return false;
        }
        let answer = match serde_json::from_value::<Service>(req.params["service"].clone()) {
            Ok(service) => {
                let params = req.params.clone();
                let held = front.services.call(service, IN_SERVICE, params, None).await;
                held.map_or_else(|e| json!({"error": e.message}), |held| held.result)
            }
            Err(_) => on(&front.search.disks(), &req.params),
        };
        if let Some(id) = req.id {
            super::hook_answer(out, &req.method, id, answer);
        }
        true
    }
}

/// `__test_owner_gone {owner}` (test-hooks): the sessions OWNER owns closed as if it had died, now; answered with how
/// many.
#[cfg(feature = "test-hooks")]
mod owner_gone {
    use super::Outbox;
    use crate::front::Front;
    use runstav::wire::Request;
    use serde_json::json;

    /// Serve LINE when it is a `__test_owner_gone` request (true), else leave it to the dispatcher.
    pub(super) async fn serve(front: &Front, out: &Outbox, line: &str) -> bool {
        let Ok(req) = serde_json::from_str::<Request>(line) else {
            return false;
        };
        if req.method != "__test_owner_gone" {
            return false;
        }
        let owner = req.params["owner"]
            .as_u64()
            .and_then(|o| u32::try_from(o).ok())
            .unwrap_or(0);
        let closed = front.mcp.owner_gone(owner).await;
        if let Some(id) = req.id {
            super::hook_answer(out, &req.method, id, json!({"closed": closed}));
        }
        true
    }
}

/// `__test_advance {ms, service?}` (test-hooks): the virtual clock moved by MS ([`clock::advance`]); answered with
/// `{now_ms, woken, origins, busy, unnamed}`, or refused when the hub runs on the real clock (no `serve --test-clock`).
/// With SERVICE, the clock of that service's process ([`crate::service_child::test_clock`]) and not the hub's.
#[cfg(feature = "test-hooks")]
mod advance {
    use super::Outbox;
    use crate::clock;
    use crate::front::Front;
    use runstav::wire::{Error, ErrorAnswer, ErrorCode, Request};
    use serde_json::json;
    use std::time::Duration;

    /// The answer ERROR to the request ID.
    fn refuse(out: &Outbox, id: Option<runstav::wire::Id>, error: Error) {
        if let Some(id) = id {
            let a = serde_json::to_string(&ErrorAnswer { id, error }).expect("an error serializes");
            out.push(format!("{a}\n").into());
        }
    }

    /// Serve LINE when it is a `__test_advance` request (true), else leave it to the dispatcher.
    pub(super) async fn serve(front: &Front, out: &Outbox, line: &str) -> bool {
        let Ok(req) = serde_json::from_str::<Request>(line) else {
            return false;
        };
        if req.method != "__test_advance" {
            return false;
        }
        if let Ok(service) = serde_json::from_value(req.params["service"].clone()) {
            let ms = json!({"ms": req.params["ms"]});
            // waited for in this step, so the next line of the test comes after it
            let moved = front
                .services
                .call(service, crate::service_child::test_clock::ADVANCE, ms, None)
                .await;
            match (moved, req.id) {
                (Ok(moved), Some(id)) => super::hook_answer(out, &req.method, id, moved.result),
                (Ok(_), None) => {}
                (Err(e), id) => refuse(out, id, e),
            }
            return true;
        }
        if !clock::is_virtual() {
            let real = Error::new(ErrorCode::NotAllowed, "the hub runs on the real clock");
            refuse(out, req.id, real);
            return true;
        }
        let ms = req.params["ms"].as_u64().unwrap_or(0);
        let a = clock::advance(Duration::from_millis(ms)).await;
        // what the woken tasks wrote, before the answer
        if let Some(seq) = crate::sequencer::current() {
            seq.release();
        }
        if let Some(id) = req.id {
            let result = json!({"now_ms": a.now_ms, "woken": a.woken, "origins": a.origins, "busy": a.busy, "unnamed": a.unnamed});
            super::hook_answer(out, &req.method, id, result);
        }
        true
    }
}

/// `__test_runner_line {text}` (test-hooks): TEXT written as a line by a thread that the `serve` of the local runner
/// started in the jobs service's process, answered once it is written: true, or false where no `serve` runs on a double
/// of the OS or the service does not answer. The idle-minute test reads where such a line goes.
///
/// `__test_runner_rest` (test-hooks): answered in the same way when the loop of that `serve` rests, so what a job's end sets
/// off there (removals, sizes, the register) is written.
#[cfg(feature = "test-hooks")]
mod runner_line {
    use super::Outbox;
    use crate::front::Front;
    use runstav::wire::Request;
    use serde_json::json;

    /// Serve LINE when it is a request of the two (true), else leave it to the dispatcher.
    pub(super) async fn serve(front: &Front, out: &Outbox, line: &str) -> bool {
        let Ok(req) = serde_json::from_str::<Request>(line) else {
            return false;
        };
        let (method, params) = match req.method.as_str() {
            "__test_runner_line" => (
                crate::runners_service::TEST_RUNNER_LINE,
                req.params["text"].clone(),
            ),
            "__test_runner_rest" => (crate::runners_service::TEST_RUNNER_REST, json!(null)),
            _ => return false,
        };
        let said = front
            .services
            .call(runstav::service::Service::Runners, method, params, None)
            .await;
        if let Some(id) = req.id {
            let said = said.is_ok_and(|a| a.result == json!(true));
            super::hook_answer(out, &req.method, id, json!(said));
        }
        true
    }
}

/// `__test_probe {service, method, params}` (test-hooks): the call sent to that service on its link, as a call of its
/// method from this connection would be, and answered when the service answers.
#[cfg(feature = "test-hooks")]
mod probe {
    use super::Outbox;
    use crate::front::Front;
    use runstav::wire::Request;
    use std::sync::Arc;

    /// Serve LINE when it is a `__test_probe` request (true), else leave it to the dispatcher.
    pub(super) async fn serve(front: &Front, out: &Arc<Outbox>, line: &str, conn: u64) -> bool {
        let Ok(req) = serde_json::from_str::<Request>(line) else {
            return false;
        };
        if req.method != "__test_probe" {
            return false;
        }
        let service = serde_json::from_value(req.params["service"].clone());
        let (Ok(service), Some(method)) = (service, req.params["method"].as_str()) else {
            return true;
        };
        let answer = front.services.call(
            service,
            method,
            req.params["params"].clone(),
            Some(runstav::service::LinkCaller {
                class: runstav::registry::Class::User,
                sid: None,
                job: None,
                conn_id: conn,
            }),
        );
        if let Some(id) = req.id {
            let out = out.clone();
            saman::spawn("test:probe", async move {
                let result = answer.await.map(|a| a.result);
                out.push(crate::front::answer_line_off(0, None, id, result, vec![]).await);
            })
            .detach("ends with its call");
        }
        true
    }
}

/// `__test_matrix_ask {action, who, session?, plan?, facts?, locked?, recheck?}` (test-hooks): the matrix gate asked for ACTION
/// (with `recheck: N`, the answer of the card N as it is judged now, at execution, and nothing else is read)
/// by WHO in that session and plan with those facts (`locked: true`: first say that drgnx holds the lock of the
/// session, which a session with no start has not), as the hub's own callers ask it (an Ask makes and announces the card);
/// answered `{"gate": "allow"}`, `{"gate": "ask", "card": N}` or `{"gate": "never", "why": W}`.  The rows of the
/// browser cards raise their cards with it.
#[cfg(feature = "test-hooks")]
mod matrix_ask {
    use super::Outbox;
    use crate::front::Front;
    use crate::matrix_gate::{ActionCtx, Gate, who_of};
    use runstav::methods::matrix::Action;
    use runstav::wire::Request;
    use serde_json::json;

    /// Serve LINE when it is a `__test_matrix_ask` request (true), else leave it to the dispatcher.
    pub(super) async fn serve(front: &Front, out: &Outbox, line: &str) -> bool {
        let Ok(req) = serde_json::from_str::<Request>(line) else {
            return false;
        };
        if req.method != "__test_matrix_ask" {
            return false;
        }
        let p = &req.params;
        let text = |k: &str| p[k].as_str().map(str::to_owned);
        if p["locked"].as_bool() == Some(true)
            && let Some(sid) = text("session")
        {
            front.core.matrix.set_cap(&sid, false);
        }
        let answer = |gate: Gate| match gate {
            Gate::Allow => json!({"gate": "allow"}),
            Gate::Ask(card) => json!({"gate": "ask", "card": card}),
            Gate::Never(why) => json!({"gate": "never", "why": why}),
        };
        let result = match p["action"].as_str().and_then(Action::from_id) {
            _ if p["recheck"].is_i64() => {
                let (m, card) = (
                    front.core.matrix.clone(),
                    p["recheck"].as_i64().unwrap_or(0),
                );
                let at = crate::matrix_gate::now_secs();
                match front
                    .writer
                    .db
                    .read(move |c| Ok(m.recheck(c, card, at)))
                    .await
                {
                    Ok(gate) => answer(gate),
                    Err(e) => json!({"gate": "never", "why": e.to_string()}),
                }
            }
            None => json!({"gate": "never", "why": "no such action"}),
            Some(a) => {
                let ctx = ActionCtx {
                    session: text("session"),
                    plan: text("plan"),
                    facts: serde_json::from_value(p["facts"].clone()).unwrap_or_default(),
                    ..ActionCtx::default()
                };
                let who = who_of(&p["who"]);
                let gate = front
                    .core
                    .matrix
                    .decide(&front.settings, &front.writer, who, a, ctx)
                    .await;
                answer(gate)
            }
        };
        if let Some(id) = req.id {
            super::hook_answer(out, &req.method, id, result);
        }
        true
    }
}

/// `__test_browser_endpoint {socket}` (test-hooks): a CDP broker on SOCKET with no browser behind it
/// (`browser::broker::test_endpoint`), answered with its secret (`{"secret": HEX}`, or `{"error": TEXT}`).
#[cfg(feature = "test-hooks")]
mod browser_endpoint {
    use super::Outbox;
    use runstav::wire::Request;
    use serde_json::json;

    /// Serve LINE when it is a `__test_browser_endpoint` request (true), else leave it to the dispatcher.
    pub(super) async fn serve(out: &Outbox, line: &str) -> bool {
        let Ok(req) = serde_json::from_str::<Request>(line) else {
            return false;
        };
        if req.method != "__test_browser_endpoint" {
            return false;
        }
        let socket = std::path::PathBuf::from(req.params["socket"].as_str().unwrap_or(""));
        let result = match crate::clock::blocking(move |b| {
            crate::browser::broker::test_endpoint(b, &socket).map_err(|e| e.message().to_string())
        })
        .await
        {
            Ok(Ok(secret)) => json!({"secret": secret}),
            Ok(Err(message)) => json!({"error": message}),
            Err(e) => json!({"error": e.to_string()}),
        };
        if let Some(id) = req.id {
            super::hook_answer(out, &req.method, id, result);
        }
        true
    }
}

/// `__test_real_wait {ms?}` (test-hooks): a task `test:real-wait` inside a real wait (a blocking thread) for MS of real
/// time, or one that never ends without MS; answered true at once.  A barrier waits for the first, and the second holds
/// it until the asker's own deadline ([`crate::clock::settle_barrier`]).
#[cfg(feature = "test-hooks")]
mod real_wait {
    use super::Outbox;
    use crate::clock;
    use runstav::wire::Request;
    use serde_json::json;
    use std::time::Duration;

    /// Serve LINE when it is a `__test_real_wait` request (true), else leave it to the dispatcher.
    pub(super) fn serve(out: &Outbox, line: &str) -> bool {
        let Ok(req) = serde_json::from_str::<Request>(line) else {
            return false;
        };
        if req.method != "__test_real_wait" {
            return false;
        }
        let ms = req.params["ms"].as_u64();
        clock::spawn("test:real-wait", async move {
            match ms {
                Some(ms) => {
                    annall::done(
                        clock::blocking(move |_b| {
                            stund::real::sleep_blocking(Duration::from_millis(ms))
                        })
                        .await,
                        "clock::blocking",
                    );
                }
                None => clock::real(std::future::pending::<()>()).await,
            }
        });
        if let Some(id) = req.id {
            super::hook_answer(out, &req.method, id, json!(true));
        }
        true
    }
}

/// `__test_block_workers {ms}` (test-hooks): both of the runtime's workers held in sync work (a blocking sleep) for MS of
/// real time, from 100 ms after the answer (`true`) is written: the hub's main socket stops answering, and its control
/// socket must not. With `"until_dump": true` the hold ends when a dump the user asked for is written (MS is then the
/// guard against a dump that never comes).
#[cfg(feature = "test-hooks")]
mod block_workers {
    use super::Outbox;
    use runstav::wire::Request;
    use serde_json::json;
    use std::time::Duration;

    /// The workers the hub's runtime has.
    const WORKERS: usize = 2;

    /// Serve LINE when it is a `__test_block_workers` request (true), else leave it to the dispatcher.
    pub(super) fn serve(out: &Outbox, line: &str) -> bool {
        let Ok(req) = serde_json::from_str::<Request>(line) else {
            return false;
        };
        if req.method != "__test_block_workers" {
            return false;
        }
        let ms = req.params["ms"].as_u64().unwrap_or(1000);
        // `until_dump`: the hold lasts until a dump file is written (MS is then only the guard against a dump that never
        // comes), so a test reads the stall and its dump in the same stall, whatever the machine's speed
        let seen = req.params["until_dump"]
            .as_bool()
            .unwrap_or(false)
            .then(vaka::stacks::dumps_written);
        for _ in 0..WORKERS {
            // a named task: the stall check and the dump name the task that holds the worker
            eykt::stall::spawn("test:block", async move {
                // the answer first, then the block
                stund::real::sleep(Duration::from_millis(100)).await;
                match seen {
                    Some(seen) => {
                        vaka::stacks::hold_until_dump(seen, Duration::from_millis(ms));
                    }
                    None => stund::real::sleep_blocking(Duration::from_millis(ms)),
                }
            });
        }
        if let Some(id) = req.id {
            super::hook_answer(out, &req.method, id, json!(true));
        }
        true
    }
}

/// `__test_nofile {spare}` (test-hooks): the soft limit of open files lowered to what the hub has open now plus SPARE;
/// answered with the new limit. `{exhaust: true}`: every descriptor left is opened and kept, so no `accept` can succeed.
#[cfg(feature = "test-hooks")]
mod nofile {
    use super::Outbox;
    use runstav::wire::Request;
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
    use serde_json::json;

    /// Serve LINE when it is a `__test_nofile` request (true), else leave it to the dispatcher.
    pub(super) async fn serve(out: &Outbox, line: &str) -> bool {
        let Ok(req) = serde_json::from_str::<Request>(line) else {
            return false;
        };
        if req.method != "__test_nofile" {
            return false;
        }
        let params = req.params.clone();
        let result = crate::clock::blocking(move |b| limit(b, &params))
            .await
            .unwrap_or_else(|e| json!({"error": e.to_string()}));
        if let Some(id) = req.id {
            super::hook_answer(out, &req.method, id, result);
        }
        true
    }

    /// The limit lowered, or every descriptor taken, as PARAMS say (on a blocking thread: the files are process-wide).
    fn limit(b: &saman::Blocking, params: &serde_json::Value) -> serde_json::Value {
        if params["exhaust"].as_bool() == Some(true) {
            // every descriptor the limit allows is opened and kept: the hub has none left for a new client
            let mut taken = 0u64;
            while let Ok(f) = eitri::fs::open(b, "/dev/null") {
                std::mem::forget(f);
                taken += 1;
            }
            json!({"exhausted": taken})
        } else {
            let spare = params["spare"].as_u64().unwrap_or(8);
            let open = eitri::fs::read_dir(b, crate::platform::OWN_DESCRIPTORS)
                .map_or(0, |d| d.count()) as u64;
            let now = getrlimit(Resource::Nofile);
            let limit = open + spare;
            match setrlimit(
                Resource::Nofile,
                Rlimit {
                    current: Some(limit),
                    maximum: now.maximum,
                },
            ) {
                Ok(()) => json!({"limit": limit}),
                Err(e) => json!({"error": e.to_string()}),
            }
        }
    }
}

/// `__test_group` (test-hooks): `sleep 600` started as a process group of its own through `draugr` (so the hub's forced
/// end finds it in the registry), answered with its pid; the child is waited for by a task, as a job's is.
#[cfg(feature = "test-hooks")]
mod test_group {
    use super::Outbox;
    use runstav::wire::Request;
    use serde_json::json;

    /// Serve LINE when it is a `__test_group` request (true), else leave it to the dispatcher.
    pub(super) async fn serve(out: &Outbox, line: &str) -> bool {
        let Ok(req) = serde_json::from_str::<Request>(line) else {
            return false;
        };
        if req.method != "__test_group" {
            return false;
        }
        let spec = draugr::Spec {
            program: "sleep".into(),
            args: vec!["600".into()],
            env: stig::var_os("PATH")
                .map(|p| vec![("PATH".into(), p)])
                .unwrap_or_default(),
            cwd: None,
            stdin_null: true,
            pass_fds: vec![],
            new_session: false,
        };
        let result = match draugr::spawn(spec).await {
            Ok(mut child) => {
                let pid = child.id();
                crate::clock::spawn_untracked(module_path!(), async move {
                    annall::done(child.wait().await, "test group");
                });
                json!({"pid": pid})
            }
            Err(e) => json!({"error": e.to_string()}),
        };
        if let Some(id) = req.id {
            super::hook_answer(out, &req.method, id, result);
        }
        true
    }
}

/// `__test_flood {lines, size}` (test-hooks): LINES `flood` events of SIZE bytes of data, one per millisecond, on
/// this connection; answered with how many were queued before the connection was dropped.
#[cfg(feature = "test-hooks")]
mod flood {
    use super::Outbox;
    use runstav::line::MAX_HUB_LINE;
    use runstav::wire::Request;
    use serde_json::{Value, json};
    use std::time::Duration;

    /// Serve LINE when it is a `__test_flood` request (true), else leave it to the dispatcher.
    pub(super) async fn serve(out: &Outbox, line: &str) -> bool {
        let Ok(req) = serde_json::from_str::<Request>(line) else {
            return false;
        };
        if req.method == "__test_big_answer" {
            // an answer of `bytes` bytes of text, through the hub's own guard: the line the hub would send
            if let Some(id) = req.id {
                let bytes = req.params["bytes"].as_u64().unwrap_or(0) as usize;
                let text = Value::String("x".repeat(bytes));
                out.push(
                    crate::front::answer_line_off(
                        0,
                        Some("__test_big_answer"),
                        id,
                        Ok(text),
                        vec![],
                    )
                    .await,
                );
            }
            return true;
        }
        if req.method != "__test_flood" {
            return false;
        }
        let lines = req.params["lines"].as_u64().unwrap_or(0);
        let size = req.params["size"]
            .as_u64()
            .unwrap_or(0)
            .min((MAX_HUB_LINE as u64) - 64);
        let Some(event) = kall::event_line("flood", Value::String("x".repeat(size as usize)))
        else {
            return true;
        };
        let mut queued = 0u64;
        // the flood's pace, set by the test that asks for it
        let mut pace = stund::Schedule::every("the flood's pace", Duration::from_millis(1));
        while queued < lines && out.push(event.clone()) {
            queued += 1;
            pace.next().await;
        }
        if let Some(id) = req.id {
            out.push(crate::front::answer_line(
                0,
                Some("__test_flood"),
                id,
                Ok(json!({"queued": queued})),
                vec![],
            ));
        }
        true
    }
}

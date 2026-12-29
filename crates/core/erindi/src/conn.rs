//! One connection: the socket with its read and write buffers, and the dial with the proof. The client path is the one
//! the hub's own blocking client takes (`ratatoskr::client`), checked the same way: the socket's folder is trusted before
//! anything is read or connected, the cap is read through that folder, and the editor sends nothing but its `hello` until
//! the hub has proved that it holds the cap.

use crate::state::DialFailure;
use runstav::methods::hub::HelloReply;
use runstav::paths;
use runstav::proof::{self, Cap};
use runstav::registry::{Class, PROTO, PROTO_MIN};
use serde_json::{Value, json};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::net::UnixStream;

/// The longest line taken (a line over it is a hub that never ends one: the connection is dropped).
const MAX_LINE: usize = 16 << 20;

/// A connected socket and what has been read from it and not parsed, and what is to be written and not sent yet. The
/// socket is never waited on while writing: [`Wire::try_flush`] sends what the kernel takes and keeps the rest.
pub(crate) struct Wire {
    stream: UnixStream,
    read: Vec<u8>,
    out: Vec<u8>,
}

impl Wire {
    fn new(stream: UnixStream) -> Wire {
        Wire {
            stream,
            read: Vec::new(),
            out: Vec::new(),
        }
    }

    /// V as one line, to send.
    pub(crate) fn queue(&mut self, v: &Value) {
        match serde_json::to_vec(v) {
            Ok(mut line) => {
                self.out.append(&mut line);
                self.out.push(b'\n');
            }
            Err(e) => tracing::warn!("a request could not be encoded: {e}"),
        }
    }

    /// Whether there is something to send.
    pub(crate) fn has_out(&self) -> bool {
        !self.out.is_empty()
    }

    /// Ready when the socket takes more.
    pub(crate) async fn writable(&self) -> io::Result<()> {
        self.stream.writable().await
    }

    /// Ready when there is something to read (or the hub closed).
    pub(crate) async fn readable(&self) -> io::Result<()> {
        self.stream.readable().await
    }

    /// Sends what the socket takes now.
    pub(crate) fn try_flush(&mut self) -> io::Result<()> {
        match self.stream.try_write(&self.out) {
            Ok(n) => {
                self.out.drain(..n);
                Ok(())
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Reads what the socket has into the buffer; true at the end of the stream.
    pub(crate) fn try_fill(&mut self) -> io::Result<bool> {
        let mut chunk = [0u8; 16 << 10];
        loop {
            match self.stream.try_read(&mut chunk) {
                Ok(0) => return Ok(true),
                Ok(n) => {
                    self.read.extend_from_slice(&chunk[..n]);
                    if self.read.len() > MAX_LINE && !self.read.contains(&b'\n') {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "a line over 16 MiB",
                        ));
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                Err(e) => return Err(e),
            }
        }
    }

    /// The next whole message in the buffer. A line that is not JSON is skipped (one bad message keeps the rest).
    pub(crate) fn next(&mut self) -> Option<Value> {
        loop {
            let end = self.read.iter().position(|b| *b == b'\n')?;
            let line: Vec<u8> = self.read.drain(..=end).collect();
            if let Some(v) = parse(&line[..end]) {
                return Some(v);
            }
        }
    }

    /// At the end of the stream: a last message with no newline after it, if it is one.
    pub(crate) fn last(&mut self) -> Option<Value> {
        let rest = std::mem::take(&mut self.read);
        parse(&rest)
    }
}

fn parse(line: &[u8]) -> Option<Value> {
    if line.iter().all(u8::is_ascii_whitespace) {
        return None;
    }
    match serde_json::from_slice::<Value>(line) {
        Ok(v) => Some(v),
        Err(e) => {
            tracing::warn!("a message from the hub is not JSON ({e}): skipped");
            None
        }
    }
}

/// A dial's answer: the connection and what the hub said in its hello.
pub(crate) struct Proven {
    pub wire: Wire,
    pub hello: HelloReply,
}

fn io_failure(e: &io::Error) -> DialFailure {
    match e.kind() {
        io::ErrorKind::NotFound => DialFailure::NoSocket,
        _ => DialFailure::Refused,
    }
}

fn name_of(p: &Path) -> &Path {
    Path::new(p.file_name().unwrap_or_default())
}

/// The cap beside SOCKET, read through the socket's folder once that folder is trusted (a real folder of this user's with
/// no access for others) and the socket is this user's. Blocking: the caller runs it off the executor's threads.
pub(crate) fn read_cap(b: &saman::Blocking, socket: &Path) -> Result<Cap, DialFailure> {
    let dir = paths::trusted_dir(b, socket.parent().unwrap_or(Path::new("/")))
        .map_err(|e| io_failure(&e))?;
    paths::owned_in_trusted(b, &dir, name_of(socket)).map_err(|e| io_failure(&e))?;
    let cap_file: PathBuf = paths::cap_path(socket);
    let file = paths::open_in_trusted(b, &dir, name_of(&cap_file)).map_err(|e| io_failure(&e))?;
    Cap::read_from(file, &cap_file).map_err(|e| io_failure(&e))
}

/// Connects to SOCKET (not waiting past WITHIN) and returns the socket, before any byte is sent.
pub(crate) async fn connect(socket: &Path, within: Duration) -> Result<UnixStream, DialFailure> {
    match stund::timeout(within, UnixStream::connect(socket)).await {
        Err(_) => Err(DialFailure::Stuck),
        Ok(Ok(s)) => Ok(s),
        Ok(Err(e)) => Err(match e.kind() {
            io::ErrorKind::NotFound => DialFailure::NoSocket,
            _ => DialFailure::Refused,
        }),
    }
}

/// The next message on WIRE (waiting for it), or the failure that ended the wait.
async fn message(wire: &mut Wire) -> Result<Value, DialFailure> {
    loop {
        if let Some(v) = wire.next() {
            return Ok(v);
        }
        wire.readable().await.map_err(|_| DialFailure::Eof)?;
        match wire.try_fill() {
            Ok(false) => {}
            Ok(true) => return wire.last().ok_or(DialFailure::Eof),
            Err(_) => return Err(DialFailure::Eof),
        }
    }
}

/// Sends everything queued, waiting while the socket is full.
async fn flush(wire: &mut Wire) -> Result<(), DialFailure> {
    while wire.has_out() {
        wire.writable().await.map_err(|_| DialFailure::Eof)?;
        wire.try_flush().map_err(|_| DialFailure::Eof)?;
    }
    Ok(())
}

/// The handshake on STREAM: the hub's challenge, the editor's hello with its proof, the hub's proof back. Nothing else is
/// sent. A hub that does not prove that it holds CAP is [`DialFailure::ProofMismatch`], and the connection ends there.
/// All of it within STUCK of time ([`DialFailure::Stuck`] past it).
pub(crate) async fn handshake(
    stream: UnixStream,
    cap: &Cap,
    stuck: Duration,
    session: Option<&str>,
) -> Result<Proven, DialFailure> {
    let mut wire = Wire::new(stream);
    match stund::timeout(stuck, exchange(&mut wire, cap, session)).await {
        Err(_) => Err(DialFailure::Stuck),
        Ok(Err(f)) => Err(f),
        Ok(Ok(hello)) => Ok(Proven { wire, hello }),
    }
}

async fn exchange(
    wire: &mut Wire,
    cap: &Cap,
    session: Option<&str>,
) -> Result<HelloReply, DialFailure> {
    // the challenge is the first line
    let hub_nonce = loop {
        let v = message(wire).await?;
        if v["event"] == "challenge" {
            break v["data"]["nonce"]
                .as_str()
                .ok_or(DialFailure::ProofMismatch)?
                .to_owned();
        }
    };
    let mine = proof::nonce().map_err(|_| DialFailure::Refused)?;
    let mut params = json!({
        "proto": PROTO,
        "nonce": mine,
        "proof": proof::client_proof(cap, &hub_nonce, &mine),
        "client": "editor",
    });
    if let Some(session) = session {
        params["session"] = json!(session);
    }
    wire.queue(&json!({"id": 0, "method": "hello", "params": params}));
    flush(wire).await?;
    let reply = loop {
        let v = message(wire).await?;
        if v["id"] == 0 {
            if v.get("error").is_some() {
                return Err(DialFailure::Refused);
            }
            break v["result"].clone();
        }
    };
    let theirs = reply["proof"].as_str().unwrap_or_default();
    if !proof::verify(&proof::hub_proof(cap, &mine, &hub_nonce), theirs) {
        return Err(DialFailure::ProofMismatch);
    }
    let hello: HelloReply = serde_json::from_value(reply).map_err(|_| DialFailure::Refused)?;
    if hello.class != Some(Class::User) {
        return Err(DialFailure::Refused);
    }
    let hub = u32::try_from(hello.proto).unwrap_or(u32::MAX);
    if hub < PROTO_MIN {
        return Err(DialFailure::ProtocolTooOld {
            hub,
            ours: PROTO_MIN,
        });
    }
    Ok(hello)
}

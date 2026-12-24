//! A stub hub for tests (feature `test-hooks`): the hub's side of the wire as `ratatoskr::client`'s own tests have it. A
//! challenge line, a `hello` whose client proof it checks and whose own proof it gives (or a wrong one), and answers by
//! method name. What it receives apart from `hello` goes to [`Stub::next`], in order. The editor's tests use it for what
//! the wire carries; what the real hub answers is the real-hub rows' (`app/tests/real_hub.rs`).

use runstav::proof;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::sync::{mpsc, watch};

/// What a test tells the stub's current connection.
enum Ctl {
    /// One whole line, sent as it is.
    Push(String),
    /// Close the connection.
    Drop,
    /// These bytes, then close (no newline of its own).
    Raw(Vec<u8>),
}

/// The answers a test fixed for a method: the result sent back. A method with none echoes its name.
type Canned = Arc<Mutex<BTreeMap<String, Value>>>;

pub struct Stub {
    _dir: Option<tempfile::TempDir>,
    socket: PathBuf,
    seen: mpsc::UnboundedReceiver<Value>,
    ctl: mpsc::UnboundedSender<Ctl>,
    conns: Arc<AtomicUsize>,
    /// The `hello`s answered so far: the event a test waits on ([`Stub::hello_answered`]).
    hellos: Arc<watch::Sender<usize>>,
    canned: Canned,
    _task: saman::Task<()>,
}

impl Stub {
    /// A stub hub on a private temp folder, serving from the runtime the caller is on; with BAD_PROOF its `hello` answer
    /// carries a proof of another cap.
    pub async fn start(bad_proof: bool) -> Stub {
        let dir = tempfile::tempdir().expect("a temp folder");
        let mut stub =
            Stub::start_at(&dir.path().join("drgnx").join("hub-x.sock"), bad_proof).await;
        stub._dir = Some(dir);
        stub
    }

    /// A stub hub at SOCKET (its folder made private), with its cap file beside it: for a test that runs the editor's own
    /// binary, which finds the hub by the rule of its environment. Serves from the runtime the caller is on; the folder
    /// and the cap file are written on the `FS` class.
    pub async fn start_at(socket: &std::path::Path, bad_proof: bool) -> Stub {
        let socket = socket.to_path_buf();
        let cap = "ab".repeat(32);
        let (at, text) = (socket.clone(), cap.clone());
        saman::blocking::FS
            .run("stub:cap", move |b| {
                let hub_dir = at.parent().expect("a socket in a folder");
                eitri::fs::create_dir_all(b, hub_dir).expect("the hub folder");
                eitri::fs::set_permissions(b, hub_dir, std::fs::Permissions::from_mode(0o700))
                    .expect("the hub folder is private");
                eitri::fs::write(b, at.with_extension("cap"), &text).expect("the cap file");
            })
            .await
            .expect("the stub's folder and cap file");
        let listener = UnixListener::bind(&socket).expect("the stub's socket");
        let (seen_tx, seen) = mpsc::unbounded_channel();
        let (ctl, ctl_rx) = mpsc::unbounded_channel();
        let conns = Arc::new(AtomicUsize::new(0));
        let hellos = Arc::new(watch::channel(0).0);
        let canned = Canned::default();
        let task = saman::spawn(
            "stub:hub",
            serve(
                listener,
                Serve {
                    cap,
                    bad_proof,
                    seen: seen_tx,
                    conns: conns.clone(),
                    hellos: hellos.clone(),
                    canned: canned.clone(),
                },
                ctl_rx,
            ),
        );
        Stub {
            _dir: None,
            socket,
            seen,
            ctl,
            conns,
            hellos,
            canned,
            _task: task,
        }
    }

    /// The socket to open the link at.
    pub fn socket(&self) -> PathBuf {
        self.socket.clone()
    }

    /// How many connections the stub took.
    pub fn connections(&self) -> usize {
        self.conns.load(Ordering::SeqCst)
    }

    /// Returns once the stub has answered N `hello`s (at once when it has): the link of a client is ready then. An event,
    /// not a poll: the answer's write sets it.
    pub async fn hello_answered(&self, n: usize) {
        let mut seen = self.hellos.subscribe();
        // the sender lives as long as the stub, so the wait only ends with the count
        seen.wait_for(|c| *c >= n).await.expect("the stub ended");
    }

    /// The next request the stub received (waiting for it).
    pub async fn next(&mut self) -> Value {
        self.seen.recv().await.expect("the stub ended")
    }

    /// The next request if one is here now.
    pub fn try_next(&mut self) -> Option<Value> {
        self.seen.try_recv().ok()
    }

    /// From now on METHOD is answered with RESULT.
    pub fn answer(&self, method: &str, result: Value) {
        saman::lock(&self.canned).insert(method.to_owned(), result);
    }

    /// V as one line to the current connection.
    pub fn push(&self, v: &Value) {
        saman::delivered(self.ctl.send(Ctl::Push(v.to_string())), "stub: push");
    }

    /// Closes the current connection.
    pub fn drop_connection(&self) {
        saman::delivered(self.ctl.send(Ctl::Drop), "stub: drop");
    }

    /// BYTES (no newline added) to the current connection, then closes it.
    pub fn send_and_close(&self, bytes: Vec<u8>) {
        saman::delivered(self.ctl.send(Ctl::Raw(bytes)), "stub: raw");
    }
}

struct Serve {
    cap: String,
    bad_proof: bool,
    seen: mpsc::UnboundedSender<Value>,
    conns: Arc<AtomicUsize>,
    hellos: Arc<watch::Sender<usize>>,
    canned: Canned,
}

async fn serve(listener: UnixListener, s: Serve, mut ctl: mpsc::UnboundedReceiver<Ctl>) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        s.conns.fetch_add(1, Ordering::SeqCst);
        let (r, mut w) = stream.into_split();
        let (ltx, mut lrx) = mpsc::unbounded_channel::<String>();
        let _reader = saman::spawn("stub:read", async move {
            let mut lines = BufReader::new(r).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                if ltx.send(l).is_err() {
                    break;
                }
            }
        });
        let hub_nonce = "c".repeat(32);
        let challenge = json!({"event": "challenge", "data": {"nonce": hub_nonce}});
        if w.write_all(format!("{challenge}\n").as_bytes())
            .await
            .is_err()
        {
            continue;
        }
        loop {
            tokio::select! {
                line = lrx.recv() => {
                    let Some(line) = line else { break };
                    let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
                    let Some(out) = answer(&s, &v, &hub_nonce) else { continue };
                    if let Some(noise) = out.0
                        && w.write_all(noise).await.is_err()
                    {
                        break;
                    }
                    if w.write_all(format!("{}\n", out.1).as_bytes()).await.is_err() {
                        break;
                    }
                    if v["method"] == "hello" {
                        s.hellos.send_modify(|n| *n += 1);
                    }
                }
                c = ctl.recv() => match c {
                    Some(Ctl::Push(l)) => {
                        if w.write_all(format!("{l}\n").as_bytes()).await.is_err() {
                            break;
                        }
                    }
                    Some(Ctl::Raw(b)) => {
                        saman::delivered(w.write_all(&b).await, "stub: raw bytes");
                        break;
                    }
                    Some(Ctl::Drop) => break,
                    None => return,
                },
            }
        }
    }
}

/// What the stub sends for the request V: bytes that are no JSON, ahead of the answer (for `noisy`), and the answer. None
/// for a request it never answers (`hang`).
fn answer(s: &Serve, v: &Value, hub_nonce: &str) -> Option<(Option<&'static [u8]>, Value)> {
    let id = v["id"].clone();
    let method = v["method"].as_str().unwrap_or_default();
    if method == "hello" {
        let theirs = v["params"]["nonce"].as_str().unwrap_or_default();
        let client_ok = v["params"]["proof"].as_str()
            == Some(&proof::hmac_hex(
                s.cap.as_bytes(),
                &format!("drgnx-hub client {hub_nonce} {theirs}"),
            ));
        let key = if s.bad_proof {
            "00".repeat(32)
        } else {
            s.cap.clone()
        };
        let p = proof::hmac_hex(
            key.as_bytes(),
            &format!("drgnx-hub hub {theirs} {hub_nonce}"),
        );
        let out = if client_ok {
            json!({"id": id, "result": {"proto": 1, "proto_min": 1, "class": "user", "methods": [], "proof": p}})
        } else {
            json!({"id": id, "error": {"code": "refused", "message": "bad proof"}})
        };
        return Some((None, out));
    }
    saman::delivered(s.seen.send(v.clone()), "stub: seen");
    if let Some(result) = saman::lock(&s.canned).get(method) {
        return Some((None, json!({"id": id, "result": result})));
    }
    match method {
        "hang" => None,
        "fail" => Some((
            None,
            json!({"id": id, "error": {"code": "not-found", "message": "no such thing"}}),
        )),
        // a failure whose `data` is the call's `data` param, when it has one
        "away" => {
            let mut error = json!({"code": "unavailable", "message": "the service is away"});
            if let Some(data) = v["params"].get("data") {
                error["data"] = data.clone();
            }
            Some((None, json!({"id": id, "error": error})))
        }
        "bus/heads" => Some((None, json!({"id": id, "result": {"heads": []}}))),
        "extra" => Some((None, json!({"id": id, "result": {"heads": [], "extra": 1}}))),
        "noisy" => Some((
            Some(b"this is not json\n"),
            json!({"id": id, "result": {"echo": "noisy"}}),
        )),
        _ => Some((None, json!({"id": id, "result": {"echo": method}}))),
    }
}

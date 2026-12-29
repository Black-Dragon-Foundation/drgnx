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
    /// The params of the newest `hello`, and the build commit the stub's `hello` answer names (none: no `runtime`).
    hello: Arc<Mutex<Option<Value>>>,
    commit: Arc<Mutex<Option<String>>>,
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
        let hello = Arc::new(Mutex::new(None));
        let commit = Arc::new(Mutex::new(None));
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
                    hello: hello.clone(),
                    commit: commit.clone(),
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
            hello,
            commit,
            _task: task,
        }
    }

    /// From now on the stub's `hello` answer names COMMIT as the build it serves.
    pub fn set_commit(&self, commit: &str) {
        *saman::lock(&self.commit) = Some(commit.to_owned());
    }

    /// The params of the newest `hello` the stub took (none before the first).
    pub fn hello_params(&self) -> Option<Value> {
        saman::lock(&self.hello).clone()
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

    /// The next call of the caller the stub received (waiting for it). The editor channel's own `subscribe` is not one:
    /// it is skipped here, and [`Stub::next_any`] hands it over.
    pub async fn next(&mut self) -> Value {
        loop {
            let v = self.next_any().await;
            if v["method"] != "subscribe" {
                return v;
            }
        }
    }

    /// The next request of any kind the stub received (waiting for it), the link's own `subscribe` included.
    pub async fn next_any(&mut self) -> Value {
        self.seen.recv().await.expect("the stub ended")
    }

    /// The next request of any kind if one is here now.
    pub fn try_next_any(&mut self) -> Option<Value> {
        self.seen.try_recv().ok()
    }

    /// The next call of the caller if one is here now (the link's own `subscribe` is skipped, as in [`Stub::next`]).
    pub fn try_next(&mut self) -> Option<Value> {
        loop {
            let v = self.seen.try_recv().ok()?;
            if v["method"] != "subscribe" {
                return Some(v);
            }
        }
    }

    /// From now on METHOD gets no answer of the stub's own: the caller answers each request with [`Stub::push`].
    pub fn hold(&self, method: &str) {
        saman::lock(&self.canned).insert(method.to_owned(), Value::Null);
    }

    /// From now on METHOD is answered with RESULT.
    pub fn answer(&self, method: &str, result: Value) {
        saman::lock(&self.canned).insert(method.to_owned(), result);
    }

    /// V as one line to the current connection.
    pub fn push(&self, v: &Value) {
        saman::delivered(self.ctl.send(Ctl::Push(v.to_string())), "stub: push");
    }

    /// Each of VS as one line, all in one write: they reach the link together.
    pub fn push_all(&self, vs: &[Value]) {
        let text = vs
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        saman::delivered(self.ctl.send(Ctl::Push(text)), "stub: push");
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
    hello: Arc<Mutex<Option<Value>>>,
    commit: Arc<Mutex<Option<String>>>,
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
        *saman::lock(&s.hello) = Some(v["params"].clone());
        let out = if client_ok {
            let mut result =
                json!({"proto": 1, "proto_min": 1, "class": "user", "methods": [], "proof": p});
            if let Some(commit) = saman::lock(&s.commit).as_deref() {
                result["runtime"] = json!({"version": "0.0.0", "commit": commit});
            }
            json!({"id": id, "result": result})
        } else {
            json!({"id": id, "error": {"code": "refused", "message": "bad proof"}})
        };
        return Some((None, out));
    }
    saman::delivered(s.seen.send(v.clone()), "stub: seen");
    if let Some(result) = saman::lock(&s.canned).get(method) {
        // a held method (`Stub::hold`)
        return (!result.is_null()).then(|| (None, json!({"id": id, "result": result})));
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
        "subscribe" => Some((None, json!({"id": id, "result": true}))),
        "bus/heads" => Some((None, json!({"id": id, "result": {"heads": []}}))),
        // the editor asks for it by itself, as soon as it has a project
        "agents/rows" => Some((
            None,
            json!({"id": id, "result": {"instance": "", "version": 0, "rows": [], "others": []}}),
        )),
        "extra" => Some((None, json!({"id": id, "result": {"heads": [], "extra": 1}}))),
        "noisy" => Some((
            Some(b"this is not json\n"),
            json!({"id": id, "result": {"echo": "noisy"}}),
        )),
        _ => Some((None, json!({"id": id, "result": {"echo": method}}))),
    }
}

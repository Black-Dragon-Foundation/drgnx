//! ratatoskr-mock: stand-ins for the network, for the conformance rows (docs/develop/runtime.md).  Std only, threads.
//!
//! - `llm --script FILE [--log FILE] [--tls CA_FILE] [--parent PID]` prints `MOCK-LLM-PORT N` and serves a scripted
//!   provider on 127.0.0.1.  With `--tls` it makes a certificate authority and a leaf for `localhost` and 127.0.0.1
//!   at start, writes the CA's certificate (PEM, no key) to CA_FILE, prints `MOCK-LLM-CA CA_FILE` before the port
//!   line and serves TLS; the keys stay in memory.  Else plain.  The
//!   script is a JSON array of answers `{path, match?, status, delay_ms, body, headers, once, chunks, content_type,
//!   no_end}`; the first whose `path` is a prefix of the request path and whose `match` occurs in the body answers,
//!   else 404 `{}`.  `once` answers once and goes; `status` 0 never answers; `chunks` `[[delay_ms, text]…]` streams
//!   (the head at once, no length, each text after its delay, then the close; with `no_end` the connection is dropped
//!   instead).  The log is JSONL: `{"request": {method, path, headers (lower-case names), body}}` per request, then
//!   `{"closed": true}` when the client hangs up before it was answered to the end; with `--print-closed` it also
//!   prints `MOCK-LLM-CLOSED` then.
//! - `llm --replay DIR [--speed N] [--misses FILE] [--parent PID]` prints `MOCK-LLM-PORT N` and answers `/p/ID/REST`
//!   from a recording's `llm.jsonl` (docs/develop/recordings.md): the request's match key picks the first unused
//!   exchange with that key, answered with its status, stored headers and chunks (chunked, each after its recorded gap
//!   times N, default 0), ended as live ended (`dropped` and a run that died drop the connection; `client-left` waits
//!   for the client to go).  No such exchange: 500 `x-drgnx-replay: miss`, a `replay_miss` error naming the nearest
//!   exchange's first differing path, and a line in FILE.
//! - `proxy [--log FILE]` prints `MOCK-PROXY-PORT N`; `CONNECT host:port` is logged (`{"connect": "host:port"}`) and
//!   tunnelled, anything else gets 405 (logged as `{"refused": "METHOD TARGET"}`).
//!
//! - `acp --as claude|codex|kimi|dsh|agy [--script FILE] [--log FILE] [--llm URL] [--panel FEATURES]` is a scripted ACP agent on
//!   stdio (src/mock_acp/mod.rs); with `--panel` it speaks drgnx's `_drgnx/panel` extension, as an adapter fork does.
//! - `cloud --listen ADDR --podman-remote SOCK|none --prefix P --run R [--hub ID] …` is an EC2 and GCE subset with
//!   failure knobs and a virtual clock (src/mock_cloud/mod.rs; docs/develop/testing.md, "The cloud mock").
//! - `hf --dir DIR [--log FILE] [--cut FILE BYTES] [--bad FILE] [--location URL] [--no-range]` is the model host: it prints
//!   `MOCK-HF-PORT N` and `MOCK-HF-CDN-PORT M`. `/…/resolve/REV/FILE` on N answers 302 to `FILE?sig=1` on M (or to URL, always,
//!   with `--location`), and M serves the files of DIR and honours `Range: bytes=START-` (unless `--no-range`). The first
//!   response for FILE stops after BYTES with `--cut`; a last byte is flipped with `--bad`. The log is JSONL: `{server, path,
//!   range, credentials}`.
//! - `http-serve PORT TEXT` prints `MOCK-HTTP-PORT N` and serves on 127.0.0.1:PORT (0: any free port) a page whose
//!   title and text are TEXT, for every path but `/download`, which is TEXT as an attachment (`TEXT.txt`): an agent's
//!   dev server, a site on the host.
//! - `cdp-drive URL…` is an outside agent's browser tool: it runs Playwright MCP (`node` and the test image's
//!   `/opt/pw-mcp`) over stdio with this process's environment, so it reaches the browser the session's
//!   `PLAYWRIGHT_MCP_CDP_ENDPOINT` names, and for each URL calls `browser_navigate` and `browser_snapshot` and prints
//!   `TITLE <the page's title>`, or `ERROR <url>: <why>` (exit 1 when any failed).
//!
//! - `embed [--dims N] [--model-file FILE] [--log FILE] [--parent PID]` prints `MOCK-EMBED-PORT N` and serves, on 127.0.0.1 only, TEI's `POST
//!   /embed {"inputs"}` (a list of vectors) and Ollama's `POST /api/embed {"model", "input"}` (`{"model", "embeddings",
//!   "prompt_eval_count"}`, the words of the inputs) and llama.cpp's `POST /v1/embeddings {"input"}`. A vector is made from its text's bytes, so equal texts give equal
//!   vectors. The log is JSONL like `llm`'s. It also answers what a fingerprint needs: TEI's `GET /info`, Ollama's
//!   `POST /api/show` and `GET /api/tags`, about the model in FILE (`MODEL [DIMS [EMBED_DIMS]]`, read at every request, so
//!   a test swaps the model under one URL; EMBED_DIMS is what every text but the hub's probe text gets, for a server that
//!   lies about its dimensions).
//!
//! - `embed --as llama-server [--log FILE] [--dims N] [--perturb] [--crash-once FILE] [--crash-on WORD] LLAMA-SERVER-ARGS...` is llama.cpp's
//!   `llama-server` as the hub's local engine starts it (a wrapper script execs it under that name): it takes `--port P`
//!   (0: a free one) and `-c N` from llama-server's own arguments, ignores the rest, logs `{"start": ARGS}`, prints
//!   llama-server's line `main: server is listening on http://127.0.0.1:PORT - starting the main loop` on stderr, and
//!   answers `GET /health`, `GET /props`, `POST /tokenize` (one token per byte; logged `{"tokenize": N}`) and `POST
//!   /v1/embeddings` (logged `{"embed": INPUTS}`; vectors as `embed` makes them). `--selfcheck FILE` (`{"text", "vector"}`,
//!   the reference of the hub's engine self-check) answers that text with that vector, so the hub takes the stand-in for
//!   a real engine. `--perturb` gives other vectors (a GGUF
//!   whose vectors are off); `--crash-once FILE` exits inside the first embeddings request when FILE does not exist
//!   yet, and makes it. `--list-devices` (with `--devices FILE`) prints `Available devices:` and FILE's lines, as llama.cpp
//!   does, logs `{"list": true}` and ends: no server starts. An embeddings request is logged `{"arrive": INPUTS}` when it
//!   comes. `--serial` answers them one at a time in the order they came, as one busy GPU does; with `--hold-dir DIR`,
//!   the Nth request whose inputs all start with `slow` waits, in its turn, until `DIR/go-N` exists (a long batch the
//!   test ends when it chooses). `--start-hold FILE` logs the start, then prints the listening line only once FILE
//!   exists (a model that loads slowly: a start the test can cut).
//!
//! - `dbus-proxy [--log FILE] --fd=N ADDRESS PATH RULES...` is `xdg-dbus-proxy` as the hub's keychain bus starts it
//!   (`einherjar::net::SecretsBus`): it binds PATH, logs `{"args": [...]}` (all but `--log FILE`), writes one byte to
//!   descriptor N when ready, and ends with exit 0 when the read end of that pipe closes, as the real proxy does. It
//!   serves no connection.
//!
//! `llm` and `embed` end when `--parent` is gone.

#[path = "../mock_acp/mod.rs"]
mod mock_acp;
#[path = "../mock_cloud/mod.rs"]
mod mock_cloud;
#[path = "../wait.rs"]
mod wait;

use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use serde_json::{Value, json};
use std::fs::File;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub(crate) fn die(why: &str) -> ! {
    annall::err_line(&format!("ratatoskr-mock: {why}"));
    std::process::exit(1)
}

/// Run F on a thread of its own that nobody joins: it ends with its connection, or with the process. F gets that
/// thread's own blocking token (a token is never sent to another thread).
pub(crate) fn go(f: impl FnOnce(&saman::Blocking) + Send + 'static) {
    saman::spawn_thread("ratatoskr-mock", f)
        .unwrap_or_else(|e| die(&format!("cannot start a thread: {e}")));
}

fn main() {
    saman::entry(|b| {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("llm") => llm(b, &args[1..]),
        Some("proxy") => proxy(b, &args[1..]),
        Some("acp") => mock_acp::run(b, &args[1..]),
        Some("cloud") => mock_cloud::run(b, &args[1..]),
        Some("hf") => hf(b, &args[1..]),
        Some("embed") => embed(b, &args[1..]),
        Some("http-serve") => http_serve(&args[1..]),
        Some("cdp-drive") => cdp_drive(b, &args[1..]),
        Some("dbus-proxy") => dbus_proxy(b, &args[1..]),
        _ => die(
            "usage: ratatoskr-mock embed [--dims N] [--log FILE] [--parent PID] | embed --as llama-server [--log FILE] [--dims N] [--perturb] [--selfcheck FILE] [--crash-once FILE] ARGS... | llm --script FILE [--log FILE] [--tls CA_FILE] [--parent PID] | llm --replay DIR [--speed N] [--misses FILE] [--parent PID] | proxy [--log FILE] | acp --as claude|codex|kimi|dsh|agy [--script FILE] [--log FILE] [--llm URL] | cloud --listen ADDR --podman-remote SOCK|none --prefix P --run R [--hub ID] [--image IMG] [--network NET] [--podman PATH] [--log FILE] [--parent PID] | hf --dir DIR [--log FILE] [--cut FILE BYTES] [--bad FILE] [--location URL] [--no-range] | http-serve PORT TEXT | cdp-drive URL...",
        ),
    }
}).unwrap_or_else(|e| panic!("{e}"));
}

/// The value after `flag` (n of them), or none when the flag is absent.
fn flag<'a>(args: &'a [String], name: &str, n: usize) -> Option<&'a [String]> {
    let i = args.iter().position(|a| a == name)?;
    args.get(i + 1..i + 1 + n)
        .or_else(|| die(&format!("{name} needs {n} value(s)")))
}

/// The log at PATH, opened for appending (made when absent); the path may be relative to the working directory.
pub(crate) fn append_to(b: &saman::Blocking, path: &str) -> std::io::Result<File> {
    let abs = std::path::absolute(path)?;
    eitri::open_append(b, &abs, Some(0o644)).map_err(|e| std::io::Error::other(e.to_string()))
}

fn open_log(b: &saman::Blocking, args: &[String]) -> Option<Mutex<File>> {
    flag(args, "--log", 1).map(|p| {
        Mutex::new(
            append_to(b, &p[0])
                .unwrap_or_else(|e| die(&format!("cannot open the log {}: {e}", p[0]))),
        )
    })
}

fn log_line(log: &Option<Mutex<File>>, v: &Value) {
    if let Some(f) = log {
        let mut f = saman::lock(f);
        annall::done(f.write_all(format!("{v}\n").as_bytes()), "a log line");
    }
}

fn announce(what: &str, listener: &TcpListener) {
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    annall::out_line(&format!("{what} {port}"));
}

/// Whether FILE is there, waiting up to BOUND (none: for ever) for it: the events of its folder end the wait, never a
/// look on a clock.
fn present_within(b: &saman::Blocking, file: &std::path::Path, bound: Option<Duration>) -> bool {
    let Some(dir) = file.parent() else {
        die("a hold file has no folder");
    };
    // the watch is made before the first look, so a file made in between is never missed
    let folder = wait::Folder::of(&[dir.to_path_buf()]).unwrap_or_else(|e| die(&e));
    let begun = stund::Instant::now();
    loop {
        if eitri::fs::present(b, file) {
            return true;
        }
        let left = match bound {
            Some(d) => match d.checked_sub(begun.elapsed()) {
                Some(left) if !left.is_zero() => Some(left),
                _ => return false,
            },
            None => None,
        };
        if folder.word(b, left) != wait::Heard::Word {
            return eitri::fs::present(b, file);
        }
    }
}

// ------------------------------------------------------------------------------------------ dbus-proxy

/// `xdg-dbus-proxy`'s stand-in (the module doc): bind PATH, log the arguments, say ready on `--fd`, end when that pipe's
/// read end closes.
fn dbus_proxy(b: &saman::Blocking, args: &[String]) {
    use std::os::fd::FromRawFd;
    let log = open_log(b, args);
    let mut rest: Vec<&String> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--log" {
            it.next();
        } else {
            rest.push(a);
        }
    }
    let fd: i32 = rest
        .iter()
        .find_map(|a| a.strip_prefix("--fd="))
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| die("dbus-proxy needs --fd=N"));
    let positional: Vec<&&String> = rest.iter().filter(|a| !a.starts_with("--")).collect();
    let path = positional
        .get(1)
        .unwrap_or_else(|| die("dbus-proxy needs ADDRESS PATH"));
    let _listener = eitri::socket::listen_unix(b, path.as_str())
        .unwrap_or_else(|e| die(&format!("cannot bind {path}: {e}")));
    log_line(&log, &json!({ "args": rest }));
    // SAFETY: N is the pipe's write end that the starter passed to this process, owned by nothing else here
    let mut ready = unsafe { File::from_raw_fd(fd) };
    if let Err(e) = ready.write_all(b"x") {
        die(&format!("cannot say ready on {fd}: {e}"));
    }
    let mut p = libc::pollfd {
        fd,
        events: 0,
        revents: 0,
    };
    loop {
        // SAFETY: one pollfd, valid for the call; with no events asked, poll reports only POLLERR and POLLHUP
        let n = unsafe { libc::poll(&mut p, 1, -1) };
        if n > 0 && p.revents & (libc::POLLERR | libc::POLLHUP) != 0 {
            std::process::exit(0);
        }
    }
}

// ------------------------------------------------------------------------------------------ llm

#[derive(Clone)]
struct Entry {
    path: String,
    needle: Option<String>,
    status: u16,
    delay_ms: u64,
    body: String,
    headers: Vec<(String, String)>,
    once: bool,
    chunks: Option<Vec<(u64, String)>>,
    content_type: Option<String>,
    no_end: bool,
}

fn parse_entry(v: &Value) -> Result<Entry, String> {
    let o = v.as_object().ok_or("an answer is an object")?;
    let s = |k: &str| o.get(k).and_then(Value::as_str).map(str::to_string);
    let n = |k: &str| o.get(k).and_then(Value::as_u64);
    let headers = match o.get("headers") {
        None | Some(Value::Null) => vec![],
        Some(Value::Object(h)) => h
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string()))
            .collect(),
        Some(_) => return Err("\"headers\" is an object".into()),
    };
    let chunks = match o.get("chunks") {
        None | Some(Value::Null) => None,
        Some(Value::Array(a)) => Some(
            a.iter()
                .map(|c| match c.as_array().map(Vec::as_slice) {
                    Some([d, t]) => Ok((
                        d.as_u64().ok_or("a chunk delay is a number of ms")?,
                        t.as_str().ok_or("a chunk text is a string")?.to_string(),
                    )),
                    _ => Err("a chunk is [delay_ms, text]"),
                })
                .collect::<Result<Vec<_>, _>>()?,
        ),
        Some(_) => return Err("\"chunks\" is an array".into()),
    };
    Ok(Entry {
        path: s("path").ok_or("an answer needs \"path\"")?,
        needle: s("match"),
        status: n("status").unwrap_or(200) as u16,
        delay_ms: n("delay_ms").unwrap_or(0),
        body: s("body").unwrap_or_else(|| "{}".into()),
        headers,
        once: o.get("once").and_then(Value::as_bool).unwrap_or(false),
        chunks,
        content_type: s("content_type"),
        no_end: o.get("no_end").and_then(Value::as_bool).unwrap_or(false),
    })
}

struct Shared {
    script: Mutex<Vec<Entry>>,
    log: Option<Mutex<File>>,
    /// `--print-closed`: say `MOCK-LLM-CLOSED` on stdout (after the log line) when a client hangs up early, so a test
    /// can wait for the hang-up instead of reading the log until it shows.
    print_closed: bool,
}

/// A client connection, plain or TLS.
trait Wire: Read + Write {
    fn fd(&self) -> i32;
    /// A clean end of the answer.
    fn finish(&mut self);
}

impl Wire for TcpStream {
    fn fd(&self) -> i32 {
        self.as_raw_fd()
    }
    fn finish(&mut self) {
        annall::done(self.shutdown(Shutdown::Write), "end an answer");
    }
}

impl Wire for rustls::StreamOwned<rustls::ServerConnection, TcpStream> {
    fn fd(&self) -> i32 {
        self.sock.as_raw_fd()
    }
    fn finish(&mut self) {
        self.conn.send_close_notify();
        annall::done(self.flush(), "flush a TLS answer");
        annall::done(self.sock.shutdown(Shutdown::Write), "end a TLS answer");
    }
}

/// Wait up to MS for the client to speak or go: after the request nothing more is expected, so readable = hung up.
fn hung_up_within(fd: i32, ms: u64) -> bool {
    let mut p = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    unsafe { libc::poll(&mut p, 1, ms.min(i32::MAX as u64) as i32) > 0 }
}

struct Request {
    method: String,
    path: String,
    headers: serde_json::Map<String, Value>,
    body: Vec<u8>,
}

fn read_request(w: &mut dyn Wire) -> Option<Request> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|x| x == b"\r\n\r\n") {
            break i + 4;
        }
        if buf.len() > 65536 {
            return None;
        }
        match w.read(&mut chunk) {
            Ok(0) | Err(_) => return None,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut start = lines.next()?.split(' ');
    let (method, path) = (start.next()?.to_string(), start.next()?.to_string());
    let mut headers = serde_json::Map::new();
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), json!(v.trim()));
        }
    }
    let len: usize = headers
        .get("content-length")
        .and_then(Value::as_str)
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    while buf.len() < head_end + len {
        match w.read(&mut chunk) {
            Ok(0) | Err(_) => return None,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    Some(Request {
        method,
        path,
        headers,
        body: buf[head_end..head_end + len].to_vec(),
    })
}

fn head(
    status: u16,
    content_type: &str,
    length: Option<usize>,
    extra: &[(String, String)],
) -> String {
    let mut h = format!("HTTP/1.1 {status} X\r\nContent-Type: {content_type}\r\n");
    if let Some(n) = length {
        h.push_str(&format!("Content-Length: {n}\r\n"));
    }
    h.push_str("Connection: close\r\n");
    for (k, v) in extra {
        h.push_str(&format!("{k}: {v}\r\n"));
    }
    h.push_str("\r\n");
    h
}

/// Answer from ENTRY (none: 404).  True when the client hung up first.
fn answer(w: &mut dyn Wire, entry: Option<&Entry>) -> bool {
    let fd = w.fd();
    let Some(e) = entry else {
        let ok = w
            .write_all(head(404, "application/json", Some(2), &[]).as_bytes())
            .and_then(|()| w.write_all(b"{}"))
            .is_ok();
        w.finish();
        return !ok;
    };
    if e.status == 0 {
        // a hanging provider: never answers; ends when the client goes (or the process does)
        while !hung_up_within(fd, 1000) {}
        return true;
    }
    if let Some(chunks) = &e.chunks {
        let ct = e.content_type.as_deref().unwrap_or("text/event-stream");
        if w.write_all(head(e.status, ct, None, &e.headers).as_bytes())
            .and_then(|()| w.flush())
            .is_err()
        {
            return true;
        }
        for (delay, text) in chunks {
            if hung_up_within(fd, *delay) {
                return true;
            }
            if w.write_all(text.as_bytes())
                .and_then(|()| w.flush())
                .is_err()
            {
                return true;
            }
        }
        if e.no_end {
            // the stream stops, then the connection drops (no clean end)
            return hung_up_within(fd, 50);
        }
        w.finish();
        return false;
    }
    if hung_up_within(fd, e.delay_ms) {
        return true;
    }
    let ct = e.content_type.as_deref().unwrap_or("application/json");
    let ok = w
        .write_all(head(e.status, ct, Some(e.body.len()), &e.headers).as_bytes())
        .and_then(|()| w.write_all(e.body.as_bytes()))
        .and_then(|()| w.flush())
        .is_ok();
    w.finish();
    !ok
}

fn serve(mut w: Box<dyn Wire>, shared: &Shared) {
    let Some(req) = read_request(&mut *w) else {
        return;
    };
    let body = String::from_utf8_lossy(&req.body).into_owned();
    let entry = {
        let mut script = saman::lock(&shared.script);
        script
            .iter()
            .position(|e| {
                req.path.starts_with(&e.path) && e.needle.as_ref().is_none_or(|n| body.contains(n))
            })
            .map(|i| {
                if script[i].once {
                    script.remove(i)
                } else {
                    script[i].clone()
                }
            })
    };
    log_line(
        &shared.log,
        &json!({"request": {"method": req.method, "path": req.path, "headers": req.headers, "body": body}}),
    );
    if answer(&mut *w, entry.as_ref()) {
        log_line(&shared.log, &json!({"closed": true}));
        if shared.print_closed {
            // a reader that is gone is no concern of the mock
            annall::out_line("MOCK-LLM-CLOSED");
        }
    }
}

/// A CA and a leaf for `localhost` and 127.0.0.1, made now (test keys are made at run time, never committed). The CA's
/// certificate goes to CA_FILE for the hub's `SSL_CERT_FILE`; neither key leaves this process.
fn tls_config(b: &saman::Blocking, ca_file: &str) -> Arc<rustls::ServerConfig> {
    use rcgen::{
        BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer,
        KeyPair, KeyUsagePurpose, SanType,
    };
    let fail = |e: rcgen::Error| -> ! { die(&format!("cannot make the test certificates: {e}")) };
    let ca_key = KeyPair::generate().unwrap_or_else(|e| fail(e));
    let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap_or_else(|e| fail(e));
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    ca.distinguished_name
        .push(DnType::CommonName, "ratatoskr-mock test CA");
    let ca_pem = ca.self_signed(&ca_key).unwrap_or_else(|e| fail(e)).pem();
    let issuer = Issuer::new(ca, ca_key);
    let leaf_key = KeyPair::generate().unwrap_or_else(|e| fail(e));
    let mut leaf =
        CertificateParams::new(vec!["localhost".to_string()]).unwrap_or_else(|e| fail(e));
    leaf.subject_alt_names
        .push(SanType::IpAddress(std::net::IpAddr::from([127, 0, 0, 1])));
    leaf.distinguished_name
        .push(DnType::CommonName, "localhost");
    leaf.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let cert = leaf
        .signed_by(&leaf_key, &issuer)
        .unwrap_or_else(|e| fail(e));
    eitri::fs::write(b, ca_file, ca_pem)
        .unwrap_or_else(|e| die(&format!("cannot write the CA to {ca_file}: {e}")));
    annall::out_line(&format!("MOCK-LLM-CA {ca_file}"));
    let certs = vec![CertificateDer::from(cert.der().to_vec())];
    let key = PrivateKeyDer::Pkcs8(leaf_key.serialize_der().into());
    let cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap_or_else(|e| die(&format!("TLS versions: {e}")))
    .with_no_client_auth()
    .with_single_cert(certs, key)
    .unwrap_or_else(|e| die(&format!("the certificate and key do not fit: {e}")));
    Arc::new(cfg)
}

/// `--parent PID`: end when that process is gone.
fn watch_parent(args: &[String]) {
    if let Some(p) = flag(args, "--parent", 1) {
        let pid: i32 = p[0].parse().unwrap_or_else(|_| die("--parent is a pid"));
        // the parent's end is the event (its pidfd), waited for on this thread
        saman::spawn_thread("ratatoskr-mock", move |_b| {
            wait::ends(pid as u32, None);
            std::process::exit(0);
        })
        .unwrap_or_else(|e| die(&format!("cannot start a thread: {e}")));
    }
}

// ------------------------------------------------------------------------------------------ llm --replay

/// One recorded exchange (an `llm.jsonl` line), with its key recomputed by the current normalizers.
struct Recorded {
    id: String,
    route: String,
    key: String,
    /// The keyed object, normalized: what a miss is compared with.
    keyed: Value,
    status: u16,
    headers: Vec<(String, String)>,
    chunks: Vec<(u64, Vec<u8>)>,
    /// `complete`, `dropped`, `client-left` (after `at_chunk` chunks), or none (the run died).
    end: Option<String>,
    at_chunk: usize,
}

struct Replay {
    run: String,
    exchanges: Vec<Recorded>,
    used: Mutex<Vec<bool>>,
    /// This run's roots (the hub's environment, inherited).
    here: runstav::recording::Roots,
    speed: f64,
    misses: Option<std::path::PathBuf>,
}

fn load_replay(b: &saman::Blocking, dir: &std::path::Path) -> Result<Vec<Recorded>, String> {
    use runstav::recording as rec;
    let manifest = rec::read_manifest(b, dir).map_err(|e| e.to_string())?;
    let live = rec::Roots::from_json(&manifest["roots"]);
    let text = match eitri::fs::read_to_string(b, dir.join("llm.jsonl")) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("llm.jsonl: {e}")),
    };
    let mut lines: Vec<Value> = Vec::new();
    for (i, l) in text
        .lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
    {
        lines.push(serde_json::from_str(l).map_err(|e| format!("llm.jsonl line {}: {e}", i + 1))?);
    }
    lines.sort_by_key(|l| l["seq"].as_u64().unwrap_or(0));
    Ok(lines
        .iter()
        .map(|l| {
            let provider = l["provider"].as_str().unwrap_or_default();
            let path = l["path"].as_str().unwrap_or_default();
            let body = rec::body_bytes(&l["request"]["body"]).unwrap_or_default();
            let body = String::from_utf8_lossy(&body);
            let r = &l["response"];
            Recorded {
                id: l["id"].as_str().unwrap_or("?").to_owned(),
                route: format!("{provider} {path}"),
                key: rec::key(provider, path, &body, &live),
                keyed: rec::normalized_keyed(provider, path, &body, &live),
                status: r["status"].as_u64().unwrap_or(0) as u16,
                headers: r["headers"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                    .collect(),
                chunks: r["chunks"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| Some((c[0].as_u64()?, rec::body_bytes(&c[1])?)))
                    .collect(),
                end: r["end"].as_str().map(str::to_owned),
                at_chunk: r["at_chunk"].as_u64().unwrap_or(0) as usize,
            }
        })
        .collect())
}

/// `llm --replay DIR [--speed N] [--misses FILE] [--parent PID]`: the recorded provider.  A request's key (the
/// current normalizers, this run's roots) picks the first unused exchange recorded with that key; none is a miss.
fn llm_replay(b: &saman::Blocking, args: &[String], dir: &str) {
    let dir = std::path::Path::new(dir);
    let exchanges =
        load_replay(b, dir).unwrap_or_else(|e| die(&format!("--replay {}: {e}", dir.display())));
    let speed: f64 = flag(args, "--speed", 1).map_or(0.0, |s| {
        s[0].parse()
            .ok()
            .filter(|v: &f64| *v >= 0.0)
            .unwrap_or_else(|| die("--speed is 0 or more"))
    });
    watch_parent(args);
    let replay = Arc::new(Replay {
        run: dir.file_name().map_or_else(
            || dir.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        ),
        used: Mutex::new(vec![false; exchanges.len()]),
        exchanges,
        here: runstav::recording::Roots::of_env(&runstav::paths::Env::process()),
        speed,
        misses: flag(args, "--misses", 1).map(|m| m[0].clone().into()),
    });
    let listener =
        TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| die(&format!("cannot listen: {e}")));
    announce("MOCK-LLM-PORT", &listener);
    for sock in listener.incoming().flatten() {
        let replay = replay.clone();
        go(move |b| replay_serve(b, sock, &replay));
    }
}

/// `/p/ID/REST` as `(ID, /REST)`.
fn provider_path(target: &str) -> Option<(&str, &str)> {
    let rest = target.strip_prefix("/p/")?;
    let at = rest.find('/')?;
    Some((&rest[..at], &rest[at..]))
}

fn replay_serve(b: &saman::Blocking, mut sock: TcpStream, replay: &Replay) {
    use runstav::recording as rec;
    let Some(req) = read_request(&mut sock) else {
        return;
    };
    let body = String::from_utf8_lossy(&req.body).into_owned();
    let (provider, path) = provider_path(&req.path).unwrap_or(("", req.path.as_str()));
    let key = rec::key(provider, path, &body, &replay.here);
    let found = {
        let mut used = saman::lock(&replay.used);
        let i = (0..replay.exchanges.len()).find(|i| !used[*i] && replay.exchanges[*i].key == key);
        if let Some(i) = i {
            used[i] = true;
        }
        i
    };
    match found {
        Some(i) => replay_answer(b, &mut sock, replay, &replay.exchanges[i]),
        None => {
            let keyed = rec::normalized_keyed(provider, path, &body, &replay.here);
            let route = format!("{provider} {path}");
            let nearest = replay
                .exchanges
                .iter()
                .filter(|x| x.route == route)
                .min_by_key(|x| rec::distance(&x.keyed, &keyed));
            let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            let model = parsed["model"].as_str().unwrap_or("?");
            let n = parsed["messages"].as_array().map_or(0, Vec::len);
            let (near, at) = match nearest {
                Some(x) => (
                    Some(x.id.as_str()),
                    rec::first_diff(&x.keyed, &keyed)
                        .unwrap_or_else(|| "nothing (it was answered already)".into()),
                ),
                None => (None, String::new()),
            };
            let what = match near {
                Some(id) => format!("nearest {id} differs at {at}"),
                None => format!("nothing was recorded on {route}"),
            };
            let why = format!(
                "not in the recording {}: {model}, {n} messages; {what}; re-record",
                replay.run
            );
            replay_miss(
                b,
                replay,
                &json!({
                    "request": {"provider": provider, "path": path, "body": rec::Scrub::default().text(&body)},
                    "nearest": near, "differs_at": at, "why": why,
                }),
            );
            let text = json!({"type": "error", "error": {"type": "replay_miss", "message": why}})
                .to_string();
            let extra = [("x-drgnx-replay".to_string(), "miss".to_string())];
            // a client that left needs no miss answer
            annall::done(
                sock.write_all(head(500, "application/json", Some(text.len()), &extra).as_bytes())
                    .and_then(|()| sock.write_all(text.as_bytes()))
                    .and_then(|()| sock.flush()),
                "a replay miss answer",
            );
            annall::done(sock.shutdown(Shutdown::Write), "end a replay miss answer");
        }
    }
}

/// A line in the replay's misses file.
fn replay_miss(b: &saman::Blocking, replay: &Replay, line: &Value) {
    let Some(path) = &replay.misses else {
        annall::err_line(&format!("ratatoskr-mock: replay miss: {}", line["why"]));
        return;
    };
    if let Some(parent) = path.parent() {
        annall::done(
            eitri::fs::create_dir_all(b, parent),
            "make the misses folder",
        );
    }
    match append_to(b, &path.to_string_lossy()) {
        Ok(mut f) => {
            annall::done(f.write_all(format!("{line}\n").as_bytes()), "a miss line");
        }
        Err(e) => annall::err_line(&format!(
            "ratatoskr-mock: cannot write {}: {e}",
            path.display()
        )),
    }
}

/// The recorded answer: its head, its chunks at the recorded gaps times `--speed` (chunked, so a drop shows), then its
/// end.  No head recorded: the connection is dropped.
fn replay_answer(b: &saman::Blocking, sock: &mut TcpStream, replay: &Replay, x: &Recorded) {
    if x.status == 0 {
        annall::done(sock.shutdown(Shutdown::Both), "drop a replayed connection");
        return;
    }
    let content_type = x
        .headers
        .iter()
        .find(|(k, _)| k == "content-type")
        .map_or("application/json", |(_, v)| v.as_str());
    let mut h = format!(
        "HTTP/1.1 {} X\r\nContent-Type: {content_type}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n",
        x.status
    );
    for (k, v) in x.headers.iter().filter(|(k, _)| k != "content-type") {
        h.push_str(&format!("{k}: {v}\r\n"));
    }
    h.push_str("\r\n");
    if sock
        .write_all(h.as_bytes())
        .and_then(|()| sock.flush())
        .is_err()
    {
        return;
    }
    let fd = sock.as_raw_fd();
    let upto = match x.end.as_deref() {
        Some("client-left") => x.at_chunk.min(x.chunks.len()),
        _ => x.chunks.len(),
    };
    for (dt, data) in &x.chunks[..upto] {
        let wait = (*dt as f64 * replay.speed) as u64;
        if wait > 0 && hung_up_within(fd, wait) {
            return;
        }
        if data.is_empty() {
            continue;
        }
        let size = format!("{:x}\r\n", data.len());
        let framed = [size.as_bytes(), data.as_slice(), b"\r\n".as_slice()].concat();
        if sock.write_all(&framed).and_then(|()| sock.flush()).is_err() {
            return;
        }
    }
    match x.end.as_deref() {
        Some("complete") => {
            annall::done(
                sock.write_all(b"0\r\n\r\n").and_then(|()| sock.flush()),
                "the last chunk",
            );
            annall::done(sock.shutdown(Shutdown::Write), "end a replayed answer");
        }
        Some("client-left") => {
            // live, the client left here: it must leave again
            if !hung_up_within(fd, 30_000) {
                replay_miss(
                    b,
                    replay,
                    &json!({
                        "nearest": x.id, "differs_at": "", "why": format!(
                            "{}: the client stayed past where it left live (chunk {}); re-record", x.id, x.at_chunk),
                    }),
                );
            }
        }
        // dropped, or the run died: the connection drops without the last chunk
        _ => {
            annall::done(sock.shutdown(Shutdown::Both), "drop a replayed connection");
        }
    }
}

fn llm(b: &saman::Blocking, args: &[String]) {
    if let Some(dir) = flag(args, "--replay", 1) {
        return llm_replay(b, args, &dir[0]);
    }
    let script_path =
        flag(args, "--script", 1).map_or_else(|| die("llm needs --script FILE"), |s| &s[0]);
    let script: Vec<Entry> = eitri::fs::read_to_string(b, script_path)
        .map_err(|e| e.to_string())
        .and_then(|t| serde_json::from_str::<Vec<Value>>(&t).map_err(|e| e.to_string()))
        .and_then(|a| a.iter().map(parse_entry).collect())
        .unwrap_or_else(|e| die(&format!("script {script_path}: {e}")));
    let tls = flag(args, "--tls", 1).map(|t| tls_config(b, &t[0]));
    watch_parent(args);
    let shared = Arc::new(Shared {
        script: Mutex::new(script),
        log: open_log(b, args),
        print_closed: args.iter().any(|a| a == "--print-closed"),
    });
    let listener =
        TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| die(&format!("cannot listen: {e}")));
    announce("MOCK-LLM-PORT", &listener);
    for sock in listener.incoming().flatten() {
        let shared = shared.clone();
        let tls = tls.clone();
        go(move |_| {
            let w: Box<dyn Wire> = match tls {
                Some(cfg) => match rustls::ServerConnection::new(cfg) {
                    Ok(c) => Box::new(rustls::StreamOwned::new(c, sock)),
                    Err(_) => return,
                },
                None => Box::new(sock),
            };
            serve(w, &shared);
        });
    }
}

// ------------------------------------------------------------------------------------------ proxy

/// The request head, byte by byte so nothing past it is taken from the tunnel.
fn read_head(c: &mut TcpStream) -> Option<String> {
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() > 16384 || !matches!(c.read(&mut b), Ok(1)) {
            return None;
        }
        head.push(b[0]);
    }
    Some(String::from_utf8_lossy(&head).into_owned())
}

fn tunnel(b2: &saman::Blocking, mut client: TcpStream, log: &Option<Mutex<File>>) {
    let Some(head) = read_head(&mut client) else {
        return;
    };
    let mut first = head.lines().next().unwrap_or("").split(' ');
    let (method, target) = (first.next().unwrap_or(""), first.next().unwrap_or(""));
    if method != "CONNECT" {
        log_line(log, &json!({"refused": format!("{method} {target}")}));
        annall::done(
            client.write_all(
                b"HTTP/1.1 405 Method Not Allowed\r\nAllow: CONNECT\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            ),
            "a refusal",
        );
        return;
    }
    log_line(log, &json!({"connect": target}));
    let Ok(upstream) = eitri::socket::connect_tcp(b2, target) else {
        annall::done(
            client.write_all(
                b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            ),
            "a bad gateway answer",
        );
        return;
    };
    if client
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .is_err()
    {
        return;
    }
    let (Ok(mut client_r), Ok(mut upstream_w)) = (client.try_clone(), upstream.try_clone()) else {
        return;
    };
    // a tunnel ends when either side hangs up: what is left in flight is dropped
    let Ok(up) = saman::spawn_thread("ratatoskr-mock-tunnel", move |_b| {
        annall::done(
            std::io::copy(&mut client_r, &mut upstream_w),
            "copy to the upstream",
        );
        annall::done(upstream_w.shutdown(Shutdown::Write), "end the upstream");
    }) else {
        return;
    };
    let (mut upstream_r, mut client_w) = (upstream, client);
    annall::done(
        std::io::copy(&mut upstream_r, &mut client_w),
        "copy to the client",
    );
    annall::done(client_w.shutdown(Shutdown::Write), "end the client");
    annall::done(saman::join(b2, up), "join the tunnel's other half");
}

fn proxy(b: &saman::Blocking, args: &[String]) {
    let log = Arc::new(open_log(b, args));
    let listener =
        TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| die(&format!("cannot listen: {e}")));
    announce("MOCK-PROXY-PORT", &listener);
    for sock in listener.incoming().flatten() {
        let log = log.clone();
        go(move |b| tunnel(b, sock, &log));
    }
}

// ------------------------------------------------------------------------------------------ hf

struct Host {
    dir: std::path::PathBuf,
    log: Option<Mutex<File>>,
    cdn_port: u16,
    location: Option<String>,
    bad: Option<String>,
    no_range: bool,
    /// The file to cut and where, until it has been.
    cut: Mutex<Option<(String, usize)>>,
}

impl Host {
    /// The request's target and Range, logged.
    fn request(&self, c: &mut TcpStream, server: &str) -> Option<(String, Option<String>)> {
        let head = read_head(c)?;
        let path = head.lines().next()?.split(' ').nth(1)?.to_string();
        let field = |name: &str| {
            head.lines().find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case(name).then(|| v.trim().to_string())
            })
        };
        let range = field("range");
        let credentials = field("authorization").is_some() || field("cookie").is_some();
        log_line(
            &self.log,
            &json!({"server": server, "path": path, "range": range, "credentials": credentials}),
        );
        Some((path, range))
    }

    fn resolve(&self, b: &saman::Blocking, mut c: TcpStream) {
        let Some((path, _)) = self.request(&mut c, "resolve") else {
            return;
        };
        let file = path
            .split_once("/resolve/")
            .and_then(|(_, rest)| rest.split_once('/'))
            .map_or("", |(_, file)| file);
        let target = match &self.location {
            Some(url) => url.clone(),
            None => format!("http://127.0.0.1:{}/{file}?sig=1", self.cdn_port),
        };
        let found = self.location.is_some() || eitri::fs::is_file(b, self.dir.join(file));
        let head = if found {
            format!("HTTP/1.1 302 Found\r\nLocation: {target}\r\n")
        } else {
            "HTTP/1.1 404 Not Found\r\n".to_string()
        };
        annall::done(
            c.write_all(format!("{head}Content-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()),
            "a redirect",
        );
    }

    fn serve(&self, b: &saman::Blocking, mut c: TcpStream) {
        let Some((path, range)) = self.request(&mut c, "cdn") else {
            return;
        };
        let file = path.trim_start_matches('/').split('?').next().unwrap_or("");
        let Ok(mut bytes) = eitri::fs::read(b, self.dir.join(file)) else {
            annall::done(
                c.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                ),
                "a 404",
            );
            return;
        };
        if self.bad.as_deref() == Some(file)
            && let Some(last) = bytes.last_mut()
        {
            *last ^= 1;
        }
        let size = bytes.len();
        let start = range
            .as_deref()
            .filter(|_| !self.no_range)
            .and_then(|r| r.strip_prefix("bytes=")?.strip_suffix('-')?.parse().ok());
        let head = match start {
            Some(s) if s < size => format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {s}-{}/{size}\r\nContent-Length: {}\r\n",
                size - 1,
                size - s
            ),
            Some(_) => format!(
                "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{size}\r\nContent-Length: 0\r\n"
            ),
            None => format!("HTTP/1.1 200 OK\r\nContent-Length: {size}\r\n"),
        };
        let start = start.unwrap_or(0).min(size);
        let mut body = &bytes[start..];
        if head.contains(" 416 ") {
            body = &[];
        }
        let mut cut = saman::lock(&self.cut);
        if cut.as_ref().is_some_and(|(name, _)| name == file) {
            let (_, at) = cut.take().unwrap();
            body = &body[..at.min(body.len())];
        }
        drop(cut);
        // a client that cut the download short (or a `--cut` answer) is the point, not a failure
        annall::done(
            c.write_all(format!("{head}Connection: close\r\n\r\n").as_bytes())
                .and_then(|()| c.write_all(body))
                .and_then(|()| c.flush()),
            "a served file",
        );
        annall::done(c.shutdown(Shutdown::Both), "close a served file");
    }
}

// ------------------------------------------------------------------------------------------ embed

/// The vector of TEXT: DIMS numbers in 0..1 from an FNV-1a hash of its bytes, so equal texts give equal vectors and
/// different texts differ.
fn embed_vector(text: &str, dims: usize) -> Vec<f64> {
    let h = text.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    (0..dims)
        .map(|i| (h.rotate_left(i as u32 * 7) % 1000) as f64 / 1000.0)
        .collect()
}

/// The text the hub's fingerprint probe embeds to learn a server's dimensions (`ratatoskr`'s `embed::PROBE_TEXT`).
const EMBED_PROBE_TEXT: &str = "drgnx fingerprint probe";

/// The model the server stands in for now: `(model id, dims, dims of every text but the probe's)`. With
/// `--model-file F` the file is read at each request, `MODEL [DIMS [EMBED_DIMS]]`, so a test swaps the model under the
/// same URL by rewriting it; else `mock/embed-1` with `--dims`.
fn embed_model(b: &saman::Blocking, file: &Option<String>, dims: usize) -> (String, usize, usize) {
    let text = file
        .as_ref()
        .and_then(|f| eitri::fs::read_to_string(b, f).ok())
        .unwrap_or_default();
    let mut words = text.split_whitespace();
    let model = words.next().unwrap_or("mock/embed-1").to_owned();
    let dims = words.next().and_then(|w| w.parse().ok()).unwrap_or(dims);
    let embed_dims = words.next().and_then(|w| w.parse().ok()).unwrap_or(dims);
    (model, dims, embed_dims)
}

/// One request of the embedding server: TEI's `POST /embed {"inputs": [...]}` answers a list of vectors, Ollama's
/// `POST /api/embed {"model", "input": TEXT|[TEXT...]}` answers `{"model", "embeddings", "prompt_eval_count"}` (the
/// words of the inputs, which the gateway counts as input tokens), llama.cpp's `POST /v1/embeddings {"input"}` answers
/// `{"data": [{"index", "embedding"}]}`. Anything else is 404.
fn embed_serve(
    b: &saman::Blocking,
    mut sock: TcpStream,
    dims: usize,
    model_file: &Option<String>,
    log: &Option<Mutex<File>>,
    refuse: Option<&str>,
) {
    let Some(req) = read_request(&mut sock) else {
        return;
    };
    let (model, dims, embed_dims) = embed_model(b, model_file, dims);
    // the one text the hub's probe sends: it always gets the model's real dims; with `embed_dims` set, any other text
    // gets that many (a server that lies about its dimensions)
    let dims_of = |inputs: &[String]| {
        if inputs.len() == 1 && inputs[0] == EMBED_PROBE_TEXT {
            dims
        } else {
            embed_dims
        }
    };
    let body = String::from_utf8_lossy(&req.body).into_owned();
    log_line(
        log,
        &json!({"request": {"method": req.method, "path": req.path, "headers": req.headers, "body": body}}),
    );
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    let texts = |v: &Value| -> Vec<String> {
        match v {
            Value::String(s) => vec![s.clone()],
            Value::Array(a) => a
                .iter()
                .filter_map(|t| t.as_str().map(str::to_owned))
                .collect(),
            _ => vec![],
        }
    };
    let answer = match req.path.as_str() {
        "/embed" => {
            let inputs = texts(&parsed["inputs"]);
            let d = dims_of(&inputs);
            Some(json!(
                inputs
                    .iter()
                    .map(|t| embed_vector(t, d))
                    .collect::<Vec<_>>()
            ))
        }
        "/api/embed" => {
            let inputs = texts(&parsed["input"]);
            let d = dims_of(&inputs);
            let words: usize = inputs.iter().map(|t| t.split_whitespace().count()).sum();
            Some(json!({
                "model": parsed["model"],
                "embeddings": inputs.iter().map(|t| embed_vector(t, d)).collect::<Vec<_>>(),
                "prompt_eval_count": words,
            }))
        }
        "/v1/embeddings" => {
            let inputs = texts(&parsed["input"]);
            let d = dims_of(&inputs);
            Some(json!({
                "object": "list",
                "data": inputs.iter().enumerate().map(|(i, t)| json!({
                    "object": "embedding", "index": i, "embedding": embed_vector(t, d),
                })).collect::<Vec<_>>(),
            }))
        }
        // TEI's `GET /info`: the model, its revision and dtype, pooling and the longest input
        "/info" => Some(json!({
            "model_id": model,
            "model_sha": format!("rev-{model}"),
            "model_dtype": "float16",
            "model_type": {"embedding": {"pooling": "last-token"}},
            "max_input_length": 8192,
            "max_client_batch_size": 32,
            "version": "mock",
        })),
        // Ollama's `POST /api/show`: the model's details (the family is the model of the file) and its pooling
        "/api/show" => Some(json!({
            "details": {"family": model, "parameter_size": "0.6B", "quantization_level": "Q8_0"},
            "model_info": {
                "general.architecture": "mockarch",
                "mockarch.context_length": 4096,
                "mockarch.pooling_type": 3,
            },
            "template": "{{ .Prompt }}",
        })),
        // Ollama's `GET /api/tags`: one model, named as the file names it, with a digest of its own
        "/api/tags" => Some(json!({
            "models": [{"name": model, "model": model, "digest": format!("digest-of-{model}")}],
        })),
        _ => None,
    };
    let refused = refuse.is_some_and(|r| req.path == "/embed" && body.contains(r));
    let (status, text) = match answer {
        Some(_) if refused => (413, r#"{"error": "refused"}"#.to_string()),
        Some(v) => (200, v.to_string()),
        None => (404, "{}".to_string()),
    };
    annall::done(
        sock.write_all(head(status, "application/json", Some(text.len()), &[]).as_bytes())
            .and_then(|()| sock.write_all(text.as_bytes()))
            .and_then(|()| sock.flush()),
        "an embedding answer",
    );
    annall::done(sock.shutdown(Shutdown::Write), "end an embedding answer");
}

/// `embed [--dims N] [--log FILE] [--refuse TEXT] [--parent PID]`: prints `MOCK-EMBED-PORT N` and serves TEI's and Ollama's embedding
/// requests on 127.0.0.1 only (a client that resolves `localhost` to `::1` first must fall back).
fn embed(b: &saman::Blocking, args: &[String]) {
    if flag(args, "--as", 1).is_some_and(|a| a[0] == "llama-server") {
        return llama_server(b, args);
    }
    let dims = flag(args, "--dims", 1).map_or(8, |d| {
        d[0].parse()
            .unwrap_or_else(|_| die("--dims is a number of dimensions"))
    });
    watch_parent(args);
    let model_file = Arc::new(flag(args, "--model-file", 1).map(|f| f[0].clone()));
    let log = Arc::new(open_log(b, args));
    // a request with a text that holds this gets 413: a server that refuses one text
    let refuse = Arc::new(flag(args, "--refuse", 1).map(|f| f[0].clone()));
    let listener =
        TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| die(&format!("cannot listen: {e}")));
    announce("MOCK-EMBED-PORT", &listener);
    for sock in listener.incoming().flatten() {
        let (log, model_file, refuse) = (log.clone(), model_file.clone(), refuse.clone());
        go(move |b| embed_serve(b, sock, dims, &model_file, &log, refuse.as_deref()));
    }
}

/// `embed --as llama-server` (the module's doc).
fn llama_server(b: &saman::Blocking, args: &[String]) {
    let value = |names: &[&str]| -> Option<String> {
        let i = args.iter().position(|a| names.contains(&a.as_str()))?;
        args.get(i + 1).cloned()
    };
    let dims = value(&["--dims"]).map_or(8, |d| {
        d.parse()
            .unwrap_or_else(|_| die("--dims is a number of dimensions"))
    });
    let port: u16 = value(&["--port"]).map_or(8080, |p| {
        p.parse().unwrap_or_else(|_| die("--port is a port"))
    });
    let ctx: u64 = value(&["-c", "--ctx-size"]).map_or(4096, |c| c.parse().unwrap_or(4096));
    let perturb = args.iter().any(|a| a == "--perturb");
    let reference: Arc<Option<(String, Vec<f64>)>> = Arc::new(value(&["--selfcheck"]).map(|f| {
        let text = eitri::fs::read_to_string(b, &f).unwrap_or_default();
        let v: Value =
            serde_json::from_str(&text).unwrap_or_else(|e| die(&format!("--selfcheck {f}: {e}")));
        let vector: Vec<f64> = v["vector"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_f64).collect())
            .unwrap_or_default();
        let Some(text) = v["text"].as_str().filter(|_| !vector.is_empty()) else {
            die("--selfcheck FILE has a `text` and a `vector`");
        };
        (text.to_owned(), vector)
    }));
    let crash_once = Arc::new(value(&["--crash-once"]));
    // `--crash-on WORD`: each embeddings request with a text that holds WORD ends the process
    let crash_on = Arc::new(value(&["--crash-on"]));
    let log = Arc::new(open_log(b, args));
    if args.iter().any(|a| a == "--list-devices") {
        log_line(&log, &json!({"list": true}));
        annall::out_line("Available devices:");
        if let Some(f) = value(&["--devices"]) {
            annall::out_text(&eitri::fs::read_to_string(b, f).unwrap_or_default());
        }
        return;
    }
    let order = Arc::new(Order {
        serial: args.iter().any(|a| a == "--serial"),
        hold: value(&["--hold-dir"]).map(std::path::PathBuf::from),
        ..Order::default()
    });
    log_line(&log, &json!({"start": args}));
    // `--start-hold FILE`: the start takes until FILE is there (a model that loads slowly), so a start can be cut
    // (at most a minute: a mock its test left behind ends by itself)
    if let Some(f) = value(&["--start-hold"])
        && !present_within(b, std::path::Path::new(&f), Some(Duration::from_secs(60)))
    {
        die("--start-hold: FILE never came");
    }
    let listener = TcpListener::bind(("127.0.0.1", port))
        .unwrap_or_else(|e| die(&format!("cannot listen: {e}")));
    let bound = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    annall::err_line(&format!(
        "main: server is listening on http://127.0.0.1:{bound} - starting the main loop"
    ));
    for sock in listener.incoming().flatten() {
        let (log, crash_once, order) = (log.clone(), crash_once.clone(), order.clone());
        let (reference, crash_on) = (reference.clone(), crash_on.clone());
        // each connection's thread has its own token: the caller's cannot leave its thread
        saman::spawn_thread("ratatoskr-mock", move |b| {
            let l = Llama {
                b,
                dims,
                ctx,
                perturb,
                reference: &reference,
                crash_once: &crash_once,
                crash_on: crash_on.as_deref(),
                log: &log,
                order: &order,
            };
            llama_serve(b, sock, &l);
        })
        .unwrap_or_else(|e| die(&format!("cannot start a thread: {e}")));
    }
}

/// `--serial` and `--hold-dir` (the module's doc): the order embeddings requests are answered in.
#[derive(Default)]
struct Order {
    serial: bool,
    hold: Option<std::path::PathBuf>,
    /// The next ticket to give and the ticket answered now.
    tickets: Mutex<(u64, u64)>,
    turn: std::sync::Condvar,
    /// The held requests so far.
    held: std::sync::atomic::AtomicU64,
}

impl Order {
    /// Waits for this request's turn (with `--serial`), then, for a held one, for its file; the turn ends with the
    /// returned ticket ([`Order::done`]).
    fn wait(&self, b: &saman::Blocking, inputs: &[String]) -> Option<u64> {
        let ticket = self.serial.then(|| {
            let mut t = saman::lock(&self.tickets);
            let mine = t.0;
            t.0 += 1;
            while t.1 != mine {
                t = self.turn.wait(t).unwrap_or_else(|e| e.into_inner());
            }
            mine
        });
        if let Some(dir) = &self.hold
            && !inputs.is_empty()
            && inputs.iter().all(|t| t.starts_with("slow"))
        {
            let n = self.held.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            present_within(b, &dir.join(format!("go-{n}")), None);
        }
        ticket
    }

    fn done(&self, ticket: Option<u64>) {
        if ticket.is_some() {
            let mut t = saman::lock(&self.tickets);
            t.1 += 1;
            self.turn.notify_all();
        }
    }
}

/// The llama-server stand-in as one connection's thread serves it: the thread's blocking token B, the vectors' DIMS,
/// the context CTX, PERTURB, the CRASH_ONCE file, the LOG and the ORDER of answers. A function at the argument limit
/// carries the token in its context.
struct Llama<'a> {
    b: &'a saman::Blocking,
    dims: usize,
    ctx: u64,
    perturb: bool,
    reference: &'a Option<(String, Vec<f64>)>,
    crash_once: &'a Option<String>,
    crash_on: Option<&'a str>,
    log: &'a Option<Mutex<File>>,
    order: &'a Order,
}

/// One request on SOCK to the llama-server stand-in L.
fn llama_serve(b3: &saman::Blocking, mut sock: TcpStream, l: &Llama<'_>) {
    let Llama {
        b: b2,
        dims,
        ctx,
        perturb,
        reference,
        crash_once,
        crash_on,
        log,
        order,
    } = *l;
    let Some(req) = read_request(&mut sock) else {
        return;
    };
    let parsed: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
    let answer = match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/health") => Some(json!({"status": "ok"})),
        ("GET", "/props") => Some(json!({
            "default_generation_settings": {"n_ctx": ctx},
            "total_slots": 1,
            "model_path": "mock.gguf",
            "build_info": "mock",
        })),
        ("POST", "/tokenize") => {
            let n = parsed["content"].as_str().map_or(0, str::len);
            log_line(log, &json!({"tokenize": n}));
            Some(json!({"tokens": vec![0; n]}))
        }
        ("POST", "/v1/rerank") => {
            // a stand-in for `llama-server --reranking`: a document scores the number of the query's words (longer than
            // two letters, case folded) it holds; the results list the best first, each with its document's `index`
            let words = |s: &str| -> Vec<String> {
                s.split(|c: char| !c.is_alphanumeric())
                    .filter(|w| w.chars().count() > 2)
                    .map(str::to_lowercase)
                    .collect()
            };
            let query = words(parsed["query"].as_str().unwrap_or_default());
            let docs: Vec<String> = parsed["documents"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|d| d.as_str().map(str::to_lowercase))
                        .collect()
                })
                .unwrap_or_default();
            log_line(log, &json!({"rerank": docs.len()}));
            let mut scored: Vec<(usize, usize)> = docs
                .iter()
                .enumerate()
                .map(|(i, d)| (i, query.iter().filter(|w| words(d).contains(w)).count()))
                .collect();
            scored.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            Some(json!({
                "results": scored
                    .iter()
                    .map(|(i, s)| json!({"index": i, "relevance_score": *s as f64}))
                    .collect::<Vec<_>>()
            }))
        }
        ("POST", "/v1/embeddings") => {
            let inputs: Vec<String> = match &parsed["input"] {
                Value::String(s) => vec![s.clone()],
                Value::Array(a) => a
                    .iter()
                    .filter_map(|t| t.as_str().map(str::to_owned))
                    .collect(),
                _ => vec![],
            };
            log_line(log, &json!({"arrive": inputs}));
            let ticket = order.wait(b3, &inputs);
            log_line(log, &json!({"embed": inputs}));
            if let Some(f) = crash_once
                && !eitri::fs::present(b3, std::path::Path::new(f))
            {
                annall::done(eitri::fs::write(b2, f, b"crashed"), "the crash marker");
                std::process::exit(1);
            }
            if crash_on.is_some_and(|word| inputs.iter().any(|t| t.contains(word))) {
                std::process::exit(1);
            }
            let vector = |t: &str| {
                if let Some((check, v)) = reference
                    && check == t
                {
                    return v.clone();
                }
                let v = embed_vector(t, dims);
                if !perturb {
                    return v;
                }
                // half of another text's vector added: a cosine to the true one well under 0.99, and over 0
                let off = embed_vector(&format!("{t}\u{1}perturbed"), dims);
                v.iter().zip(off).map(|(a, b)| a + 0.5 * b - 0.25).collect()
            };
            let answer = json!({
                "object": "list",
                "data": inputs.iter().enumerate().map(|(i, t)| {
                    json!({"object": "embedding", "index": i, "embedding": vector(t)})
                }).collect::<Vec<_>>(),
            });
            order.done(ticket);
            Some(answer)
        }
        _ => None,
    };
    let (status, text) = match answer {
        Some(v) => (200, v.to_string()),
        None => (404, "{}".to_string()),
    };
    annall::done(
        sock.write_all(head(status, "application/json", Some(text.len()), &[]).as_bytes())
            .and_then(|()| sock.write_all(text.as_bytes()))
            .and_then(|()| sock.flush()),
        "an embedding answer",
    );
    annall::done(sock.shutdown(Shutdown::Write), "end an embedding answer");
}

fn hf(b2: &saman::Blocking, args: &[String]) {
    let dir = flag(args, "--dir", 1).unwrap_or_else(|| die("hf needs --dir"));
    let listen =
        || TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| die(&format!("cannot listen: {e}")));
    let (front, cdn) = (listen(), listen());
    let cut = flag(args, "--cut", 2).map(|c| {
        let at = c[1].parse().unwrap_or_else(|_| die("--cut needs a count"));
        (c[0].clone(), at)
    });
    let host = Arc::new(Host {
        dir: dir[0].clone().into(),
        log: open_log(b2, args),
        cdn_port: cdn.local_addr().map(|a| a.port()).unwrap_or(0),
        location: flag(args, "--location", 1).map(|l| l[0].clone()),
        bad: flag(args, "--bad", 1).map(|b| b[0].clone()),
        no_range: args.iter().any(|a| a == "--no-range"),
        cut: Mutex::new(cut),
    });
    announce("MOCK-HF-PORT", &front);
    announce("MOCK-HF-CDN-PORT", &cdn);
    let files = host.clone();
    go(move |_| {
        for sock in cdn.incoming().flatten() {
            let host = files.clone();
            go(move |b| host.serve(b, sock));
        }
    });
    for sock in front.incoming().flatten() {
        let host = host.clone();
        go(move |b| host.resolve(b, sock));
    }
}

// ------------------------------------------------------------------------------------------ http-serve

fn http_serve(args: &[String]) {
    let [port, text] = args else {
        die("usage: http-serve PORT TEXT")
    };
    let port: u16 = port
        .parse()
        .unwrap_or_else(|_| die("http-serve: PORT is a number"));
    let listener = TcpListener::bind(("127.0.0.1", port))
        .unwrap_or_else(|e| die(&format!("cannot listen on 127.0.0.1:{port}: {e}")));
    announce("MOCK-HTTP-PORT", &listener);
    let text: Arc<str> = text.as_str().into();
    for sock in listener.incoming().flatten() {
        let text = text.clone();
        go(move |_| page(sock, &text));
    }
}

/// One request: `/download` is TEXT as an attachment, any other path the page.
fn page(mut c: TcpStream, text: &str) {
    // a browser's spare connection may never send a request
    annall::done(
        c.set_read_timeout(Some(Duration::from_secs(10))),
        "set a read timeout",
    );
    let Some(head) = read_head(&mut c) else {
        return;
    };
    let path = head.split(' ').nth(1).unwrap_or("/");
    let (content_type, extra, body) = if path == "/download" {
        (
            "text/plain",
            format!("Content-Disposition: attachment; filename=\"{text}.txt\"\r\n"),
            text.to_string(),
        )
    } else {
        let t = text
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        (
            "text/html; charset=utf-8",
            String::new(),
            format!(
                "<!doctype html><html><head><title>{t}</title></head><body><p>{t}</p></body></html>"
            ),
        )
    };
    annall::done(
        c.write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        ),
        "a page",
    );
}

// ------------------------------------------------------------------------------------------ cdp-drive

/// Playwright MCP in the test image (`test/container/browser/Containerfile`).
const PW_MCP: &str = "/opt/pw-mcp/node_modules/@playwright/mcp/cli.js";
/// How long one MCP call may take (a navigation through the session's proxy included).
const CALL_WITHIN: Duration = Duration::from_secs(60);

struct Mcp {
    to: std::process::ChildStdin,
    from: std::sync::mpsc::Receiver<Value>,
    next: u64,
}

impl Mcp {
    fn send(&mut self, v: &Value) {
        if writeln!(self.to, "{v}")
            .and_then(|()| self.to.flush())
            .is_err()
        {
            die("cdp-drive: Playwright MCP closed its stdin");
        }
    }

    /// A request and its answer (the result, or the error as `Err`).
    fn call(&mut self, b: &saman::Blocking, method: &str, params: Value) -> Result<Value, String> {
        self.next += 1;
        let id = self.next;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let end = stund::Instant::now() + CALL_WITHIN;
        loop {
            let left = end.saturating_duration_since(stund::Instant::now());
            let v = saman::recv_timeout(b, &self.from, left)
                .map_err(|_| format!("no answer to {method} within {} s", CALL_WITHIN.as_secs()))?;
            if v["id"] == id {
                return match v.get("error") {
                    Some(e) => Err(e.to_string()),
                    None => Ok(v["result"].clone()),
                };
            }
        }
    }

    /// A tool's text, or its error text as `Err`.
    fn tool(
        &mut self,
        b: &saman::Blocking,
        name: &str,
        arguments: Value,
    ) -> Result<String, String> {
        let r = self.call(
            b,
            "tools/call",
            json!({"name": name, "arguments": arguments}),
        )?;
        let text = r["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        if r["isError"] == true {
            Err(text)
        } else {
            Ok(text)
        }
    }
}

/// The title Playwright MCP reports in a tool's text (`- Page Title: T`).
fn page_title(text: &str) -> Option<&str> {
    text.lines()
        .find_map(|l| l.trim_start_matches(['-', ' ']).strip_prefix("Page Title:"))
        .map(str::trim)
}

fn cdp_drive(b: &saman::Blocking, urls: &[String]) {
    if urls.is_empty() {
        die("usage: cdp-drive URL...");
    }
    // Playwright MCP writes its page snapshots to an output dir (else to the cwd): a temp one, removed at the end
    let snaps = std::env::temp_dir().join(format!("ratatoskr-mock-pw-{}", std::process::id()));
    let mut child = stofn::proc::Command::new("node")
        .arg(PW_MCP)
        .arg("--output-dir")
        .arg(&snaps)
        .spawn(
            b,
            stofn::proc::Io::Pipe,
            stofn::proc::Io::Pipe,
            stofn::proc::Io::Inherit,
        )
        .unwrap_or_else(|e| die(&format!("cannot run node {PW_MCP}: {e}")));
    let (tx, rx) = std::sync::mpsc::channel();
    let out = child.stdout.take().expect("piped");
    go(move |_| {
        use std::io::BufRead;
        for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str::<Value>(&line)
                && tx.send(v).is_err()
            {
                break;
            }
        }
    });
    let mut mcp = Mcp {
        to: child.stdin.take().expect("piped"),
        from: rx,
        next: 0,
    };
    let init = json!({"protocolVersion": "2025-06-18", "capabilities": {},
                      "clientInfo": {"name": "ratatoskr-mock cdp-drive", "version": "1"}});
    if let Err(e) = mcp.call(b, "initialize", init) {
        annall::done(child.kill(), "end Playwright MCP");
        die(&format!("cdp-drive: initialize: {e}"));
    }
    mcp.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let mut failed = false;
    for url in urls {
        let got = mcp
            .tool(b, "browser_navigate", json!({"url": url}))
            .and_then(|nav| {
                let snap = mcp.tool(b, "browser_snapshot", json!({}))?;
                Ok(page_title(&snap)
                    .or_else(|| page_title(&nav))
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        annall::err_line(&format!(
                            "cdp-drive: no page title in the snapshot:\n{snap}"
                        ));
                        "?".into()
                    }))
            });
        let line = match got {
            Ok(title) => format!("TITLE {title}"),
            Err(e) => {
                failed = true;
                let why = e.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
                format!("ERROR {url}: {why}")
            }
        };
        annall::out_line(&line);
    }
    // closing its stdin ends Playwright MCP, which disconnects from the browser
    drop(mcp);
    // its end is the event (its pidfd), for at most ten seconds
    wait::ends(child.id(), Some(Duration::from_secs(10)));
    // it has usually ended by now
    annall::done(child.kill(), "end Playwright MCP");
    annall::done(child.wait(), "reap Playwright MCP");
    annall::done(eitri::fs::remove_dir_all(b, &snaps), "remove the snapshots");
    std::process::exit(i32::from(failed));
}

//! A small blocking client for the commands (`ensure`, `stop`, `status`, `doctor`, `restart`): a raw `ping` as a
//! service connection, and a v1 *user* connection that reads the cap, answers the hub's challenge and checks the
//! hub's proof back before it sends anything (design 4.2).  Lines are read until the answer with the id asked for;
//! events on the way are skipped.  Each one first checks the socket's directory ([`trusted`]), as the Lisp client
//! does, and reads the cap through it.

use runstav::paths::{self, Env};
use runstav::proof::{self, Cap};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use stund::real::Instant;

/// A connection that has said `hello` with a valid proof and checked the hub's.
pub struct Client {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    next: u64,
}

/// The longest line read back (a `status` is small; this bounds a hub that never ends a line).
const MAX_LINE: u64 = 1 << 20;

pub(crate) fn read_line(
    r: &mut BufReader<UnixStream>,
    deadline: Instant,
) -> Result<String, String> {
    use std::io::Read;
    let left = deadline.saturating_duration_since(eykt::clock::real_now());
    if left.is_zero() {
        return Err("no answer in time".into());
    }
    r.get_ref()
        .set_read_timeout(Some(left))
        .map_err(|e| e.to_string())?;
    let mut line = String::new();
    match r.by_ref().take(MAX_LINE).read_line(&mut line) {
        Ok(0) => Err("the hub closed the connection".into()),
        Ok(_) => Ok(line),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            Err("no answer in time".into())
        }
        Err(e) => Err(e.to_string()),
    }
}

/// SOCKET's directory, checked ([`paths::trusted_dir`]): every client path goes through it before it reads, connects
/// to or signals anything (a `/tmp` fallback directory could be another user's).
pub fn trusted(b: &saman::Blocking, socket: &Path) -> std::io::Result<OwnedFd> {
    paths::trusted_dir(b, socket.parent().unwrap_or(Path::new("/")))
}

/// Why SOCKET's directory is refused, when it is there and fails the check (a missing one is no hub: none).
pub fn refused(b: &saman::Blocking, socket: &Path) -> Option<String> {
    match trusted(b, socket) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Some(e.to_string()),
        _ => None,
    }
}

/// The name of SOCKET in its directory.
fn name_of(socket: &Path) -> &Path {
    Path::new(socket.file_name().unwrap_or_default())
}

pub fn connect(b: &saman::Blocking, socket: &Path, within: Duration) -> villa::Result<UnixStream> {
    let dir = trusted(b, socket).map_err(|e| villa::Error::invalid(e.to_string()))?;
    match paths::owned_in_trusted(b, &dir, name_of(socket)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(villa::Error::io(e.to_string()));
        }
        _ => {}
    }
    let s = eitri::socket::connect_unix(b, socket)
        .map_err(|e| villa::Error::io(format!("{}: {e}", socket.display())))?;
    s.set_write_timeout(Some(within))
        .map_err(|e| villa::Error::invalid(e.to_string()))?;
    Ok(s)
}

/// Does a hub answer `ping` on SOCKET?  Its pid.  (A v1 hub sends its challenge first; a v0 hub answers at once.)
pub fn ping(b: &saman::Blocking, socket: &Path, within: Duration) -> Option<u32> {
    let deadline = eykt::clock::real_now() + within;
    let mut s = connect(b, socket, within).ok()?;
    s.write_all(b"{\"id\":0,\"method\":\"ping\"}\n").ok()?;
    let mut r = BufReader::new(s);
    for _ in 0..4 {
        let line = read_line(&mut r, deadline).ok()?;
        let v: Value = serde_json::from_str(&line).ok()?;
        if v["id"] == 0
            && let Some(pid) = v["result"]["pid"].as_u64()
        {
            return u32::try_from(pid).ok();
        }
    }
    None
}

/// A v0 line to a Lisp hub, which serves it without a hello: METHOD with no params.  Whether it answered.  The
/// connection stays until the answer is read: a Lisp hub that finds its client gone does not carry out a `shutdown`.
pub fn v0_call(b: &saman::Blocking, socket: &Path, method: &str) -> bool {
    let deadline = eykt::clock::real_now() + Duration::from_secs(2);
    let Ok(mut s) = connect(b, socket, Duration::from_secs(2)) else {
        return false;
    };
    let line = json!({"id": 1, "method": method}).to_string();
    if s.write_all(format!("{line}\n").as_bytes()).is_err() {
        return false;
    }
    let mut r = BufReader::new(s);
    while let Ok(text) = read_line(&mut r, deadline) {
        if serde_json::from_str::<Value>(&text).is_ok_and(|v| v["id"] == 1) {
            return true;
        }
    }
    false
}

impl Client {
    /// A user connection to the hub at ENV's socket.  Errors say what failed (no cap, no socket, a wrong proof).
    pub fn user(b: &saman::Blocking, env: &Env, within: Duration) -> villa::Result<Client> {
        let socket = paths::socket_path(b, env);
        Client::user_at(b, &socket, within)
    }

    pub fn user_at(b: &saman::Blocking, socket: &Path, within: Duration) -> villa::Result<Client> {
        let deadline = eykt::clock::real_now() + within;
        let cap_file: PathBuf = paths::cap_path(socket);
        let dir = trusted(b, socket)?;
        let cap = paths::open_in_trusted(b, &dir, name_of(&cap_file))
            .and_then(|f| Cap::read_from(f, &cap_file))
            .map_err(|e| villa::Error::invalid(format!("cap {}: {e}", cap_file.display())))?;
        let stream =
            connect(b, socket, within).map_err(|e| villa::Error::invalid(e.to_string()))?;
        let writer = stream.try_clone()?;
        let mut reader = BufReader::new(stream);
        // the challenge is the first line
        let hub_nonce = loop {
            let line = read_line(&mut reader, deadline)
                .map_err(|e| villa::Error::invalid(e.to_string()))?;
            let v: Value =
                serde_json::from_str(&line).map_err(|e| villa::Error::invalid(e.to_string()))?;
            if v["event"] == "challenge" {
                break v["data"]["nonce"]
                    .as_str()
                    .ok_or_else(|| villa::Error::invalid("the challenge has no nonce"))?
                    .to_string();
            }
        };
        let mine = proof::nonce()?;
        let mut c = Client {
            reader,
            writer,
            next: 1,
        };
        let hello = json!({
            "proto": 1,
            "nonce": mine,
            "proof": proof::client_proof(&cap, &hub_nonce, &mine),
        });
        let reply = c.call(
            "hello",
            hello,
            deadline.saturating_duration_since(eykt::clock::real_now()),
        )?;
        let theirs = reply["proof"].as_str().unwrap_or_default();
        if !proof::verify(&proof::hub_proof(&cap, &mine, &hub_nonce), theirs) {
            return Err(villa::Error::invalid(
                "the hub did not prove it holds the cap: not sending it anything",
            ));
        }
        if reply["class"] != "user" {
            return Err(villa::Error::invalid(format!(
                "the hub made this connection {}, not user",
                reply["class"]
            )));
        }
        Ok(c)
    }

    /// The next event the hub sends, as its name and data; none when WITHIN passes without one. (A call drops the
    /// events that come while it waits for its answer.)
    pub fn event(&mut self, within: Duration) -> villa::Result<Option<(String, Value)>> {
        let deadline = eykt::clock::real_now() + within;
        loop {
            let text = match read_line(&mut self.reader, deadline) {
                Ok(t) => t,
                Err(e) if e == "no answer in time" => return Ok(None),
                Err(e) => return Err(villa::Error::io(e)),
            };
            let v: Value =
                serde_json::from_str(&text).map_err(|e| villa::Error::invalid(e.to_string()))?;
            if let Some(name) = v["event"].as_str() {
                return Ok(Some((name.to_string(), v["data"].clone())));
            }
        }
    }

    /// METHOD with PARAMS: the result, or the error as "code: message".
    pub fn call(&mut self, method: &str, params: Value, within: Duration) -> villa::Result<Value> {
        self.call_keeping(method, params, within, &mut |_, _| {})
    }

    /// [`Client::call`], where each event that comes before the answer goes to KEEP (name and data) in the order it came.
    pub fn call_keeping(
        &mut self,
        method: &str,
        params: Value,
        within: Duration,
        keep: &mut dyn FnMut(String, Value),
    ) -> villa::Result<Value> {
        let deadline = eykt::clock::real_now() + within;
        let id = self.next;
        self.next += 1;
        let line = json!({"id": id, "method": method, "params": params}).to_string();
        self.writer
            .write_all(format!("{line}\n").as_bytes())
            .map_err(|e| villa::Error::io(e.to_string()))?;
        loop {
            let text = read_line(&mut self.reader, deadline)
                .map_err(|e| villa::Error::invalid(e.to_string()))?;
            let v: Value =
                serde_json::from_str(&text).map_err(|e| villa::Error::invalid(e.to_string()))?;
            if v["id"] != id {
                if let Some(name) = v["event"].as_str() {
                    keep(name.to_string(), v["data"].clone());
                }
                continue;
            }
            if let Some(e) = v.get("error") {
                return Err(villa::Error::invalid(format!(
                    "{}: {}",
                    e["code"].as_str().unwrap_or("error"),
                    e["message"].as_str().unwrap_or("")
                )));
            }
            return Ok(v["result"].clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

    /// A stub hub on DIR/hub-x.sock: a challenge, then `ping` answers pid 7 and `hello` a proof of PROOF (`None`: the
    /// right one).  Each connection it takes is counted.
    fn stub(
        b: &saman::Blocking,
        dir: &Path,
        proof: Option<&'static str>,
    ) -> (PathBuf, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        let socket = dir.join("hub-x.sock");
        let cap = "ab".repeat(32);
        eitri::fs::write(b, dir.join("hub-x.cap"), &cap).unwrap();
        let listener = eitri::socket::listen_unix(b, &socket).unwrap();
        let taken = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = taken.clone();
        saman::spawn_thread("ratatoskr:client", move |_b| {
            for s in listener.incoming().flatten() {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                // a thread per connection: one that stays open must not hold up the accepts behind it
                let cap = cap.clone();
                saman::spawn_thread("ratatoskr:client", move |_b| {
                    let mut w = s.try_clone().unwrap();
                    let hub_nonce = "c".repeat(32);
                    annall::done(
                        writeln!(
                            w,
                            "{}",
                            json!({"event": "challenge", "data": {"nonce": hub_nonce}})
                        ),
                        "writeln",
                    );
                    for line in BufReader::new(s).lines().map_while(Result::ok) {
                        let v: Value = serde_json::from_str(&line).unwrap();
                        let answer = match v["method"].as_str() {
                            Some("hello") => {
                                let theirs = v["params"]["nonce"].as_str().unwrap();
                                let right = proof::hmac_hex(
                                    cap.as_bytes(),
                                    &format!("drgnx-hub hub {theirs} {hub_nonce}"),
                                );
                                let p = proof.map_or(right, str::to_string);
                                json!({"id": v["id"], "result": {"class": "user", "proof": p}})
                            }
                            _ => json!({"id": v["id"], "result": {"pid": 7}}),
                        };
                        annall::done(writeln!(w, "{answer}"), "writeln");
                    }
                })
                .unwrap();
            }
        })
        .unwrap();
        (socket, taken)
    }

    /// How many connections the stub has taken for the code under test. A connection is counted when the stub's thread
    /// accepts it, which can be after the call that made it is over (and when it was refused, nothing came back to wait
    /// on). So this first makes one connection of its own, plainly, and reads the challenge: the stub accepts in the
    /// order of the queue, so when its challenge is here, every connection made before is counted. `own` counts such
    /// connections, which are not the code's.
    fn taken_by_the_code(
        b: &saman::Blocking,
        socket: &Path,
        taken: &std::sync::atomic::AtomicUsize,
        own: &std::cell::Cell<usize>,
    ) -> usize {
        let s = eitri::socket::connect_unix(b, socket).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        let mut challenge = String::new();
        BufReader::new(s).read_line(&mut challenge).unwrap();
        assert!(challenge.contains("challenge"), "{challenge:?}");
        own.set(own.get() + 1);
        taken.load(std::sync::atomic::Ordering::SeqCst) - own.get()
    }

    fn private(b: &saman::Blocking, dir: &Path) {
        eitri::fs::set_permissions(b, dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn every_client_path_refuses_a_socket_dir_open_to_others_before_it_connects() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("drgnx");
            eitri::fs::create_dir(b, &dir).unwrap();
            private(b, &dir);
            let (socket, taken) = stub(b, &dir, None);
            // a private directory: served
            assert_eq!(ping(b, &socket, Duration::from_secs(2)), Some(7));
            assert!(v0_call(b, &socket, "ping"));
            let mut c = Client::user_at(b, &socket, Duration::from_secs(2)).unwrap();
            assert_eq!(
                c.call("status", json!({}), Duration::from_secs(2)).unwrap()["pid"],
                7
            );
            assert_eq!(refused(b, &socket), None);
            let own = std::cell::Cell::new(0);
            let before = taken_by_the_code(b, &socket, &taken, &own);
            // open to others: each path refuses and nothing connects
            eitri::fs::set_permissions(b, &dir, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!(ping(b, &socket, Duration::from_secs(2)), None);
            assert!(!v0_call(b, &socket, "shutdown"));
            let e = Client::user_at(b, &socket, Duration::from_secs(2))
                .err()
                .unwrap();
            assert!(
                e.message().contains("is open to other users (mode 755"),
                "{e}"
            );
            assert!(refused(b, &socket).is_some_and(|r| r.contains("open to other users")));
            assert_eq!(
                taken_by_the_code(b, &socket, &taken, &own),
                before,
                "a refused path connected"
            );
            // a link to the private directory is refused too
            private(b, &dir);
            let link = root.path().join("link");
            eitri::fs::symlink(b, &dir, &link).unwrap();
            let via = link.join("hub-x.sock");
            assert_eq!(ping(b, &via, Duration::from_secs(2)), None);
            assert!(
                Client::user_at(b, &via, Duration::from_secs(2))
                    .err()
                    .unwrap()
                    .message()
                    .contains("is not a directory")
            );
            // a missing directory is no hub, not a refusal
            assert_eq!(refused(b, &root.path().join("gone/hub-x.sock")), None);
            // a socket of another user's in a private directory (only root can make one here): not connected to
            if rustix::process::geteuid().is_root() {
                let before = taken_by_the_code(b, &socket, &taken, &own);
                std::os::unix::fs::lchown(&socket, Some(65534), Some(65534)).unwrap();
                assert_eq!(ping(b, &socket, Duration::from_secs(2)), None);
                let e = Client::user_at(b, &socket, Duration::from_secs(2))
                    .err()
                    .unwrap();
                assert!(e.message().ends_with("belongs to another user"), "{e}");
                // (root connects to the other user's socket for the count, whatever its mode)
                assert_eq!(taken_by_the_code(b, &socket, &taken, &own), before);
            }
        })
        .unwrap();
    }

    #[test]
    fn a_cap_that_is_a_link_is_not_read() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("drgnx");
            eitri::fs::create_dir(b, &dir).unwrap();
            private(b, &dir);
            let (socket, taken) = stub(b, &dir, None);
            let elsewhere = root.path().join("elsewhere.cap");
            eitri::fs::write(b, &elsewhere, "ab".repeat(32)).unwrap();
            eitri::fs::remove_file(b, dir.join("hub-x.cap")).unwrap();
            eitri::fs::symlink(b, &elsewhere, dir.join("hub-x.cap")).unwrap();
            assert!(Client::user_at(b, &socket, Duration::from_secs(2)).is_err());
            assert_eq!(
                taken_by_the_code(b, &socket, &taken, &std::cell::Cell::new(0)),
                0,
                "connected without a cap"
            );
        })
        .unwrap();
    }

    #[test]
    fn a_wrong_hub_proof_is_refused() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("drgnx");
            eitri::fs::create_dir(b, &dir).unwrap();
            private(b, &dir);
            let (socket, _) = stub(
                b,
                &dir,
                Some("0000000000000000000000000000000000000000000000000000000000000000"),
            );
            let e = Client::user_at(b, &socket, Duration::from_secs(2))
                .err()
                .unwrap();
            assert!(
                e.message().contains("did not prove it holds the cap"),
                "{e}"
            );
        })
        .unwrap();
    }
}

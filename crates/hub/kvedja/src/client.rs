//! A small blocking client for the commands (`ensure`, `stop`, `status`, `doctor`, `restart`): a raw `ping` as a
//! service connection, and a v1 *user* connection that reads the cap, answers the hub's challenge and checks the
//! hub's proof back before it sends anything (design 4.2).  Lines are read until the answer with the id asked for;
//! events on the way are skipped.  Each one first checks the socket's directory ([`trusted`]), as the Lisp client
//! does, and reads the cap through it.

use runstav::methods::services::{ServiceEntry, ServicesList};
use runstav::paths::{self, Env};
use runstav::proof::{self, Cap};
use runstav::service::{Service, ServiceState};
use runstav::wire::ErrorCode;
use serde_json::{Value, json};
use std::io::{BufReader, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;
use straumr::Cursor;

use stund::real::Instant;

/// A connection that has said `hello` with a valid proof and checked the hub's.
pub struct Client {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    next: u64,
}

/// How long a command waits for a service that starts: a new process has 30 s for its hello, after a wait of 8 s at most.
const STARTS_IN: Duration = Duration::from_secs(40);

/// The sentence of a wait that ran out: we stopped waiting, and nothing is said of the hub.
const GAVE_UP: &str = "Gave up waiting for the hub's answer.";

/// The next line of R, waited for until DEADLINE. The errors are typed: [`villa::Kind::Timeout`] when the wait ran out (the
/// hub may be busy, and is not judged by that), [`villa::Kind::Unavailable`] when the hub closed the connection (the
/// kernel's word that it is gone), [`villa::Kind::Io`] for a failed read.
pub(crate) fn read_line(r: &mut BufReader<UnixStream>, deadline: Instant) -> villa::Result<String> {
    let mut line = Vec::new();
    read_more(r, deadline, &mut line)?;
    text_of(line)
}

/// A line read as text.
fn text_of(line: Vec<u8>) -> villa::Result<String> {
    String::from_utf8(line)
        .map_err(|_| villa::Error::invalid("the hub sent a line that is not UTF-8"))
}

/// [`read_line`] into LINE: what a wait that ran out had read so far stays in LINE, so the next wait goes on from there
/// (a line that arrives in pieces is never cut by a slice of the wait).  A line over the hub's limit
/// ([`runstav::line::MAX_HUB_LINE`]) comes out as the typed `too-large` answer or event, never cut
/// ([`runstav::line::read_hub_line`]).
fn read_more(
    r: &mut BufReader<UnixStream>,
    deadline: Instant,
    line: &mut Vec<u8>,
) -> villa::Result<()> {
    let left = deadline.saturating_duration_since(eykt::clock::real_now());
    if left.is_zero() {
        return Err(villa::Error::timeout(GAVE_UP));
    }
    r.get_ref()
        .set_read_timeout(Some(left))
        .map_err(|e| villa::Error::io(e.to_string()))?;
    match runstav::line::read_hub_line(r, line) {
        Ok(0) => Err(villa::Error::unavailable("the hub closed the connection")),
        Ok(_) => Ok(()),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            Err(villa::Error::timeout(GAVE_UP))
        }
        Err(e) => Err(villa::Error::io(e.to_string())),
    }
}

/// The next line of R, waited for until WITHIN of the time this thread ran has passed ([`stund::Budget`]): the wait looks
/// at the clock every step, and a look that comes late (the host did not run this process: a paused VM, a stopped
/// container) counts as one step, so a freeze is not the hub's slowness. A wait the host never runs ends at six
/// windows and the error says so. Errors as [`read_line`].
pub(crate) fn read_line_within(
    r: &mut BufReader<UnixStream>,
    within: Duration,
) -> villa::Result<String> {
    let step = (within / 20).clamp(Duration::from_millis(5), Duration::from_millis(250));
    let mut budget = stund::Budget::new(within, step);
    let mut line = Vec::new();
    loop {
        match read_more(r, eykt::clock::real_now() + step, &mut line) {
            Ok(()) => return text_of(line),
            Err(e) if e.kind() == villa::Kind::Timeout => {
                if budget.look(stund::real::instant(), true).is_zero() {
                    let why = budget.over().map(|o| o.to_string()).unwrap_or_default();
                    return Err(villa::Error::timeout(GAVE_UP).with_detail(why));
                }
            }
            Err(e) => return Err(e),
        }
    }
}

/// Whether the event NAME says that a followed store has moved.
pub(crate) fn is_change(name: &str) -> bool {
    matches!(name, "bus/change" | "bus/resync")
}

/// Whether the event NAME with DATA says that a service of the hub has moved.
pub(crate) fn moves_services(name: &str, data: &Value) -> bool {
    is_change(name) && data["store"] == "services"
}

/// A service's process, as somebody who follows what it holds saw it last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Process {
    service: Service,
    /// None: the hub keeps no such service, or it does not run.
    pid: Option<u32>,
}

#[cfg(test)]
impl Process {
    pub(crate) fn runners(pid: u32) -> Process {
        Process {
            service: Service::Runners,
            pid: Some(pid),
        }
    }
}

/// The service of the hub that answers METHOD; none for one of the hub's own.
fn service_of(method: &str) -> Option<Service> {
    runstav::registry::find(method).and_then(|m| m.served_by)
}

/// The hub's error E (the `error` member of an answer) as the CLI's.
fn hub_error(e: &Value) -> villa::Error {
    let code = e["code"].as_str().unwrap_or("error");
    let message = format!("{code}: {}", e["message"].as_str().unwrap_or(""));
    // a service that cannot answer is no fault of the command: a script may run it again
    match villa::Kind::from_wire(code) {
        Some(villa::Kind::Unavailable) => villa::Error::unavailable(message),
        _ => villa::Error::invalid(message),
    }
}

/// How a call waits for its answer: until a deadline, or for as long as the hub is seen alive.
pub enum Wait<'a> {
    /// Until DEADLINE, then [`villa::Kind::Timeout`].
    Until(Instant),
    /// In slices of SLICE: after each slice with no line, ALIVE says whether the hub is still there (read from its
    /// control socket, never from the slice): true waits one more, false ends the call as [`villa::Kind::Unavailable`]. The
    /// connection's own end (the hub gone) ends the call at once, whatever ALIVE says.
    While {
        slice: Duration,
        alive: &'a mut dyn FnMut() -> bool,
    },
}

impl Wait<'_> {
    /// The next line of R.
    fn line(&mut self, r: &mut BufReader<UnixStream>) -> villa::Result<String> {
        match self {
            Wait::Until(deadline) => read_line(r, *deadline),
            Wait::While { slice, alive } => {
                let mut line = Vec::new();
                loop {
                    match read_more(r, eykt::clock::real_now() + *slice, &mut line) {
                        Ok(()) => return text_of(line),
                        Err(e) if e.kind() == villa::Kind::Timeout => {
                            if !alive() {
                                return Err(villa::Error::unavailable(
                                    "the hub does not answer and nothing listens on its control socket",
                                ));
                            }
                        }
                        Err(e) => return Err(e),
                    }
                }
            }
        }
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
    let s = eitri::socket::connect_unix_timeout(b, socket, within).map_err(|e| match e.kind() {
        std::io::ErrorKind::TimedOut => villa::Error::timeout(GAVE_UP),
        _ => villa::Error::io(format!("{}: {e}", socket.display())),
    })?;
    s.set_write_timeout(Some(within))
        .map_err(|e| villa::Error::invalid(e.to_string()))?;
    Ok(s)
}

/// What a `ping` came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ping {
    /// A hub answered: its pid.
    Answered(u32),
    /// Something listens and took the line, but no answer came in time: a busy hub looks like this, and it is not
    /// judged down by it (read the lock's holder or the control socket's watchdog for that).
    Silent,
    /// No socket to connect to, a connection that ended, or an answer that is not a ping's: no hub serves here.
    Absent,
}

impl Ping {
    /// The pid of the hub that answered.
    pub fn pid(self) -> Option<u32> {
        match self {
            Ping::Answered(pid) => Some(pid),
            Ping::Silent | Ping::Absent => None,
        }
    }
}

/// Does a hub answer `ping` on SOCKET?  (A v1 hub sends its challenge first; a v0 hub answers at once.)
pub fn ping(b: &saman::Blocking, socket: &Path, within: Duration) -> Ping {
    let deadline = eykt::clock::real_now() + within;
    let mut s = match connect(b, socket, within) {
        Ok(s) => s,
        // something listens and takes no connection in time
        Err(e) if e.kind() == villa::Kind::Timeout => return Ping::Silent,
        Err(_) => return Ping::Absent,
    };
    if s.write_all(b"{\"id\":0,\"method\":\"ping\"}\n").is_err() {
        return Ping::Absent;
    }
    let mut r = BufReader::new(s);
    for _ in 0..4 {
        let line = match read_line(&mut r, deadline) {
            Ok(line) => line,
            Err(e) if e.kind() == villa::Kind::Timeout => return Ping::Silent,
            Err(_) => return Ping::Absent,
        };
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            return Ping::Absent;
        };
        if v["id"] == 0
            && let Some(pid) = v["result"]["pid"].as_u64()
        {
            return u32::try_from(pid).map_or(Ping::Absent, Ping::Answered);
        }
    }
    Ping::Silent
}

/// The running hub's answer to which browser agent sessions get (`browser/found`), within WITHIN. The hub is the one
/// owner of that answer: only it has the login shell's `PATH`. No connection to a hub is [`kanna::resolve::Hub::None`]
/// (the caller looks in its own environment and says so); a hub that was reached and did not answer is `Silent`, never
/// a guess from this process's `PATH`.
pub fn hub_browser(b: &saman::Blocking, env: &Env, within: Duration) -> kanna::resolve::Hub {
    let Ok(mut c) = Client::user(b, env, within) else {
        return kanna::resolve::Hub::None;
    };
    c.browser_found(within)
}

impl Client {
    /// This connection's hub's answer to which browser agent sessions get (`browser/found`), within WITHIN.
    pub fn browser_found(&mut self, within: Duration) -> kanna::resolve::Hub {
        use kanna::resolve::Hub;
        match self.call("browser/found", json!({}), within) {
            Ok(v) => Hub::from_wire(&v),
            Err(e) => Hub::Silent(e.to_string()),
        }
    }

    /// A user connection to the hub at ENV's socket.  Errors say what failed (no cap, no socket, a wrong proof).
    pub fn user(b: &saman::Blocking, env: &Env, within: Duration) -> villa::Result<Client> {
        let socket = paths::socket_path(b, env);
        Client::user_at(b, &socket, within)
    }

    pub fn user_at(b: &saman::Blocking, socket: &Path, within: Duration) -> villa::Result<Client> {
        let mut wait = Wait::Until(eykt::clock::real_now() + within);
        Client::user_waiting(b, socket, within, &mut wait)
    }

    /// A user connection to the hub at SOCKET: connected within CONNECT_WITHIN, the challenge and the hello waited for as
    /// WAIT says.
    pub fn user_waiting(
        b: &saman::Blocking,
        socket: &Path,
        connect_within: Duration,
        wait: &mut Wait<'_>,
    ) -> villa::Result<Client> {
        let cap_file: PathBuf = paths::cap_path(socket);
        let dir = trusted(b, socket)?;
        let cap = paths::open_in_trusted(b, &dir, name_of(&cap_file))
            .and_then(|f| Cap::read_from(f, &cap_file))
            .map_err(|e| villa::Error::invalid(format!("cap {}: {e}", cap_file.display())))?;
        let stream = connect(b, socket, connect_within).map_err(|e| match e.kind() {
            villa::Kind::Timeout => e,
            _ => villa::Error::invalid(e.to_string()),
        })?;
        let writer = stream.try_clone()?;
        let mut reader = BufReader::new(stream);
        // the challenge is the first line
        let hub_nonce = loop {
            let line = wait.line(&mut reader)?;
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
        let reply = c.call_waiting("hello", hello, wait, &mut |_, _| {})?;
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
                // no event came while we waited: that is all it says
                Err(e) if e.kind() == villa::Kind::Timeout => return Ok(None),
                Err(e) => return Err(e),
            };
            let v: Value =
                serde_json::from_str(&text).map_err(|e| villa::Error::invalid(e.to_string()))?;
            if let Some(name) = v["event"].as_str() {
                return Ok(Some((name.to_string(), v["data"].clone())));
            }
        }
    }

    /// [`Client::call`] of a command. A method that a service of the hub answers waits first while that service starts, for a
    /// command that has just started the hub is before its services.
    pub fn call_of_command(
        &mut self,
        method: &str,
        params: Value,
        within: Duration,
    ) -> villa::Result<Value> {
        if let Some(service) = service_of(method) {
            let mut wait = Wait::Until(eykt::clock::real_now() + STARTS_IN);
            match self.while_it_starts(service, &mut wait) {
                Err(e) if e.kind() != villa::Kind::Timeout => return Err(e),
                // it judges nothing: a service that is down, or that does not come in that time, gives its own error to the call
                _ => {}
            }
        }
        self.call(method, params, within)
    }

    /// The services that the hub keeps. A hub from before the services does not know the question: it keeps none.
    fn services(
        &mut self,
        wait: &mut Wait<'_>,
        keep: &mut dyn FnMut(String, Value),
    ) -> villa::Result<ServicesList> {
        match self.answer("services/list", json!({}), wait, keep)? {
            Ok(listed) => {
                serde_json::from_value(listed).map_err(|e| villa::Error::invalid(e.to_string()))
            }
            Err(e) if e["code"] == json!(ErrorCode::NoMethod) => Ok(ServicesList {
                services: Vec::new(),
                cursor: None,
            }),
            Err(e) => Err(hub_error(&e)),
        }
    }

    /// Waits as WAIT says while SERVICE starts: its row then, or none when the hub keeps no such service; and the place of
    /// the store `services` on the bus before that row was read.
    fn while_it_starts(
        &mut self,
        service: Service,
        wait: &mut Wait<'_>,
    ) -> villa::Result<(Option<ServiceEntry>, Option<Cursor>)> {
        let mut follows = false;
        loop {
            // a change that comes before an answer is a change too
            let mut moved = false;
            let mut keep = |name: String, _: Value| moved |= is_change(&name);
            let listed = self.services(wait, &mut keep)?;
            let entry = listed.services.into_iter().find(|s| s.service == service);
            let comes = |state| matches!(state, ServiceState::Starting | ServiceState::Backoff);
            if !entry.as_ref().is_some_and(|s| comes(s.state)) {
                return Ok((entry, listed.cursor));
            }
            if !follows {
                let from = json!({"cursors": listed.cursor.into_iter().collect::<Vec<_>>()});
                self.call_waiting("bus/subscribe", from, wait, &mut keep)?;
                follows = true;
            }
            while !moved {
                let v: Value = serde_json::from_str(&wait.line(&mut self.reader)?)
                    .map_err(|e| villa::Error::invalid(e.to_string()))?;
                moved = v["event"].as_str().is_some_and(is_change);
            }
        }
    }

    /// The process of the service that answers METHOD, waited for as WAIT says while the service comes back by itself; none when
    /// the hub itself answers METHOD. Unavailable, with its reason, when the service is down: then only the user starts it
    /// again. With ALSO, the other stores that the caller follows, each move of the services is an event from now on: a
    /// follower asks [`Client::still`] at each [`moves_services`].
    pub(crate) fn follow_process(
        &mut self,
        method: &str,
        also: &[&str],
        wait: &mut Wait<'_>,
    ) -> villa::Result<Option<Process>> {
        match service_of(method) {
            Some(service) => self.process_of(service, also, wait).map(Some),
            None => {
                self.follow_stores(None, also, wait)?;
                Ok(None)
            }
        }
    }

    fn process_of(
        &mut self,
        service: Service,
        also: &[&str],
        wait: &mut Wait<'_>,
    ) -> villa::Result<Process> {
        let (entry, services) = self.while_it_starts(service, wait)?;
        if let Some(s) = &entry
            && s.state == ServiceState::Down
        {
            return Err(villa::Error::unavailable(format!(
                "the {} service is down: {}",
                service.name(),
                s.why.as_deref().unwrap_or_default()
            )));
        }
        self.follow_stores(services, also, wait)?;
        Ok(Process {
            service,
            pid: entry.and_then(|s| s.pid),
        })
    }

    /// This connection follows the store `services` from its place SERVICES on, and the stores ALSO from their heads.
    fn follow_stores(
        &mut self,
        services: Option<Cursor>,
        also: &[&str],
        wait: &mut Wait<'_>,
    ) -> villa::Result<()> {
        let mut cursors: Vec<Cursor> = services.into_iter().collect();
        cursors.extend(also.iter().map(|s| Cursor::start((*s).into())));
        let from = json!({"cursors": cursors});
        self.call_waiting("bus/subscribe", from, wait, &mut |_, _| {})
            .map(drop)
    }

    /// Unavailable when PROCESS, the service's process that the caller follows, runs no more: what it held for the caller (a
    /// subscription) went with it, and no event says so. Each other event that comes before the answer goes to KEEP.
    pub(crate) fn still(
        &mut self,
        process: Process,
        wait: &mut Wait<'_>,
        keep: &mut dyn FnMut(String, Value),
    ) -> villa::Result<()> {
        let now = self
            .services(wait, keep)?
            .services
            .into_iter()
            .find(|s| s.service == process.service);
        if now.and_then(|s| s.pid) == process.pid {
            return Ok(());
        }
        Err(villa::Error::unavailable(format!(
            "the {} service restarted",
            process.service.name()
        )))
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
        let mut wait = Wait::Until(eykt::clock::real_now() + within);
        self.call_waiting(method, params, &mut wait, keep)
    }

    /// [`Client::call_keeping`], waited for as WAIT says.
    pub fn call_waiting(
        &mut self,
        method: &str,
        params: Value,
        wait: &mut Wait<'_>,
        keep: &mut dyn FnMut(String, Value),
    ) -> villa::Result<Value> {
        self.answer(method, params, wait, keep)?
            .map_err(|e| hub_error(&e))
    }

    /// [`Client::call_waiting`], with the hub's own error (the `error` member of its answer) as it came.
    fn answer(
        &mut self,
        method: &str,
        params: Value,
        wait: &mut Wait<'_>,
        keep: &mut dyn FnMut(String, Value),
    ) -> villa::Result<Result<Value, Value>> {
        let id = self.next;
        self.next += 1;
        let line = json!({"id": id, "method": method, "params": params}).to_string();
        self.writer
            .write_all(format!("{line}\n").as_bytes())
            .map_err(|e| villa::Error::io(e.to_string()))?;
        loop {
            let text = wait.line(&mut self.reader)?;
            let v: Value =
                serde_json::from_str(&text).map_err(|e| villa::Error::invalid(e.to_string()))?;
            if v["id"] != id {
                if let Some(name) = v["event"].as_str() {
                    keep(name.to_string(), v["data"].clone());
                }
                continue;
            }
            if let Some(e) = v.get("error") {
                return Ok(Err(e.clone()));
            }
            return Ok(Ok(v["result"].clone()));
        }
    }
}

/// Whether a hub is still there, read from the control socket CTL (a thread of its own owns it while the hub's runtime is
/// blocked): only a hub that is gone ends a wait. Gone is a socket file that is missing or that nobody listens on (the
/// process ended). A hub that answers late, closes a client when it is at its limit of clients, or says that a beat is
/// stalled is still there: its supervisor ends a stalled hub, and the end closes the connection that waits, which ends
/// that call at once ([`Wait`]).
pub(crate) fn hub_listens(b: &saman::Blocking, ctl: &Path) -> bool {
    match trusted(b, ctl) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
        _ => {}
    }
    match eitri::socket::connect_unix(b, ctl) {
        Err(e) => !matches!(
            e.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
        ),
        Ok(_) => true,
    }
}

/// A connection whose every call waits for its answer for as long as the hub is there ([`hub_listens`], as ALIVE,
/// asked after each SLICE with no line), never for a deadline: a busy hub answers late, and a late answer is still the
/// answer. A hub that is gone ends the call as [`villa::Kind::Unavailable`]. A command that follows a job or a check
/// holds one of these, so no clock decides its result.
pub struct Patient<'a> {
    client: Client,
    slice: Duration,
    alive: &'a mut dyn FnMut() -> bool,
}

impl<'a> Patient<'a> {
    pub fn new(client: Client, slice: Duration, alive: &'a mut dyn FnMut() -> bool) -> Self {
        Patient {
            client,
            slice,
            alive,
        }
    }

    /// METHOD with PARAMS: the result, or the error as "code: message".
    pub fn call(&mut self, method: &str, params: Value) -> villa::Result<Value> {
        self.call_keeping(method, params, &mut |_, _| {})
    }

    /// [`Patient::call`], where each event that comes before the answer goes to KEEP.
    pub fn call_keeping(
        &mut self,
        method: &str,
        params: Value,
        keep: &mut dyn FnMut(String, Value),
    ) -> villa::Result<Value> {
        let mut wait = Wait::While {
            slice: self.slice,
            alive: &mut *self.alive,
        };
        self.client.call_waiting(method, params, &mut wait, keep)
    }

    /// [`Client::follow_process`], waited for as long as the hub is there.
    pub(crate) fn follow_process(
        &mut self,
        method: &str,
        also: &[&str],
    ) -> villa::Result<Option<Process>> {
        let mut wait = Wait::While {
            slice: self.slice,
            alive: &mut *self.alive,
        };
        self.client.follow_process(method, also, &mut wait)
    }

    /// [`Client::still`], waited for as long as the hub is there.
    pub(crate) fn still(
        &mut self,
        process: Process,
        keep: &mut dyn FnMut(String, Value),
    ) -> villa::Result<()> {
        let mut wait = Wait::While {
            slice: self.slice,
            alive: &mut *self.alive,
        };
        self.client.still(process, &mut wait, keep)
    }

    /// The next event the hub sends; none when WITHIN passes without one (that is not a verdict on the hub: the next
    /// call asks its watchdog).
    pub fn event(&mut self, within: Duration) -> villa::Result<Option<(String, Value)>> {
        self.client.event(within)
    }

    /// CLIENT is the connection from now on: a hub that was restarted is a new connection, and what the old one held (a
    /// subscription) is made again by the caller.
    pub fn replace(&mut self, client: Client) {
        self.client = client;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::BufRead;
    use std::os::unix::fs::PermissionsExt;

    /// A service that cannot answer is `unavailable` to a script, not a wrong command; every other error stays
    /// `invalid`.
    #[test]
    fn a_service_that_cannot_answer_has_its_own_kind() {
        let e = hub_error(&json!({"code": "unavailable", "message": "The index service is down."}));
        assert_eq!(e.kind(), villa::Kind::Unavailable, "{e}");
        assert_eq!(e.message(), "unavailable: The index service is down.");
        let e = hub_error(&json!({"code": "not-found", "message": "no such job"}));
        assert_eq!(e.kind(), villa::Kind::Invalid, "{e}");
        assert_eq!(e.message(), "not-found: no such job");
    }

    /// A stub hub on DIR/hub-x.sock: a challenge, then `ping` answers pid 7 and `hello` a proof of PROOF (`None`: the
    /// right one).  Each connection it takes is counted.
    fn stub(
        b: &saman::Blocking,
        dir: &Path,
        proof: Option<&'static str>,
    ) -> (PathBuf, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        stub_late(b, dir, proof, Duration::ZERO)
    }

    /// [`stub`] whose answers to every method but `hello` come DELAY late: a busy hub.
    fn stub_late(
        b: &saman::Blocking,
        dir: &Path,
        proof: Option<&'static str>,
        delay: Duration,
    ) -> (PathBuf, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        stub_with(b, dir, proof, delay, |_| None)
    }

    /// [`stub_late`] that sends the lines of ANSWERS for a request that it knows.
    fn stub_with(
        b: &saman::Blocking,
        dir: &Path,
        proof: Option<&'static str>,
        delay: Duration,
        answers: impl Fn(&Value) -> Option<Vec<Value>> + Send + Sync + 'static,
    ) -> (PathBuf, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        stub_at(b, dir.join("hub-x.sock"), proof, delay, answers)
    }

    /// [`stub_with`] on SOCKET, whose folder is there.
    pub(crate) fn stub_at(
        b: &saman::Blocking,
        socket: PathBuf,
        proof: Option<&'static str>,
        delay: Duration,
        answers: impl Fn(&Value) -> Option<Vec<Value>> + Send + Sync + 'static,
    ) -> (PathBuf, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        let answers = std::sync::Arc::new(answers);
        let cap = "ab".repeat(32);
        eitri::fs::write(b, paths::cap_path(&socket), &cap).unwrap();
        let listener = eitri::socket::listen_unix(b, &socket).unwrap();
        let taken = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = taken.clone();
        saman::spawn_thread("ratatoskr:client", move |_b| {
            for s in listener.incoming().flatten() {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                // a thread per connection: one that stays open must not hold up the accepts behind it
                let cap = cap.clone();
                let answers = answers.clone();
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
                        if let Some(lines) = answers(&v) {
                            for line in lines {
                                annall::done(writeln!(w, "{line}"), "writeln");
                            }
                            continue;
                        }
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
                            // an answer of 2 MiB: over the client's old limit, inside the hub's
                            Some("wide") => json!({"id": v["id"], "result": "y".repeat(2 << 20)}),
                            // an answer over the limit, as a hub of another version may send it
                            Some("big") => {
                                let pad = "x".repeat(runstav::line::MAX_HUB_LINE + 50);
                                annall::done(
                                    writeln!(w, "{{\"id\":{},\"result\":\"{pad}\"}}", v["id"]),
                                    "writeln",
                                );
                                continue;
                            }
                            _ => {
                                stund::real::sleep_blocking(delay);
                                json!({"id": v["id"], "result": {"pid": 7}})
                            }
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

    /// A hub on DIR/hub-x.sock that takes each connection, sends its challenge and then says nothing: a busy hub.
    fn mute(b: &saman::Blocking, dir: &Path) -> PathBuf {
        let socket = dir.join("hub-x.sock");
        eitri::fs::write(b, dir.join("hub-x.cap"), "ab".repeat(32)).unwrap();
        let listener = eitri::socket::listen_unix(b, &socket).unwrap();
        saman::spawn_thread("ratatoskr:client", move |_b| {
            let mut held = Vec::new();
            for s in listener.incoming().flatten() {
                let mut w = s.try_clone().unwrap();
                annall::done(
                    writeln!(
                        w,
                        "{}",
                        json!({"event": "challenge", "data": {"nonce": "c".repeat(32)}})
                    ),
                    "writeln",
                );
                held.push(s);
            }
        })
        .unwrap();
        socket
    }

    /// [14a] (`jobs peaks` sent over the client's 1 MiB and the client reported a parse error) a client reads a line
    /// up to the hub's limit; over it, the call ends with the typed `too-large` error on its id (never a cut line to the
    /// JSON parser), and the same connection answers the next call
    #[test]
    fn a_line_over_the_limit_is_a_too_large_error_and_the_connection_goes_on() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("drgnx");
            eitri::fs::create_dir(b, &dir).unwrap();
            private(b, &dir);
            let (socket, _) = stub(b, &dir, None);
            let mut c = Client::user_at(b, &socket, Duration::from_secs(5)).unwrap();
            let e = c
                .call("big", json!({}), Duration::from_secs(60))
                .unwrap_err();
            assert!(e.message().starts_with("too-large: "), "{e}");
            assert!(
                e.message()
                    .contains(&runstav::line::MAX_HUB_LINE.to_string()),
                "the limit is named: {e}"
            );
            let got = c
                .call("status", json!({}), Duration::from_secs(10))
                .expect("the next call is answered");
            assert_eq!(got["pid"], 7);
        })
        .unwrap();
    }

    /// [14a] a line of the client's own limit before: 2 MiB is read whole now
    #[test]
    fn a_line_between_the_old_and_the_new_limit_is_read() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("drgnx");
            eitri::fs::create_dir(b, &dir).unwrap();
            private(b, &dir);
            let (socket, _) = stub(b, &dir, None);
            let mut c = Client::user_at(b, &socket, Duration::from_secs(5)).unwrap();
            let got = c
                .call("wide", json!({}), Duration::from_secs(30))
                .expect("a 2 MiB answer is read");
            assert_eq!(got.as_str().map(str::len), Some(2 << 20));
        })
        .unwrap();
    }

    /// [D] a hub that took the line and has not answered is silent, which is not absent: a busy hub is up; and a wait
    /// that runs out is the timeout kind, never "invalid"
    #[test]
    fn a_hub_that_says_nothing_is_silent_not_absent() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("drgnx");
            eitri::fs::create_dir(b, &dir).unwrap();
            private(b, &dir);
            let socket = mute(b, &dir);
            assert_eq!(ping(b, &socket, Duration::from_millis(100)), Ping::Silent);
            let e = Client::user_at(b, &socket, Duration::from_millis(100))
                .err()
                .unwrap();
            assert_eq!(e.kind(), villa::Kind::Timeout, "{e:?}");
        })
        .unwrap();
    }

    /// [D] a call that waits "while the hub is alive" keeps waiting for as long as the watchdog says so, and ends as
    /// unavailable when it says not: the slice that ran out decides nothing
    #[test]
    fn a_patient_call_waits_for_the_watchdog_not_for_the_slice() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("drgnx");
            eitri::fs::create_dir(b, &dir).unwrap();
            private(b, &dir);
            let socket = mute(b, &dir);
            let mut looks = 0;
            let mut alive = || {
                looks += 1;
                looks < 3
            };
            let mut wait = Wait::While {
                slice: Duration::from_millis(50),
                alive: &mut alive,
            };
            let e = Client::user_waiting(b, &socket, Duration::from_secs(2), &mut wait)
                .err()
                .unwrap();
            assert_eq!(e.kind(), villa::Kind::Unavailable, "{e:?}");
            assert_eq!(looks, 3, "the watchdog was asked after each slice");
        })
        .unwrap();
    }

    /// [D] a busy hub answers late, and a call that waits while the hub is held alive gets the answer: it is the same
    /// call, on the same hub, that a bounded wait gives up on as a timeout (and a timeout is not a verdict on the hub)
    #[test]
    fn a_late_answer_is_the_answer_for_a_patient_call() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("drgnx");
            eitri::fs::create_dir(b, &dir).unwrap();
            private(b, &dir);
            let (socket, _) = stub_late(b, &dir, None, Duration::from_millis(400));
            let mut c = Client::user_at(b, &socket, Duration::from_secs(5)).unwrap();
            let e = c
                .call("status", json!({}), Duration::from_millis(50))
                .unwrap_err();
            assert_eq!(e.kind(), villa::Kind::Timeout, "{e:?}");
            let mut looks = 0;
            let mut alive = || {
                looks += 1;
                true
            };
            let mut wait = Wait::While {
                slice: Duration::from_millis(50),
                alive: &mut alive,
            };
            // the first call's answer comes now, ahead of the second's: ids tell them apart
            let got = c
                .call_waiting("status", json!({}), &mut wait, &mut |_, _| {})
                .unwrap();
            assert_eq!(got["pid"], 7);
            assert!(looks >= 1, "the watchdog was asked while the call waited");
        })
        .unwrap();
    }

    /// What [`Client::process_of`] says of a jobs service that is in each of STATES in turn, and how often it was listed. The
    /// hub tells of a move only once it is followed.
    fn waited_for(
        states: &'static [(&'static str, Option<&'static str>)],
    ) -> (villa::Result<()>, usize) {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("drgnx");
            eitri::fs::create_dir(b, &dir).unwrap();
            private(b, &dir);
            let listed = std::sync::Arc::new(AtomicUsize::new(0));
            let asked = listed.clone();
            let (socket, _) = stub_with(b, &dir, None, Duration::ZERO, move |v| {
                let moved = json!({"event": "bus/change", "data": {}});
                match v["method"].as_str()? {
                    "services/list" => {
                        let at = asked.fetch_add(1, SeqCst);
                        let (state, why) = states[at.min(states.len() - 1)];
                        let mut entry = json!({"service": "runners", "state": state});
                        if let Some(why) = why {
                            entry["why"] = json!(why);
                        }
                        let answer =
                            json!({"id": v["id"], "result": {"services": [entry], "cursor": null}});
                        // it is followed from the first list on: each later list is before one more move
                        Some(if at == 0 {
                            vec![answer]
                        } else {
                            vec![answer, moved]
                        })
                    }
                    "bus/subscribe" => Some(vec![json!({"id": v["id"], "result": {}}), moved]),
                    _ => None,
                }
            });
            let mut client = Client::user_at(b, &socket, Duration::from_secs(5)).unwrap();
            let mut alive = || true;
            let mut wait = Wait::While {
                slice: Duration::from_millis(50),
                alive: &mut alive,
            };
            let got = client.process_of(Service::Runners, &["jobs"], &mut wait);
            (got.map(drop), listed.load(SeqCst))
        })
        .unwrap()
    }

    /// [C] the command that follows a check when the jobs service ends: it waits on the hub's events while the service comes
    /// back. A service that is down does not come back, so the wait ends with the reason and what the user does
    #[test]
    fn a_patient_command_waits_for_a_service_that_comes_back_and_not_for_one_that_is_down() {
        let (got, listed) = waited_for(&[("backoff", None), ("starting", None), ("running", None)]);
        got.unwrap();
        assert_eq!(listed, 3, "it read the list after each move");

        let why = "it ended too often, and stays down until `drgnx services restart runners`";
        let (got, listed) = waited_for(&[
            ("backoff", None),
            (
                "down",
                Some("it ended too often, and stays down until `drgnx services restart runners`"),
            ),
        ]);
        let e = got.expect_err("nothing starts it but the user");
        assert_eq!(e.kind(), villa::Kind::Unavailable, "{e:?}");
        assert!(e.message().contains(why), "{e:?}");
        assert_eq!(listed, 2);
    }

    /// [D] a hub from before the services has no `services/list` and answers each method itself, so nothing is waited for:
    /// `ratatoskr update` asks such a hub for the green record of a commit. Its other errors stay errors
    #[test]
    fn a_hub_without_services_is_asked_at_once() {
        saman::entry(|b| {
            for (code, message, asked) in [
                ("no-method", "no method services/list", true),
                ("internal", "the store is away", false),
            ] {
                let root = tempfile::tempdir().unwrap();
                let dir = root.path().join("drgnx");
                eitri::fs::create_dir(b, &dir).unwrap();
                private(b, &dir);
                let (socket, _) = stub_with(b, &dir, None, Duration::ZERO, move |v| {
                    let error = json!({"code": code, "message": message});
                    match v["method"].as_str()? {
                        "services/list" => Some(vec![json!({"id": v["id"], "error": error})]),
                        "jobs/green" => {
                            Some(vec![json!({"id": v["id"], "result": {"missing": []}})])
                        }
                        _ => None,
                    }
                });
                let within = Duration::from_secs(5);
                let mut c = Client::user_at(b, &socket, within).unwrap();
                let green = c.call_of_command("jobs/green", json!({}), within);
                let mut wait = Wait::Until(eykt::clock::real_now() + within);
                let process = c.process_of(Service::Runners, &[], &mut wait);
                if !asked {
                    assert!(green.unwrap_err().message().contains(message));
                    assert!(process.unwrap_err().message().contains(message));
                    continue;
                }
                assert_eq!(green.unwrap(), json!({"missing": []}));
                // no process to follow, and that does not change
                let process = process.unwrap();
                assert_eq!(process.pid, None);
                c.still(process, &mut wait, &mut |_, _| {}).unwrap();
            }
        })
        .unwrap();
    }

    /// [D] a service that ended and came back between two looks has the state it had, but another process: whoever follows
    /// what the old one held is told. A move of another service is none for it
    #[test]
    fn a_follower_hears_of_a_new_process_and_not_of_the_same_one() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("drgnx");
            eitri::fs::create_dir(b, &dir).unwrap();
            private(b, &dir);
            let asked = std::sync::atomic::AtomicUsize::new(0);
            let (socket, _) = stub_with(b, &dir, None, Duration::ZERO, move |v| {
                let chunk = json!({"event": "exec/log-chunk", "data": {}});
                match v["method"].as_str()? {
                    "services/list" => {
                        let at = asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let pid = [7, 7, 8][at.min(2)];
                        let entry = json!({"service": "runners", "state": "running", "pid": pid});
                        let answer = json!({"services": [entry], "cursor": null});
                        Some(vec![chunk, json!({"id": v["id"], "result": answer})])
                    }
                    "bus/subscribe" => Some(vec![json!({"id": v["id"], "result": {}})]),
                    _ => None,
                }
            });
            let mut c = Client::user_at(b, &socket, Duration::from_secs(5)).unwrap();
            let mut wait = Wait::Until(eykt::clock::real_now() + Duration::from_secs(5));
            let process = c.process_of(Service::Runners, &[], &mut wait).unwrap();
            let mut kept = vec![];
            let mut keep = |name: String, _: Value| kept.push(name);
            c.still(process, &mut wait, &mut keep).unwrap();
            let e = c.still(process, &mut wait, &mut keep).unwrap_err();
            assert_eq!(e.kind(), villa::Kind::Unavailable, "{e:?}");
            assert_eq!(
                kept,
                ["exec/log-chunk", "exec/log-chunk"],
                "no line is lost"
            );

            let of = |store: &str| json!({"store": store});
            assert!(moves_services("bus/change", &of("services")));
            assert!(!moves_services("bus/change", &of("jobs")));
        })
        .unwrap();
    }

    /// [D] a call of a [`Patient`] on a hub that answers later than any slice (the switch proof run: the hub made
    /// artifacts while `jobs check --wait` asked for the check's state) gets the real answer, not "gave up waiting"
    #[test]
    fn a_patient_connection_gets_the_answer_of_a_hub_busier_than_its_slice() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("drgnx");
            eitri::fs::create_dir(b, &dir).unwrap();
            private(b, &dir);
            let (socket, _) = stub_late(b, &dir, None, Duration::from_millis(400));
            let c = Client::user_at(b, &socket, Duration::from_secs(5)).unwrap();
            let mut looks = 0;
            let mut alive = || {
                looks += 1;
                true
            };
            let mut p = Patient::new(c, Duration::from_millis(50), &mut alive);
            let got = p.call("status", json!({})).unwrap();
            assert_eq!(got["pid"], 7);
            drop(p);
            assert!(looks >= 1, "the watchdog was asked while the call waited");
        })
        .unwrap();
    }

    /// [D] a hub the watchdog no longer holds ends a patient call as unavailable, whatever the slice: not as a timeout
    /// (the check still runs in a hub that comes back, and the message says what to run next)
    #[test]
    fn a_patient_connection_ends_as_unavailable_when_the_hub_is_not_held() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("drgnx");
            eitri::fs::create_dir(b, &dir).unwrap();
            private(b, &dir);
            let (socket, _) = stub_late(b, &dir, None, Duration::from_secs(3));
            let c = Client::user_at(b, &socket, Duration::from_secs(5)).unwrap();
            let mut alive = || false;
            let mut p = Patient::new(c, Duration::from_millis(50), &mut alive);
            let e = p.call("status", json!({})).unwrap_err();
            assert_eq!(e.kind(), villa::Kind::Unavailable, "{e:?}");
        })
        .unwrap();
    }

    /// [D] (the switch proof run of 2026-12-11: `jobs check --wait` ended 75 while the hub lived) only a hub that is gone
    /// ends a wait: a control socket that nobody listens on, or none. A hub that takes no connection (a stalled one, or
    /// one at its limit of clients) is still there; its end is the main connection's end, not a verdict read from `health`.
    #[test]
    fn only_a_gone_hub_fails_the_listen_check() {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path().join("drgnx");
            eitri::fs::create_dir(b, &dir).unwrap();
            private(b, &dir);
            let ctl = dir.join("hub-x.ctl.sock");
            let listener = eitri::socket::listen_unix(b, &ctl).unwrap();
            // a listener that never accepts: its queue takes the connection, the thread is busy or at its limit
            assert!(hub_listens(b, &ctl), "a hub whose control thread is busy");
            // the process ended: the file is left and nobody listens
            drop(listener);
            assert!(!hub_listens(b, &ctl), "a socket file nobody listens on");
            eitri::fs::remove_file(b, &ctl).unwrap();
            assert!(!hub_listens(b, &ctl), "no socket file");
            assert!(
                !hub_listens(b, &root.path().join("gone/hub-x.ctl.sock")),
                "no folder"
            );
        })
        .unwrap();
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

    pub(crate) fn private(b: &saman::Blocking, dir: &Path) {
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
            assert_eq!(ping(b, &socket, Duration::from_secs(2)), Ping::Answered(7));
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
            assert_eq!(ping(b, &socket, Duration::from_secs(2)), Ping::Absent);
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
            assert_eq!(ping(b, &via, Duration::from_secs(2)), Ping::Absent);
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
                assert_eq!(ping(b, &socket, Duration::from_secs(2)), Ping::Absent);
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

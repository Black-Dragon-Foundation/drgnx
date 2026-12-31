//! The terminals (docs/develop/terminal.md): one `drgnx-term` worker per terminal, started in a scope of its own so
//! that it outlives the hub, recorded in `<state>/term/<id>.json`, adopted by the next hub. The hub routes between the
//! editor and the workers: a worker's patches and events go to the connection of the editor session that opened it,
//! the editor's input and acknowledgements to the worker.
//!
//! - [`adopt`]: finding the workers a hub before this one left, and their hellos.
//! - [`life`]: when an editor session is gone and its terminals end.
//! - `start`: a worker's start, its limits, and the end of one that fails.

pub mod adopt;
pub mod life;
pub mod methods;
mod start;
#[cfg(test)]
mod tests;

use crate::origin::Started;
use glugg::proto::{In, Out};
use glugg::registry::{self, Record};
use glugg::scope::{self, Limits};
use serde_json::{Value, json};
use start::Start;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{mpsc, oneshot};

/// How long a program's clipboard read waits for the editor's answer, on the hub's clock: then the hub answers the
/// worker "no" itself (the worker waits for the hub, never on the wall).
pub const CLIPBOARD_WAIT: Duration = Duration::from_secs(30);

/// Where the terminals' events go: the editors' connections.
pub trait Sink: Send + Sync {
    /// EVENT with DATA to connection CONN; false when it took nothing.
    fn send(&self, conn: u64, event: &str, data: Value) -> bool;
}

impl Sink for crate::settings::agents::Editors {
    fn send(&self, conn: u64, event: &str, data: Value) -> bool {
        self.send_to(conn, event, data)
    }
}

/// How a terminal starts.
#[derive(Clone, Debug, Default)]
pub struct Spawn {
    pub cwd: String,
    /// The program and its arguments (none: the user's shell, `$SHELL` else `/bin/sh`).
    pub command: Vec<String>,
    /// The program's whole environment.
    pub env: Vec<(String, String)>,
    pub cols: u16,
    pub rows: u16,
    pub cell_px: (u32, u32),
    /// The rows above the screen the editor keeps.
    pub window: usize,
    /// The editor's display class (`gui`, `tty`).
    pub class: String,
    pub limits: Limits,
    /// The first settings, as `term/config`'s.
    pub config: Vec<(String, Value)>,
    /// Where the editor shows it (`panel`, `editor`).
    pub place: Option<String>,
    /// TRAMP's prefix of a remote terminal's folder.
    pub remote: Option<String>,
    /// The editor holds the rows in Sjá: the patches go on the raw `view-model` line.
    pub rows_in_sja: bool,
    /// [`Record::asked_by_agent`].
    pub asked_by_agent: Option<String>,
}

/// What `term/list` tells of a terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub id: String,
    pub pid: i32,
    pub running: bool,
    pub cwd: String,
    pub title: String,
    /// From a worker of another major protocol (a hub updated since it started).
    pub old: bool,
    /// It draws for the asking session.
    pub mine: bool,
    /// No live connection carries its session.
    pub orphaned: bool,
    /// When it was detached (ms since the epoch).
    pub detached_at: Option<u64>,
    pub command: Vec<String>,
    pub place: Option<String>,
    /// TRAMP's prefix of a remote terminal's folder.
    pub remote: Option<String>,
}

struct Term {
    rec: Record,
    tx: mpsc::UnboundedSender<String>,
    /// The connection the terminal's patches and events go to (none while its session is away).
    owner: Option<u64>,
    old: bool,
    /// The editor holds the view's rows in Sjá (its last `view/env` said so): the patches go on the raw
    /// `view-model` line, as `{view, rows}`.
    rows_in_sja: bool,
}

/// The editor session that a connection carries.
struct Carried {
    session: String,
    /// The hub's events reach the connection: the session's terminals can draw there.
    draws: bool,
}

#[derive(Default)]
struct State {
    terms: HashMap<String, Term>,
    life: life::Life,
    /// Connection → what it carries.
    sessions: HashMap<u64, Carried>,
    next_req: u64,
    /// Request number → the terminal asked and who waits for its answer; a terminal that ends drops its own.
    waiting: HashMap<u64, (String, oneshot::Sender<Out>)>,
    /// Terminal id → who waits for its exit status ([`Terms::wait_exit`]).
    exits: HashMap<String, Vec<oneshot::Sender<Option<i32>>>>,
}

impl State {
    /// Connection CONN carries SESSION; a connection that draws goes on to draw when only its hello comes again.
    fn carry(&mut self, conn: u64, session: &str, draws: bool) {
        let draws = draws || self.sessions.get(&conn).is_some_and(|c| c.draws);
        let session = session.to_owned();
        self.sessions.insert(conn, Carried { session, draws });
    }

    /// Whether a connection carries SESSION.
    fn lives(&self, session: &str) -> bool {
        self.sessions.values().any(|c| c.session == session)
    }

    /// The newest connection of SESSION where terminals can draw.
    fn draws_at(&self, session: &str) -> Option<u64> {
        self.sessions
            .iter()
            .filter(|(_, c)| c.draws && c.session == session)
            .map(|(conn, _)| *conn)
            .max()
    }
}

/// How long a worker that was busy at the hub's start is waited for.
const LATE_HELLO: Duration = Duration::from_secs(600);

#[derive(Default)]
struct Inner {
    dir: OnceLock<PathBuf>,
    sink: OnceLock<Arc<dyn Sink>>,
    /// The hub instance id the patches carry.
    hub: OnceLock<u64>,
    state: Mutex<State>,
    /// Held over each write of a record of the table: each write is of the newest record, so two that overlap cannot
    /// land in the wrong order.
    keeping: OnceLock<saman::Serial>,
    /// Told when a session's grace begins (`life.closed`): [`Terms::watch_sessions`] then waits to its end. The one
    /// writer of the grace's state is `life`; this only says that it moved.
    grace_began: Arc<tokio::sync::Notify>,
    /// Each worker's process (pid and start time) with what is kept of the agents: an index of the records and of the
    /// marks beside them, filled as soon as a worker's process is there, for the walk of [`crate::origin`].
    started: Mutex<HashMap<(i32, u64), Started>>,
    /// [test] Runs once inside [`Terms::keep`], between its read of the table and its write: a test sends the second
    /// writer there.
    #[cfg(test)]
    between: Mutex<Option<Between>>,
}

#[cfg(test)]
type Between = Box<dyn FnOnce(&saman::Blocking) + Send>;

/// The hub's terminals.
#[derive(Clone, Default)]
pub struct Terms {
    inner: Arc<Inner>,
}

fn lock(m: &Mutex<State>) -> MutexGuard<'_, State> {
    saman::lock(m)
}

fn new_id() -> String {
    let mut b = [0u8; 6];
    annall::done(getrandom::fill(&mut b), "getrandom::fill");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The `drgnx-term` binary: `DRGNX_TERM_BIN`, else beside the hub's binary (in the hub's own unit tests, in the test
/// build's profile folder: [`skuld::workspace_bin`]).
pub fn worker_bin() -> PathBuf {
    #[cfg(test)]
    return skuld::workspace_bin("drgnx-term", None, Some("DRGNX_TERM_BIN"));
    #[cfg(not(test))]
    {
        if let Some(p) = stig::var_os("DRGNX_TERM_BIN") {
            return PathBuf::from(p);
        }
        std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(Path::to_path_buf))
            .unwrap_or_default()
            .join("drgnx-term")
    }
}

impl Terms {
    /// Serve terminals from DIR (`<state>/term`) with events to SINK, patches stamped with HUB, and adopt the workers a
    /// hub before this one left. Runs inside a tokio runtime; a second call changes nothing.
    pub async fn open(&self, dir: PathBuf, sink: Arc<dyn Sink>, hub: u64) {
        self.open_within(dir, sink, hub, start::START_WITHIN).await;
    }

    /// [`Terms::open`], where a worker whose start no hub finished has LIMIT to say its hello.
    async fn open_within(&self, dir: PathBuf, sink: Arc<dyn Sink>, hub: u64, limit: Duration) {
        // 0700 (a wider one from before is narrowed); another user's is refused: nothing in it is adopted. The records
        // are read before this hub can start a terminal: each is one that a hub before it left
        let made = dir.clone();
        let left = crate::clock::blocking(move |b| {
            runstav::paths::private_dir(b, &made)
                .map(|()| registry::read_all(b, &made))
                .map_err(|e| e.to_string())
        })
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
        if self.inner.dir.set(dir).is_err() {
            return;
        }
        annall::done(self.inner.sink.set(sink), "mod");
        annall::done(self.inner.hub.set(hub), "mod");
        match left {
            Ok(recs) => self.adopt(recs, limit).await,
            Err(e) => tracing::warn!(error = %e, "terminals: their folder is not private"),
        }
        let weak = Arc::downgrade(&self.inner);
        crate::clock::spawn("term:sessions", Terms::watch_sessions(weak));
    }

    fn dir(&self) -> Option<&Path> {
        self.inner.dir.get().map(PathBuf::as_path)
    }

    fn send_event(&self, conn: Option<u64>, event: &str, data: Value) {
        if let (Some(c), Some(s)) = (conn, self.inner.sink.get()) {
            s.send(c, event, data);
        }
    }

    /// Start a terminal for the editor session SESSION on connection CONN; its view is `term:<id>`. With a user
    /// systemd the worker runs in its own scope.
    pub async fn spawn(
        &self,
        conn: u64,
        session: Option<String>,
        s: Spawn,
    ) -> villa::Result<Record> {
        let systemd = crate::clock::blocking(crate::exec::unit::systemd_user).await?;
        self.spawn_as(conn, session, s, systemd).await
    }

    /// [`Terms::spawn`], in a scope or not (SYSTEMD).
    pub async fn spawn_as(
        &self,
        conn: u64,
        session: Option<String>,
        s: Spawn,
        systemd: bool,
    ) -> villa::Result<Record> {
        self.spawn_from(conn, session, s, systemd, &Start::default())
            .await
    }

    /// [`Terms::spawn_as`] with a worker that starts as HOW says.
    async fn spawn_from(
        &self,
        conn: u64,
        session: Option<String>,
        s: Spawn,
        systemd: bool,
        how: &Start,
    ) -> villa::Result<Record> {
        let dir = self
            .dir()
            .ok_or_else(|| villa::Error::invalid("terminals: the store is not open yet"))?
            .to_path_buf();
        // 0700, made so, or refused when another user's: the workers' sockets and records are in it
        let made = dir.clone();
        crate::clock::blocking(move |b| runstav::paths::private_dir(b, &made))
            .await?
            .map_err(|e| villa::Error::invalid(format!("terminals: {e}")))?;
        let id = new_id();
        let socket = dir.join(format!("{id}.sock"));
        let mut command = s.command.clone();
        if command.is_empty() {
            command.push(
                s.env
                    .iter()
                    .find(|(k, _)| k == "SHELL")
                    .map(|(_, v)| v.clone())
                    .unwrap_or_else(|| "/bin/sh".into()),
            );
        }
        let mut worker = vec![
            how.bin.to_string_lossy().into_owned(),
            "--socket".into(),
            socket.to_string_lossy().into_owned(),
            "--cols".into(),
            s.cols.max(1).to_string(),
            "--rows".into(),
            s.rows.max(1).to_string(),
            "--cell".into(),
            format!("{},{}", s.cell_px.0, s.cell_px.1),
            "--window".into(),
            s.window.to_string(),
            "--dir".into(),
            s.cwd.clone(),
            "--".into(),
        ];
        worker.extend(command.iter().cloned());
        let (program, args) = scope::command(&id, &worker, systemd, &s.limits);
        let log = eitri::create_exclusive_async(&dir.join(format!("{id}.log")), 0o666)
            .await
            .map_err(std::io::Error::from)
            .map_err(|e| villa::Error::io(e.to_string()))?;
        let mut cmd = crate::proc::Command::new(&program);
        cmd.args(&args)
            .env_clear()
            .envs(s.env.iter().map(|(k, v)| (k, v)))
            // its own session: the hub's signals and its process group never reach it
            .new_session();
        if systemd {
            // systemd-run reaches the user manager through these
            for k in [stig::SYSTEM_RUNTIME_VAR, "DBUS_SESSION_BUS_ADDRESS"] {
                if !s.env.iter().any(|(n, _)| n == k)
                    && let Some(v) = stig::var_os(k)
                {
                    cmd.env(k, v);
                }
            }
        }
        let begun = crate::clock::real_now();
        let rec = Record {
            id: id.clone(),
            unit: systemd.then(|| scope::unit_name(&id)),
            // the process's own, once it is there
            pid: 0,
            start_time: 0,
            shell_pid: None,
            socket: socket.clone(),
            view: format!("term:{id}"),
            class: s.class.clone(),
            cwd: s.cwd.clone(),
            session: session.clone(),
            detached_at: None,
            command: command.clone(),
            place: s.place.clone(),
            remote: s.remote.clone(),
            config: s.config.clone(),
            asked_by_agent: s.asked_by_agent.clone(),
        };
        let terms = self.clone();
        // the process and its record in one step, which runs to its end also when this call is dropped (the hub stops):
        // the next hub finds each worker that runs
        let to = dir.clone();
        let (mut child, mut rec, recorded) = crate::clock::blocking(move |b| {
            let child = cmd.spawn(
                b,
                crate::proc::Io::Null,
                crate::proc::Io::Null,
                crate::proc::Io::file(log),
            )?;
            let mut rec = rec;
            rec.pid = child.id() as i32;
            rec.start_time = draugr::start_time(b, rec.pid).unwrap_or(0);
            terms.note_started(&rec, None);
            let recorded = rec.write(b, &to);
            Ok::<_, std::io::Error>((child, rec, recorded))
        })
        .await?
        .map_err(|e| villa::Error::invalid(format!("{program}: {e}")))?;
        // reaped by a thread of its own while this hub lives; after a restart, by init. A start still waiting hears of it
        let (tell_end, ended) = oneshot::channel();
        saman::spawn_thread("ratatoskr:mod", move |_b| {
            saman::delivered(tell_end.send(child.wait().ok()), "a worker's end");
        })
        .unwrap();
        // the worker binds its socket once it runs
        let started = match recorded {
            Ok(()) => {
                let ended = async { ended.await.ok().flatten() };
                adopt::connect_started(&socket, ended, how.limit).await
            }
            Err(e) => Err(adopt::Failed::Io(e)),
        };
        let took = begun.elapsed();
        let (r, mut w, hello) = match started {
            Ok(c) => {
                if took >= how.slow {
                    tracing::warn!(id, took_ms = took.as_millis(), "a terminal started slowly");
                }
                c
            }
            Err(e) => {
                let secrets: Vec<String> =
                    s.env.into_iter().map(|(_, v)| v).chain(command).collect();
                let last = start::last_line(&dir.join(format!("{id}.log")), &secrets).await;
                let why = start::told(&e, how.limit, last.as_deref());
                tracing::warn!(id, took_ms = took.as_millis(), "{why}");
                // the answer does not wait for the worker's end: the connection has waited long enough
                crate::clock::spawn("term:end-start", start::end(dir, rec));
                return Err(villa::Error::invalid(why));
            }
        };
        start::first_settings(&mut w, &mut rec, &hello).await;
        rec.shell_pid = Some(hello.shell_pid);
        let (written, to) = (rec.clone(), dir.clone());
        annall::done(
            saman::blocking::FS
                .run("write", move |b2| written.write(b2, &to))
                .await?,
            "mod",
        );
        if let Some(sess) = &session {
            lock(&self.inner.state).carry(conn, sess, true);
        }
        self.serve(rec.clone(), r, w, Some(conn), hello.old());
        if let Some(t) = lock(&self.inner.state).terms.get_mut(&id) {
            t.rows_in_sja = s.rows_in_sja;
        }
        self.attach(&id);
        Ok(rec)
    }

    /// Start serving the worker of REC on its connection.
    fn serve(
        &self,
        rec: Record,
        r: BufReader<OwnedReadHalf>,
        mut w: OwnedWriteHalf,
        owner: Option<u64>,
        old: bool,
    ) {
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let id = rec.id.clone();
        lock(&self.inner.state).terms.insert(
            id.clone(),
            Term {
                rec,
                tx,
                owner,
                old,
                rows_in_sja: false,
            },
        );
        crate::clock::spawn("term:write", async move {
            while let Some(line) = rx.recv().await {
                if w.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
            }
        });
        let weak = Arc::downgrade(&self.inner);
        crate::clock::spawn("term:read", Terms::read(weak, id, r));
    }

    async fn read(weak: Weak<Inner>, id: String, mut r: BufReader<OwnedReadHalf>) {
        let mut line = String::new();
        loop {
            line.clear();
            let n = r.read_line(&mut line).await.unwrap_or(0);
            let Some(inner) = weak.upgrade() else { return };
            let t = Terms { inner };
            if n == 0 {
                // the worker went away without saying how the program ended
                t.ended(&id, json!({"id": id, "code": null, "signal": null}))
                    .await;
                return;
            }
            let Ok(out) = serde_json::from_str::<Out>(&line) else {
                continue;
            };
            if let Some(data) = t.on_line(&id, out) {
                t.ended(&id, data).await;
                return;
            }
        }
    }

    /// A line from worker ID; the data of its `term/exit` when it ended (then [`Terms::ended`] closes it).
    fn on_line(&self, id: &str, out: Out) -> Option<Value> {
        let (owner, rows_in_sja) = lock(&self.inner.state)
            .terms
            .get(id)
            .map_or((None, false), |t| (t.owner, t.rows_in_sja));
        let ev = |name: &str, mut data: Value| {
            data["id"] = json!(id);
            self.send_event(owner, name, data);
        };
        match out {
            Out::Patch { patch } if rows_in_sja => self.send_event(
                owner,
                "view-model",
                json!({"view": patch.view.clone(), "rows": patch}),
            ),
            Out::Patch { patch } => self.send_event(owner, "view-patch", json!(patch)),
            Out::Model { model } => self.send_event(owner, "view-model", model),
            Out::Title { title } => ev("term/title", json!({"title": title})),
            Out::Cwd { cwd } => {
                if let Some(t) = lock(&self.inner.state).terms.get_mut(id) {
                    t.rec.cwd = cwd.clone();
                }
                ev("term/cwd", json!({"cwd": cwd}));
            }
            Out::Bell => ev("term/bell", json!({})),
            Out::Notify { title, body } => ev("term/notify", json!({"title": title, "body": body})),
            Out::Progress { state, value } => {
                ev("term/progress", json!({"state": state, "value": value}))
            }
            Out::ClipboardWrite {
                primary,
                mime,
                data,
            } => ev(
                "term/clipboard-write",
                json!({"primary": primary, "mime": mime, "data": data}),
            ),
            Out::ClipboardRead { req, primary } => {
                ev(
                    "term/clipboard-read",
                    json!({"req": req, "primary": primary}),
                );
                // unanswered by then, the read is denied: the worker takes the first answer for REQ, the editor's or
                // this one, and drops the other
                let weak = Arc::downgrade(&self.inner);
                let id = id.to_owned();
                crate::clock::spawn("term:clipboard-wait", async move {
                    crate::clock::sleep(CLIPBOARD_WAIT).await;
                    if let Some(inner) = weak.upgrade() {
                        Terms { inner }.send(&id, &In::ClipboardReply { req, text: None });
                    }
                });
            }
            Out::Prompt { kind, exit } => {
                // kind 4: a command ended (OSC 133 D)
                if kind == 4 && exit.is_some() {
                    self.exited(id, exit);
                }
                ev("term/prompt", json!({"kind": kind, "exit": exit}))
            }
            Out::Status { req, .. } | Out::Answer { req, .. } => {
                if let Some((_, w)) = lock(&self.inner.state).waiting.remove(&req) {
                    annall::done(w.send(out), "w send");
                }
            }
            Out::Hello { proto, .. } => {
                if let Some(t) = lock(&self.inner.state).terms.get_mut(id) {
                    t.old = proto.0 != glugg::proto::PROTO.0;
                }
            }
            Out::Exit { code, signal } => {
                self.exited(id, code.or(signal.map(|s| 128 + s)));
                return Some(json!({"id": id, "code": code, "signal": signal}));
            }
        }
        None
    }

    /// Terminal ID ended: `term/exit` to its editor, its record and socket gone.
    async fn ended(&self, id: &str, data: Value) {
        let t = {
            let mut st = lock(&self.inner.state);
            // anyone still waiting hears none: for its exit status, or for an answer it will never give (a wait on
            // the hub's clock, which stands still while a test's request is served, would hold that request)
            st.exits.remove(id);
            st.waiting.retain(|_, (of, _)| of != id);
            st.terms.remove(id)
        };
        let Some(t) = t else { return };
        self.send_event(t.owner, "term/exit", data);
        if let Some(dir) = self.dir() {
            let (dir, id, socket) = (dir.to_path_buf(), id.to_owned(), t.rec.socket.clone());
            annall::done(
                crate::clock::blocking(move |b| {
                    Record::remove(b, &dir, &id);
                    annall::done(eitri::fs::remove_file(b, &socket), "std::fs::remove_file");
                })
                .await,
                "mod",
            );
        }
    }

    /// Send MSG to worker ID; false when there is no such terminal (or it is from before the update and MSG is not
    /// `close`).
    pub fn send(&self, id: &str, msg: &In) -> bool {
        let st = lock(&self.inner.state);
        let Some(t) = st.terms.get(id) else {
            return false;
        };
        if t.old && !matches!(msg, In::Close { .. }) {
            return false;
        }
        let Ok(mut line) = serde_json::to_string(msg) else {
            return false;
        };
        line.push('\n');
        t.tx.send(line).is_ok()
    }

    /// The editor's `view/env` of terminal ID: its EPOCH goes to the worker, and whether the editor holds the rows in
    /// Sjá (ROWS_IN_SJA) says how the patches go out. False when there is no such terminal.
    pub fn env(&self, id: &str, epoch: u64, rows_in_sja: bool) -> bool {
        if let Some(t) = lock(&self.inner.state).terms.get_mut(id) {
            t.rows_in_sja = rows_in_sja;
        }
        self.send(id, &In::Env { env_epoch: epoch })
    }

    /// Terminal ID draws for its view again: the next patch is a reset.
    fn attach(&self, id: &str) {
        let (view, class) = {
            let st = lock(&self.inner.state);
            let Some(t) = st.terms.get(id) else { return };
            (t.rec.view.clone(), t.rec.class.clone())
        };
        let hub = self.inner.hub.get().copied().unwrap_or(0);
        self.send(
            id,
            &In::Attach {
                view,
                class,
                hub,
                env_epoch: 0,
            },
        );
    }

    /// Adopt the workers of LEFT, the records that a hub before this one wrote (at the hub's start). One whose start no hub
    /// finished has LIMIT to say its hello.
    async fn adopt(&self, left: Vec<Record>, limit: Duration) {
        let Some(dir) = self.dir().map(Path::to_path_buf) else {
            return;
        };
        // each worker asked whether it runs (systemd, /proc): on a blocking thread; a gone one's record and socket go
        // there too
        let at = dir.clone();
        let live = crate::clock::blocking(move |b| {
            let mut live = Vec::new();
            for rec in left {
                if adopt::alive(b, &rec) {
                    live.push(rec);
                    continue;
                }
                tracing::info!(id = %rec.id, "terminal gone while no hub ran: its record goes");
                Record::remove(b, &at, &rec.id);
                glugg::removed(
                    eitri::fs::remove_file(b, &rec.socket),
                    "a gone terminal's socket",
                );
            }
            live
        })
        .await
        .unwrap_or_default();
        for rec in live {
            let (of, at) = (rec.id.clone(), dir.clone());
            let typed = crate::clock::blocking(move |b| registry::typed_by(b, &at, &of))
                .await
                // not known: the terminal counts as typed into
                .unwrap_or_else(|_| Some(String::new()));
            self.note_started(&rec, typed);
            if rec.shell_pid.is_none() {
                // the hub before this one ended in the middle of the start; the others do not wait for it
                let (terms, dir) = (self.clone(), dir.clone());
                crate::clock::spawn("term:adopt-start", async move {
                    terms.adopt_start(dir, rec, limit).await;
                });
                continue;
            }
            match adopt::connect(&rec.socket, limit.min(Duration::from_secs(5))).await {
                Ok((r, w, hello)) => self.adopted(rec, r, w, &hello),
                // a worker that is busy says its hello later: its program runs, so the terminal is listed then
                Err(e) => {
                    tracing::warn!(id = %rec.id, error = %e, "terminal not adopted yet");
                    let terms = self.clone();
                    crate::clock::spawn("term:adopt-late", async move {
                        terms.adopt_late(rec).await;
                    });
                }
            }
        }
    }

    /// REC's worker did not say its hello at once: it is waited for, for as long as [`LATE_HELLO`].
    async fn adopt_late(&self, rec: Record) {
        match adopt::connect(&rec.socket, LATE_HELLO).await {
            Ok((r, w, hello)) => self.adopted(rec, r, w, &hello),
            Err(e) => tracing::warn!(id = %rec.id, error = %e, "terminal not adopted"),
        }
    }

    /// Write the record of terminal ID as the table holds it now; nothing for one that the table has no more.
    fn keep(&self, b: &saman::Blocking, id: &str) {
        let Some(dir) = self.dir() else { return };
        let _turn = self.inner.keeping.get_or_init(saman::Serial::new).enter(b);
        let rec = lock(&self.inner.state).terms.get(id).map(|t| t.rec.clone());
        #[cfg(test)]
        if let Some(f) = saman::lock(&self.inner.between).take() {
            f(b);
        }
        if let Some(rec) = rec {
            annall::done(rec.write(b, dir), "a terminal's record");
        }
    }

    /// The start of REC's worker, from where the hub before this one left it: the worker may still come to serve, and has
    /// LIMIT for it, as at a start. One that ended, or that does not serve by then, ends with its record in DIR: nobody
    /// knows it but this hub.
    async fn adopt_start(&self, dir: PathBuf, mut rec: Record, limit: Duration) {
        match adopt::connect_started(&rec.socket, adopt::ended(&rec), limit).await {
            Ok((r, mut w, hello)) => {
                start::first_settings(&mut w, &mut rec, &hello).await;
                rec.shell_pid = Some(hello.shell_pid);
                let written = rec.clone();
                annall::done(
                    crate::clock::blocking(move |b| written.write(b, &dir))
                        .await
                        .and_then(|done| Ok(done?)),
                    "the record of an adopted worker",
                );
                self.adopted(rec, r, w, &hello);
            }
            Err(e) => {
                tracing::warn!(id = %rec.id, "{}; its hub ended before", start::told(&e, limit, None));
                start::end(dir, rec).await;
            }
        }
    }

    /// Serve the worker of REC, adopted with HELLO: it draws from a reset where its session is subscribed, else nowhere
    /// until that session subscribes ([`Terms::hello`]); a detached one waits for a term/attach, however long. A session
    /// with no connection has its grace from now.
    fn adopted(
        &self,
        rec: Record,
        r: BufReader<OwnedReadHalf>,
        w: OwnedWriteHalf,
        hello: &adopt::Hello,
    ) {
        if hello.old() {
            tracing::warn!(id = %rec.id, proto = ?hello.proto, "terminal from before the update");
        }
        let session = rec.session.clone().filter(|_| rec.detached_at.is_none());
        let id = rec.id.clone();
        self.serve(rec, r, w, None, hello.old());
        let Some(session) = session else { return };
        let mut st = lock(&self.inner.state);
        if !st.lives(&session) {
            st.life.closed(&session, mono_ms());
            self.inner.grace_began.notify_one();
        }
        // the session subscribed before this: nothing else says that its terminal draws there. One that subscribed since
        // the serve has it already
        let at = st.draws_at(&session);
        let drawn = match st.terms.get_mut(&id) {
            Some(t) if t.owner.is_none() && at.is_some() => {
                t.owner = at;
                true
            }
            _ => false,
        };
        drop(st);
        if drawn {
            self.attach(&id);
        }
    }

    /// Connection CONN said hello as editor session SESSION: the session lives (its grace ends); its terminals stay
    /// where they draw until a connection of it subscribes ([`Terms::hello`]).
    pub fn note_session(&self, conn: u64, session: &str) {
        let mut st = lock(&self.inner.state);
        st.life.hello(session);
        st.carry(conn, session, false);
    }

    /// Connection CONN, subscribed, carries editor session SESSION: its terminals draw there again (a reset each), the
    /// ones detached after its grace too.
    pub fn hello(&self, b: &saman::Blocking, conn: u64, session: &str) {
        let (ids, back): (Vec<String>, Vec<Record>) = {
            let mut st = lock(&self.inner.state);
            st.life.hello(session);
            st.carry(conn, session, true);
            let mut back = Vec::new();
            let ids = st
                .terms
                .iter_mut()
                .filter(|(_, t)| t.rec.session.as_deref() == Some(session))
                .map(|(id, t)| {
                    t.owner = Some(conn);
                    if t.rec.detached_at.take().is_some() {
                        back.push(t.rec.clone());
                    }
                    id.clone()
                })
                .collect();
            (ids, back)
        };
        for rec in back {
            self.keep(b, &rec.id);
        }
        for id in ids {
            self.attach(&id);
        }
    }

    /// Take terminal `ask.id` into connection CONN's session at `ask.cols` × `ask.rows` cells of `ask.cell_px`
    /// (`term/attach`): only one that is orphaned, detached or already this session's; it draws here from a reset and
    /// its program redraws.
    pub fn attach_to(
        &self,
        b: &saman::Blocking,
        conn: u64,
        ask: &runstav::methods::term::TermAttach,
    ) -> villa::Result<Record> {
        let runstav::methods::term::TermAttach {
            id,
            cols,
            rows,
            cell_px,
            rows_in_sja,
        } = ask;
        let (id, cols, rows, cell_px, rows_in_sja) =
            (id.as_str(), *cols, *rows, *cell_px, *rows_in_sja);
        let rec = {
            let mut st = lock(&self.inner.state);
            let carried = st.sessions.get(&conn).map(|c| c.session.clone());
            let session = carried
                .ok_or_else(|| villa::Error::invalid("this connection named no editor session"))?;
            let t = st
                .terms
                .get(id)
                .ok_or_else(|| villa::Error::invalid(format!("no terminal {id}")))?;
            if t.old {
                return Err(villa::Error::invalid(format!(
                    "terminal {id} is from before an update: it can only be closed"
                )));
            }
            if let Some(s) = t.rec.session.as_deref()
                && t.rec.detached_at.is_none()
                && s != session
                && st.lives(s)
            {
                return Err(villa::Error::invalid(format!(
                    "terminal {id} is open in another editor"
                )));
            }
            let t = st.terms.get_mut(id).expect("just found");
            t.rec.session = Some(session);
            t.rec.detached_at = None;
            t.owner = Some(conn);
            t.rows_in_sja = rows_in_sja;
            t.rec.clone()
        };
        if let Some(dir) = self.dir() {
            annall::done(rec.write(b, dir), "mod");
        }
        self.send(
            id,
            &In::Resize {
                cols: cols.max(1),
                rows: rows.max(1),
                cell_px,
                redraw: true,
            },
        );
        self.attach(id);
        Ok(rec)
    }

    /// Connection CONN is gone at NOW_MS: its terminals draw nowhere (their workers are told); its session's grace
    /// starts.
    pub fn gone_at(&self, conn: u64, now_ms: u64) {
        let mut st = lock(&self.inner.state);
        let session = st.sessions.remove(&conn).map(|c| c.session);
        let mut left = Vec::new();
        for t in st.terms.values_mut() {
            if t.owner == Some(conn) {
                t.owner = None;
                left.push(t.rec.id.clone());
            }
        }
        for id in &left {
            if let Some(t) = st.terms.get(id)
                && !t.old
            {
                annall::done(
                    t.tx.send(serde_json::to_string(&In::Detach).unwrap_or_default() + "\n"),
                    "tx send",
                );
            }
        }
        if let Some(s) = session
            && !st.lives(&s)
            && st
                .terms
                .values()
                .any(|t| t.rec.session.as_deref() == Some(s.as_str()))
        {
            st.life.closed(&s, now_ms);
            self.inner.grace_began.notify_one();
        }
    }

    /// Connection CONN is gone.
    pub fn gone(&self, conn: u64) {
        self.gone_at(conn, mono_ms());
    }

    /// Detach the terminals of the sessions gone at NOW_MS: they run on (until their worker's `detached-keep`).
    pub fn tick(&self, b: &saman::Blocking, now_ms: u64) {
        let gone = lock(&self.inner.state).life.due(now_ms);
        for s in gone {
            let ids: Vec<String> = {
                let mut st = lock(&self.inner.state);
                let at = epoch_ms();
                st.terms
                    .iter_mut()
                    .filter(|(_, t)| {
                        t.rec.session.as_deref() == Some(s.as_str()) && t.rec.detached_at.is_none()
                    })
                    .map(|(id, t)| {
                        t.rec.detached_at = Some(at);
                        id.clone()
                    })
                    .collect()
            };
            tracing::info!(session = %s, terminals = ids.len(), "editor session gone: its terminals detach");
            self.detached(b, ids, &s);
        }
    }

    /// Terminals IDS were just detached from session FROM: their records say so, their workers know, and every other
    /// live session hears `term/detached`.
    fn detached(&self, b: &saman::Blocking, mut ids: Vec<String>, from: &str) {
        if ids.is_empty() {
            return;
        }
        ids.sort();
        let (recs, conns): (Vec<Record>, Vec<u64>) = {
            let st = lock(&self.inner.state);
            let recs = ids
                .iter()
                .filter_map(|id| st.terms.get(id).map(|t| t.rec.clone()))
                .collect();
            let mut conns: Vec<u64> = st
                .sessions
                .iter()
                .filter(|(_, c)| c.session != from)
                .map(|(c, _)| *c)
                .collect();
            conns.sort();
            (recs, conns)
        };
        for rec in &recs {
            self.keep(b, &rec.id);
        }
        for id in &ids {
            self.send(id, &In::Detach);
        }
        for c in conns {
            self.send_event(Some(c), "term/detached", json!({"ids": ids}));
        }
    }

    /// Editor session SESSION quits (`term/session-end`): its terminals in KEEP detach and run on, the others end now;
    /// how many end.
    pub fn end_session(&self, b: &saman::Blocking, session: &str, keep: &[String]) -> u32 {
        let (ends, kept): (Vec<String>, Vec<String>) = {
            let mut st = lock(&self.inner.state);
            let at = epoch_ms();
            let mut ends = Vec::new();
            let mut kept = Vec::new();
            for (id, t) in st.terms.iter_mut() {
                if t.rec.session.as_deref() != Some(session) {
                    continue;
                }
                if keep.contains(id) {
                    t.rec.session = None;
                    t.rec.detached_at = Some(at);
                    t.owner = None;
                    kept.push(id.clone());
                } else {
                    ends.push(id.clone());
                }
            }
            (ends, kept)
        };
        self.detached(b, kept, session);
        let mut n = 0;
        for id in ends {
            n += u32::from(self.send(&id, &In::Close { signal: None }));
        }
        n
    }

    /// Detach the terminals of an editor session when its grace ends: wait for a grace to begin, then once for the end of
    /// the earliest one. No look on an interval.
    async fn watch_sessions(weak: Weak<Inner>) {
        let (began, mut first) = match weak.upgrade() {
            Some(inner) => (
                inner.grace_began.clone(),
                lock(&inner.state).life.next_due(),
            ),
            None => return,
        };
        loop {
            // a grace begins (or one waits): the wait is to the end of the earliest, then the sessions due are detached
            tokio::select! {
                () = began.notified() => {}
                () = grace_ends(first) => {}
            }
            let Some(inner) = weak.upgrade() else { return };
            first = lock(&inner.state).life.next_due();
            let (terms, now) = (Terms { inner }, mono_ms());
            if first.is_some_and(|due| due > now) {
                continue;
            }
            annall::done(
                saman::blocking::FS
                    .run("terms-tick", move |b| terms.tick(b, now))
                    .await,
                "terms-tick",
            );
        }
    }

    /// Every terminal's status as editor session SESSION sees it, asked of its worker; one that does not answer within
    /// DEADLINE counts as running.
    pub async fn list(&self, deadline: Duration, session: Option<&str>) -> Vec<Status> {
        // the status without the worker's answer, and the answer when asked
        let asks: Vec<(Status, Option<oneshot::Receiver<Out>>)> = {
            let mut st = lock(&self.inner.state);
            let ids: Vec<String> = st.terms.keys().cloned().collect();
            let mut asks = Vec::new();
            for id in ids {
                st.next_req += 1;
                let req = st.next_req;
                let (tx, rx) = oneshot::channel();
                st.waiting.insert(req, (id.clone(), tx));
                let t = &st.terms[&id];
                let line = serde_json::to_string(&In::Status { req }).unwrap_or_default() + "\n";
                let sent = !t.old && t.tx.send(line).is_ok();
                let r = &t.rec;
                let attached = r.detached_at.is_none();
                let of = r.session.as_deref();
                let status = Status {
                    id: id.clone(),
                    pid: r.pid,
                    running: true,
                    cwd: r.cwd.clone(),
                    title: String::new(),
                    old: t.old,
                    mine: attached && of.is_some() && of == session,
                    orphaned: attached && of.is_some_and(|s| !st.lives(s)),
                    detached_at: r.detached_at,
                    command: r.command.clone(),
                    place: r.place.clone(),
                    remote: r.remote.clone(),
                };
                asks.push((status, sent.then_some(rx)));
            }
            asks
        };
        let mut out = Vec::new();
        // one bound for all the workers: ten that hang take no longer than one
        let until = crate::clock::now() + deadline;
        for (mut s, rx) in asks {
            if let Some(rx) = rx {
                // no answer (the worker ended, said something else, or we stopped waiting): the row keeps what the
                // table holds
                // timer: peer-may-vanish — a worker that ended sends no answer; the status ask has a bound
                let left = until.saturating_duration_since(crate::clock::now());
                // timer: peer-may-vanish — a worker that ended sends no answer; the status asks have one bound
                let answered = crate::clock::timeout(left, rx).await;
                if let Ok(Ok(Out::Status {
                    running,
                    cwd,
                    title,
                    ..
                })) = answered
                {
                    (s.running, s.cwd, s.title) = (running, cwd, title);
                }
            }
            out.push(s);
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    /// Ask worker ID (MAKE builds the message from the request number) and wait for its answer within DEADLINE.
    pub async fn ask(
        &self,
        id: &str,
        make: impl FnOnce(u64) -> In,
        deadline: Duration,
    ) -> villa::Result<Out> {
        let (req, rx) = {
            let mut st = lock(&self.inner.state);
            if !st.terms.contains_key(id) {
                return Err(villa::Error::invalid(format!("no terminal {id}")));
            }
            st.next_req += 1;
            let req = st.next_req;
            let (tx, rx) = oneshot::channel();
            st.waiting.insert(req, (id.to_owned(), tx));
            (req, rx)
        };
        if !self.send(id, &make(req)) {
            lock(&self.inner.state).waiting.remove(&req);
            return Err(villa::Error::invalid(format!(
                "terminal {id} takes nothing but close (from before an update)"
            )));
        }
        match crate::clock::timeout(deadline, rx).await {
            Ok(Ok(out)) => Ok(out),
            _ => {
                lock(&self.inner.state).waiting.remove(&req);
                Err(villa::Error::invalid(format!(
                    "terminal {id} did not answer"
                )))
            }
        }
    }

    /// The editor session connection CONN said hello as.
    pub fn session_of(&self, conn: u64) -> Option<String> {
        let st = lock(&self.inner.state);
        st.sessions.get(&conn).map(|c| c.session.clone())
    }

    /// Terminal ID's exit status: the status of the first command end (OSC 133 `D`) with one, or its program's exit
    /// (128 + the signal that ended it), whichever comes first after this call; none when there is no such terminal or
    /// it ends without either.  The wait starts when this is called, not when the future is first polled.
    pub fn wait_exit(&self, id: &str) -> impl Future<Output = Option<i32>> + Send + 'static {
        let rx = {
            let mut st = lock(&self.inner.state);
            st.terms.contains_key(id).then(|| {
                let (tx, rx) = oneshot::channel();
                st.exits.entry(id.to_owned()).or_default().push(tx);
                rx
            })
        };
        async move {
            match rx {
                Some(rx) => rx.await.ok().flatten(),
                None => None,
            }
        }
    }

    /// Terminal ID's exit STATUS to those waiting for it.
    fn exited(&self, id: &str, status: Option<i32>) {
        let waiting = lock(&self.inner.state).exits.remove(id);
        for w in waiting.unwrap_or_default() {
            annall::done(w.send(status), "w send");
        }
    }

    fn note_started(&self, rec: &Record, typed_by: Option<String>) {
        let started = Started {
            asked_by: rec.asked_by_agent.clone(),
            typed_by,
        };
        saman::lock(&self.inner.started).insert((rec.pid, rec.start_time), started);
    }

    /// What is known of the worker whose process is PID, started at START; none: PID is no terminal's worker.
    pub fn started(&self, pid: i32, start: u64) -> Option<Started> {
        saman::lock(&self.inner.started).get(&(pid, start)).cloned()
    }

    /// A program of AGENT is about to write into terminal ID: what runs in it is that agent's from now on, also after
    /// a restart of the hub. Kept before the input goes in; it is never taken back.
    pub async fn typed_into(&self, id: &str, agent: &str) -> villa::Result<()> {
        let Some(rec) = self.record(id) else {
            return Ok(());
        };
        {
            let mut started = saman::lock(&self.inner.started);
            let worker = started.entry((rec.pid, rec.start_time)).or_default();
            if worker.typed_by.is_some() {
                return Ok(());
            }
            worker.typed_by = Some(agent.to_owned());
        }
        let Some(dir) = self.dir().map(Path::to_path_buf) else {
            return Ok(());
        };
        let (id, agent) = (id.to_owned(), agent.to_owned());
        crate::clock::blocking(move |b| registry::keep_typed_by(b, &dir, &id, &agent))
            .await
            .and_then(|done| Ok(done?))
    }

    /// The record of terminal ID.
    pub fn record(&self, id: &str) -> Option<Record> {
        lock(&self.inner.state).terms.get(id).map(|t| t.rec.clone())
    }

    /// Whether terminal ID is from before the update.
    pub fn is_old(&self, id: &str) -> Option<bool> {
        lock(&self.inner.state).terms.get(id).map(|t| t.old)
    }
}

/// Open the hub's terminals (`<state>/term`) and adopt the workers a hub before this one left, in the background.
pub fn start(f: &crate::front::Front) {
    let Some(dirs) = f.dirs.get() else { return };
    let dir = dirs
        .hub
        .parent()
        .map(|p| p.join("term"))
        .unwrap_or_else(|| dirs.hub.join("term"));
    let terms = f.core.terms.clone();
    let sink: Arc<dyn Sink> = f.editors.clone();
    let hub = instance_id();
    crate::clock::spawn("term:open", async move { terms.open(dir, sink, hub).await });
}

/// A random instance id below 2^53, so every JSON reader holds it exactly: on every patch, so a patch of an earlier hub
/// never reads as this one's.
fn instance_id() -> u64 {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).expect("the system's random source");
    u64::from_le_bytes(b) & ((1 << 53) - 1)
}

/// Milliseconds since the epoch (a record's `detached_at` outlives this hub).
fn epoch_ms() -> u64 {
    crate::clock::wall()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Wait until DUE (milliseconds on the hub's clock, [`mono_ms`]), for ever when none: the end of an editor session's
/// grace, which no event announces.
async fn grace_ends(due: Option<u64>) {
    match due {
        // timer: deadline — the grace of a closed editor session ([`life::GRACE_MS`]); its end raises no event
        Some(at) => crate::clock::sleep(Duration::from_millis(at.saturating_sub(mono_ms()))).await,
        None => std::future::pending().await,
    }
}

/// Milliseconds on the hub's clock.
fn mono_ms() -> u64 {
    static START: OnceLock<stund::Instant> = OnceLock::new();
    let start = *START.get_or_init(crate::clock::now);
    crate::clock::now().duration_since(start).as_millis() as u64
}

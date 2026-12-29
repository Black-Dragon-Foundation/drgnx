//! Restart in place: every client is dropped and all compositor state is rebuilt from a profile, as when a
//! compositor crashes and its supervisor starts it again.  The control channel and the session store stay.  The
//! listening socket follows the mode: `keep-socket` is served at once, `hold-socket` stays bound and queues connections
//! in the backlog (as `kwin_wayland_wrapper` does) until `restart_up`, `gone` is closed, its name free, until
//! `restart_up` binds it again.
use crate::state::{Profile, State};
use calloop::ping::Ping;
use calloop::RegistrationToken;
use serde_json::{json, Value};
use smithay::reexports::wayland_server::backend::{ClientId, DisconnectReason, GlobalId};
use smithay::wayland::socket::ListeningSocketSource;
use std::path::PathBuf;
use std::sync::Arc;

/// What a restart needs to remember, and the connection counters.
#[derive(Default)]
pub struct Restart {
    pub socket: String,
    pub profile_dir: PathBuf,
    pub profile: Option<Profile>,
    pub output: (i32, i32, u32),
    pub refresh_mhz: i32,
    /// The listening socket's source; None while it is closed.
    pub token: Option<RegistrationToken>,
    /// The socket is bound and not served until `restart_up`.
    pub held: bool,
    /// The globals the current state created (a restart removes them before it creates its own).
    pub globals: Vec<GlobalId>,
    pub accepted: u64,
    pub count: u64,
    /// Wakes the loop to clean the killed clients up (`main.rs`), and one of them to dispatch for it.
    pub kick: Option<Ping>,
    pub killed: Option<ClientId>,
}

impl Restart {
    pub fn configure(
        &mut self,
        socket: &str,
        profile_path: &std::path::Path,
        profile: Profile,
        output: (i32, i32, u32),
        refresh_mhz: i32,
    ) {
        self.socket = socket.to_string();
        self.profile_dir = profile_path.parent().map(PathBuf::from).unwrap_or_default();
        self.profile = Some(profile);
        self.output = output;
        self.refresh_mhz = refresh_mhz;
    }
}

/// Bind the listening socket and serve it from the event loop.
pub fn listen(state: &mut State) -> villa::Result<()> {
    let source = ListeningSocketSource::with_name(&state.restart.socket)
        .map_err(|e| villa::Error::unavailable("The socket can't be bound.").with_source(e))?;
    let handle = state.handle.clone();
    let token = handle
        .insert_source(source, |stream, _, state| {
            state.restart.accepted += 1;
            let data = state.new_client_data();
            if let Ok(client) = state.display.insert_client(stream, Arc::new(data)) {
                state.note_client_pid(&client);
            }
        })
        .map_err(|e| {
            villa::Error::unavailable("The socket can't be served.").with_detail(e.to_string())
        })?;
    state.restart.token = Some(token);
    Ok(())
}

fn err(msg: impl Into<String>) -> Value {
    crate::control::err(msg)
}

pub fn command(b: &saman::Blocking, state: &mut State, cmd: &str, req: &Value) -> Value {
    match cmd {
        "connections" => {
            let live = saman::lock(&state.clients).len();
            json!({"ok": true, "accepted": state.restart.accepted, "live": live})
        }
        "restart_up" => {
            if let Some(token) = state.restart.token {
                if state.restart.held {
                    if let Err(e) = state.handle.enable(&token) {
                        return err(format!("the held socket can't be served: {e}"));
                    }
                    state.restart.held = false;
                }
                return json!({"ok": true});
            }
            match listen(state) {
                Ok(()) => json!({"ok": true}),
                Err(e) => err(e.to_string()),
            }
        }
        _ => restart(b, state, req),
    }
}

fn restart(b: &saman::Blocking, state: &mut State, req: &Value) -> Value {
    let mode = req
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("keep-socket");
    if !matches!(mode, "keep-socket" | "hold-socket" | "gone") {
        return err(format!("unknown restart mode {mode:?}"));
    }
    let profile = match req.get("profile").and_then(Value::as_str) {
        Some(name) => {
            if name.contains('/') {
                return err("profile is a name, not a path");
            }
            match Profile::load(b, &state.restart.profile_dir.join(format!("{name}.json"))) {
                Ok(p) => p,
                Err(e) => return err(format!("{e:?}")),
            }
        }
        None => state.restart.profile.clone().expect("configured at start"),
    };

    // every client goes; the objects they held, and their sockets, are cleaned up at the dispatch the kick starts
    let backend = state.display.backend_handle();
    let mut ids = Vec::new();
    backend.with_all_clients(|id| ids.push(id));
    if let Some(first) = ids.first() {
        state.restart.killed = Some(first.clone());
        if let Some(kick) = &state.restart.kick {
            kick.ping();
        }
    }
    for id in ids {
        backend.kill_client(id, DisconnectReason::ConnectionClosed);
    }

    match (mode, state.restart.token) {
        (_, None) => {}
        ("keep-socket", Some(_)) => {}
        ("hold-socket", Some(token)) => {
            if !state.restart.held {
                if let Err(e) = state.handle.disable(&token) {
                    return err(format!("the socket can't be held: {e}"));
                }
                state.restart.held = true;
            }
        }
        (_, Some(token)) => {
            state.handle.remove(token);
            state.restart.token = None;
            state.restart.held = false;
        }
    }

    state.reset(&profile);
    state.restart.count += 1;
    let k = state.restart.count;
    state.log.mark_restart(k);
    json!({"ok": true, "restart": k})
}

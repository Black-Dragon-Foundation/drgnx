//! The gateway's tests' hub: a [`Host`] over one gate, with sessions that are a directory and a socket.  The hub's own
//! side of the port is proved by its front's rows and the conformance rows.

use super::Gate;
use crate::host::{Host, Serve};
use eykt::clock::Shots;
use hattr::host::{Base, Boxed, Reader};
use norn::store::CoordDb;
use runstav::wire::{Error, ErrorCode};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

/// The coordination store on PATH, opened from async code: one blocking hop (the store opens its file).
pub(super) async fn coord(path: PathBuf) -> CoordDb {
    eykt::clock::blocking(move |b| CoordDb::spawn(b, path))
        .await
        .unwrap()
}

/// One session: its folder, its socket once bound, and the token that ends what serves it.
struct Session {
    socket: Option<PathBuf>,
    cancel: CancellationToken,
}

/// The fake hub.
pub(super) struct Hub {
    pub(super) gate: Gate,
    pub(super) tree: saman::tree::Tree,
    served: Shots,
    settings: Arc<hattr::Settings>,
    bus: straumr::Bus,
    dir: PathBuf,
    sessions: Mutex<BTreeMap<String, Session>>,
}

impl Hub {
    /// A hub over COORD, its sessions' folders under DIR, its gate's owners started.
    pub(super) fn new(coord: CoordDb, dir: &Path) -> Hub {
        let tree = saman::tree::Tree::strict("test-hub", saman::tree::Mode::InOrder);
        let gate = Gate::new(coord);
        gate.attach_budgets(stjorn::budget::Budgets::default());
        gate.start(&tree);
        Hub {
            gate,
            served: Shots::new(&tree, "session-sockets"),
            tree,
            settings: Arc::new(hattr::Settings::new()),
            bus: straumr::Bus::new(straumr::Limits::default()),
            dir: dir.to_owned(),
            sessions: Mutex::new(BTreeMap::new()),
        }
    }

    /// Session SID is open.
    pub(super) fn open_session(&self, sid: &str) {
        saman::lock(&self.sessions).insert(
            sid.to_owned(),
            Session {
                socket: None,
                cancel: CancellationToken::new(),
            },
        );
    }

    /// Every owner ends, none is abandoned.
    pub(super) async fn end_now(&self) {
        for s in saman::lock(&self.sessions).values() {
            s.cancel.cancel();
        }
        let ends = self.tree.stop(&saman::Cancel::new()).await;
        if !std::thread::panicking() {
            let unclean: Vec<String> = ends
                .iter()
                .filter(|(_, e)| !e.is_clean())
                .map(|(name, e)| format!("{name}: {e}"))
                .collect();
            assert!(unclean.is_empty(), "unclean: {}", unclean.join("; "));
        }
    }
}

impl Base for Hub {
    fn settings(&self) -> &Arc<hattr::Settings> {
        &self.settings
    }
}

impl Reader for Hub {
    fn reads(&self) -> Arc<dyn hattr::reads::Reads> {
        self.settings.clone()
    }
    fn bus(&self) -> &straumr::Bus {
        &self.bus
    }
    fn broadcast(&self, _event: &str, _data: Value) {}
}

impl Host for Hub {
    fn gate(&self) -> &Gate {
        &self.gate
    }
    fn is_live(&self, sid: &str) -> bool {
        saman::lock(&self.sessions).contains_key(sid)
    }
    fn session_socket<'a>(
        &'a self,
        sid: &'a str,
        serve: Serve,
    ) -> Boxed<'a, Result<PathBuf, Error>> {
        Box::pin(async move {
            let (bound, cancel) = match saman::lock(&self.sessions).get(sid) {
                Some(s) => (s.socket.clone(), s.cancel.clone()),
                None => {
                    return Err(Error::new(ErrorCode::InvalidParams, "no session").with_path("sid"));
                }
            };
            if let Some(path) = bound {
                return Ok(path);
            }
            let dir = self.dir.join(sid);
            eitri::fs::create_dir_all_async(&dir)
                .await
                .map_err(|e| Error::new(ErrorCode::Internal, e.to_string()))?;
            let path = dir.join("gateway.sock");
            let listener = stofn::socket::bind_socket_async(&path)
                .await
                .map_err(|e| Error::new(ErrorCode::Internal, e.to_string()))?;
            self.served.spawn("gateway", serve(listener, cancel));
            if let Some(s) = saman::lock(&self.sessions).get_mut(sid) {
                s.socket = Some(path.clone());
            }
            Ok(path)
        })
    }
    fn tool_results_cleared<'a>(&'a self, _sid: &'a str) -> Boxed<'a, ()> {
        Box::pin(async {})
    }
    fn context_input(&self, _sid: &str, _tokens: u64, _trigger: u32) {}
}

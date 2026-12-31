//! What einherjar's code reaches of the hub: [`Host`], starf's host and the sessions' own parts of the hub, and the
//! ports for what stays above it ([`Mcp`], the sessions' MCP sockets; the edit history, [`crate::history`]).
//! `ratatoskr::Front` implements them.  Each port method returns owned values or `Arc`s, never a guard.

use hattr::host::Boxed;
use runstav::methods::files::Privacy;
use runstav::methods::mcp::{SessionAnswer, SessionParams};
use runstav::wire::Error;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock, Weak};

/// The MCP servers of a session: those it has, and those it should have and has not.
pub struct Served {
    pub up: Vec<ServerUp>,
    pub failed: Vec<ServerDown>,
}

/// Where the hub's own read of the login shell is.
#[derive(Default)]
pub struct LoginState {
    /// The first read is on its way: the search path can still grow.
    pub first: bool,
    /// Why the last read gave no variables.
    pub unread: Option<String>,
}

/// A server, with its tool count where it is fixed.
pub struct ServerUp {
    pub name: String,
    pub tools: Option<usize>,
}

/// A server that is missing, and why.
pub struct ServerDown {
    pub name: String,
    pub why: String,
}

/// The hub as the sessions see it.
pub trait Host: starf::host::Host {
    /// The sessions the hub holds.
    fn agent_hub(&self) -> &crate::Hub;
    /// The sessions' MCP sockets (`sessions::Sessions`).
    fn mcp(&self) -> &dyn Mcp;
    fn pair(&self) -> &Arc<crate::pair::door::Door>;
    fn follows(&self) -> &Arc<crate::follow::Follows>;
    fn shell_env(&self) -> &stofn::shell_env::ShellEnv;
    /// The names of the provider keys' variables, which an editor's environment never sets.
    fn provider_key_envs(&self) -> Vec<String>;
    /// Where the read of the login shell is, and a new read starts: this is an event that needs its programs.
    fn login_env(&self) -> LoginState;
    /// PROVIDERS, a chain in its order, when none of them can be used only because the hub holds no key; else nothing.
    fn keyless(&self, providers: &[String]) -> Vec<String>;
    /// This hub, once it is in its `Arc` (a session keeps the cell; none before the hub serves).
    fn hub_cell(&self) -> &Arc<HubCell>;
    /// The projects' edit histories (none: the hub has no state folder).
    fn edit_history(&self) -> Option<Arc<dyn crate::history::EditHistory>>;
    /// Whether the overlay of the session KEY holds the file at the absolute PATH.
    fn overlay_holds<'a>(&'a self, key: &'a str, path: &'a Path) -> Boxed<'a, bool>;
    /// The session SID works in the git worktree ROOT: the hub follows that checkout until the session ends.
    fn watch_folder<'a>(&'a self, root: &'a Path, sid: &'a str) -> Boxed<'a, ()>;
    /// A revert a crash cut short is finished.
    fn finish_pending_reverts(&self) -> Boxed<'_, ()>;
    /// A gateway registration for a session's profile: CHAIN, booked under JOB, as AGENT in SCOPE, with the
    /// sessions' sockets; SID for a token good on that session's `gateway.sock` only.
    fn register_gateway<'a>(
        &'a self,
        chain: Vec<(String, Option<String>)>,
        job: &'a str,
        agent: &'a str,
        scope: &'a runstav::methods::timeline::BudgetScope,
        sid: Option<&'a str>,
    ) -> Boxed<'a, Result<runstav::methods::gateway::Registration, Error>>;
    /// The gateway registration TOKEN ends.
    fn unregister_gateway<'a>(&'a self, token: &'a str) -> Boxed<'a, Result<bool, Error>>;
    /// How a session's sandbox runs in a systemd scope of its own (the job runner's unit helpers).
    fn session_units(&self) -> SessionUnits;
    /// The other CLIs' past sessions: the one writer of their index.
    fn past(&self) -> &Arc<fylgja::past::History>;
    /// The hub's disks, so that the index's scan waits while one is saturated.
    fn past_disks(&self) -> urdr::disk::Disks;
    /// What each of PATHS is, asked anew at each call: the user's list, the names of secret files and git. The hub
    /// keeps no text of a file that is not [`Privacy::Normal`].
    fn private<'a>(&'a self, paths: Vec<PathBuf>) -> Boxed<'a, villa::Result<Vec<Privacy>>>;
    /// Why no agent may read the file at PATH (none: it may), by the one rule of `files/private` without git
    /// ([`norn::deny::why_private`]). An error while the deny list cannot be asked: then nothing is read.
    fn why_private<'a>(&'a self, path: PathBuf) -> Boxed<'a, villa::Result<Option<String>>>;
    /// Whether an editor holds text of the file at PATH (resolved) that is not saved, by the editor's journal. True also
    /// when the hub cannot tell.
    fn unsaved_in_editor<'a>(&'a self, path: PathBuf) -> Boxed<'a, bool>;
    /// The hub's one deny list, for a process that asks the hub at each look (a chat's private view). None: the hub does
    /// not have it yet.
    fn deny_shared(&self) -> Option<norn::deny::SharedDeny>;
    /// The user's deny list as it is now, for a check that reads many paths.
    fn private_list<'a>(&'a self) -> Boxed<'a, Result<crate::rules::Listed, Error>>;
}

/// The job runner's unit helpers a session's launch uses ([`Host::session_units`]): plain functions, so a launch takes
/// them onto a blocking thread.
#[derive(Clone, Copy)]
pub struct SessionUnits {
    /// The user's systemd answers here.
    pub systemd_user: fn(&saman::Blocking) -> bool,
    /// SPEC run in a scope of its own for session SID with the memory cap MEMORY.
    pub scope: fn(&saman::Blocking, draugr::Spec, &str, &str) -> draugr::Spec,
    /// The name of session SID's scope unit.
    pub unit_name: fn(&str) -> String,
}

impl<H: Host + ?Sized> Host for Arc<H> {
    fn why_private<'a>(&'a self, path: PathBuf) -> Boxed<'a, villa::Result<Option<String>>> {
        (**self).why_private(path)
    }
    fn unsaved_in_editor<'a>(&'a self, path: PathBuf) -> Boxed<'a, bool> {
        (**self).unsaved_in_editor(path)
    }
    fn private_list<'a>(&'a self) -> Boxed<'a, Result<crate::rules::Listed, Error>> {
        (**self).private_list()
    }
    fn deny_shared(&self) -> Option<norn::deny::SharedDeny> {
        (**self).deny_shared()
    }
    fn agent_hub(&self) -> &crate::Hub {
        (**self).agent_hub()
    }
    fn mcp(&self) -> &dyn Mcp {
        (**self).mcp()
    }
    fn pair(&self) -> &Arc<crate::pair::door::Door> {
        (**self).pair()
    }
    fn follows(&self) -> &Arc<crate::follow::Follows> {
        (**self).follows()
    }
    fn shell_env(&self) -> &stofn::shell_env::ShellEnv {
        (**self).shell_env()
    }
    fn provider_key_envs(&self) -> Vec<String> {
        (**self).provider_key_envs()
    }
    fn login_env(&self) -> LoginState {
        (**self).login_env()
    }
    fn keyless(&self, providers: &[String]) -> Vec<String> {
        (**self).keyless(providers)
    }
    fn hub_cell(&self) -> &Arc<HubCell> {
        (**self).hub_cell()
    }
    fn edit_history(&self) -> Option<Arc<dyn crate::history::EditHistory>> {
        (**self).edit_history()
    }
    fn overlay_holds<'a>(&'a self, key: &'a str, path: &'a Path) -> Boxed<'a, bool> {
        (**self).overlay_holds(key, path)
    }
    fn watch_folder<'a>(&'a self, root: &'a Path, sid: &'a str) -> Boxed<'a, ()> {
        (**self).watch_folder(root, sid)
    }
    fn finish_pending_reverts(&self) -> Boxed<'_, ()> {
        (**self).finish_pending_reverts()
    }
    fn register_gateway<'a>(
        &'a self,
        chain: Vec<(String, Option<String>)>,
        job: &'a str,
        agent: &'a str,
        scope: &'a runstav::methods::timeline::BudgetScope,
        sid: Option<&'a str>,
    ) -> Boxed<'a, Result<runstav::methods::gateway::Registration, Error>> {
        (**self).register_gateway(chain, job, agent, scope, sid)
    }
    fn unregister_gateway<'a>(&'a self, token: &'a str) -> Boxed<'a, Result<bool, Error>> {
        (**self).unregister_gateway(token)
    }
    fn session_units(&self) -> SessionUnits {
        (**self).session_units()
    }
    fn past(&self) -> &Arc<fylgja::past::History> {
        (**self).past()
    }
    fn past_disks(&self) -> urdr::disk::Disks {
        (**self).past_disks()
    }
    fn private<'a>(&'a self, paths: Vec<PathBuf>) -> Boxed<'a, villa::Result<Vec<Privacy>>> {
        (**self).private(paths)
    }
}

/// The hub once it is in its `Arc`, held weakly: set once when the hub starts serving (`coord::ToolHub::bind`).
pub struct HubCell {
    hub: OnceLock<Weak<dyn Host>>,
    /// The trusted-folder files this hub has read (one per hub, shared by its sessions).
    pub trust: fylgja::trust::Trust,
    /// Counts the moves of any session: its one writer is [`HubCell::moved`], called by `SessionCell::changed`. It holds
    /// no state of a session, only the word that something moved, so a reader looks at the sessions again on it, never on
    /// an interval.
    moves: tokio::sync::watch::Sender<u64>,
}

impl Default for HubCell {
    fn default() -> HubCell {
        HubCell {
            hub: OnceLock::new(),
            trust: fylgja::trust::Trust::default(),
            moves: tokio::sync::watch::channel(0).0,
        }
    }
}

impl HubCell {
    /// A session changed (an event applied to its row, a turn started or ended, its process replaced).
    pub(crate) fn moved(&self) {
        self.moves.send_modify(|n| *n += 1);
    }

    /// The moves of the sessions: a receiver that wakes when any session changed.
    pub fn watch_sessions(&self) -> tokio::sync::watch::Receiver<u64> {
        self.moves.subscribe()
    }

    /// The hub is HUB from now on (a second bind is ignored).
    pub fn bind(&self, hub: Weak<dyn Host>) {
        // the first bind holds: the hub is in one Arc for its life
        drop(self.hub.set(hub));
    }

    /// The hub, while it lives.
    pub fn get(&self) -> Option<Arc<dyn Host>> {
        self.hub.get().and_then(Weak::upgrade)
    }
}

/// The sessions' MCP sockets (`sessions::Sessions`).
pub trait Mcp: Send + Sync {
    /// Session SID's coordination socket, when it is bound.
    fn socket_of(&self, sid: &str) -> Option<PathBuf>;
    fn search_socket_of(&self, sid: &str) -> Option<PathBuf>;
    fn plugins_socket_of(&self, sid: &str) -> Option<PathBuf>;
    /// `mcp/session`: a session's sockets bound, serving who its `asession` row says it is (its role, its abilities'
    /// columns), read at each bind.
    fn open(&self, p: SessionParams) -> Boxed<'_, Result<SessionAnswer, Error>>;
    /// Session SID's sockets go.
    fn close<'a>(&'a self, sid: &'a str) -> Boxed<'a, Result<bool, Error>>;
    /// A session made a manager after its socket opened (its row says so now): the socket serves the manager tools.
    fn manager_tools<'a>(&'a self, sid: &'a str) -> Boxed<'a, ()>;
    fn mark_before_tool(&self, sid: &str);
    /// Set when the plugins that run for session SID differ from the ones it started with.
    fn plugins_flag(&self, sid: &str) -> Arc<AtomicBool>;
    fn served(&self, sid: &str) -> Served;
}

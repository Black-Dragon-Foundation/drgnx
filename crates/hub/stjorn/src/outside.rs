//! Outside agents in the matrix (`docs/develop/coordination.md`, "Agents outside drgnx"): the user's bindings
//! (`outside/bind`, `outside/unbind`, `outside/bindings`), the table of attached bridges every gate and scope lookup
//! asks ([`Bound`]), and who an outside caller is ([`who_for`]).
//!
//! An outside caller inside the hub is `Caller { class: Agent, sid: Some("ext:KIND:PID-HASH") }`.  The hub mints
//! session ids as `s-…`, so the `ext:` prefix names an outside agent, and it is honoured only through [`Bound`]: an
//! `ext:` id no attached bridge holds is refused, never read as a worker.  Its role is the user's binding for its kind
//! and root read again at every call ([`norn::bindings::role_for`]); the role read at `mcp/attach` only picks the tool
//! list.
//!
//! test-pattern: table (the attached bridges, and what a listener hears)

use crate::coord::fail;
use crate::dispatch::Caller;
use crate::host::Host;
use crate::matrix_gate::ActionCtx;
use crate::runner::effects::Scope;
use norn::bindings;
use norn::grants;
use norn::identity::Identity;
use norn::matrix::Who;
use norn::store::{CoordError, Tx};
use runstav::methods::Empty;
use runstav::methods::outside::{BindParams, BindingRow, Bindings, UnbindParams};
use runstav::registry::Class;
use runstav::wire::{Error, ErrorCode};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The methods an outside actor reaches through the tools' `Hub::exec` (every other is refused there).
pub const OUTSIDE_RECORD_METHODS: &[&str] =
    &["plans/get", "plans/write", "records/read", "records/write"];

/// The streams' slice: an agent reads a stream's text and edits a file of its task's stream (`stream_read`, `stream_edit`
/// and `stream_write`; docs/develop/coordination.md, "Edit tools").
pub const OUTSIDE_STREAM_METHODS: &[&str] = &["streams/text", "streams/edit"];

/// The methods an outside actor reaches: the concatenation of each area's slice ([`OUTSIDE_RECORD_METHODS`],
/// [`OUTSIDE_STREAM_METHODS`]; an area adds its own slice and one line here).
pub fn outside_methods() -> Vec<&'static str> {
    let mut all = OUTSIDE_RECORD_METHODS.to_vec();
    all.extend(OUTSIDE_STREAM_METHODS);
    all
}

/// The refusal of an outside caller with no live binding (or no attached bridge).
pub const NOT_BOUND: &str = "this outside agent is not bound here";

// whether SID names an outside agent (`ext:KIND:PID-HASH`): only ever honoured through [`Bound`]; the writer's `tx`
// rows read it too
pub use vitni::coord::is_ext;

fn refuse(msg: impl ToString) -> Error {
    Error::new(ErrorCode::NotAllowed, msg.to_string())
}

fn invalid(msg: impl ToString) -> Error {
    Error::new(ErrorCode::InvalidParams, msg.to_string()).with_path("root")
}

fn internal(msg: impl ToString) -> Error {
    Error::new(ErrorCode::Internal, msg.to_string())
}

/// An attached outside bridge: its id, kind, the project's top-level its folder is in, that project's id, the folder
/// its hello named and the bridge's own process (the connection's peer), whose working directory must be that folder
/// ([`folder_check`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutsideActor {
    pub id: String,
    pub kind: String,
    pub root: PathBuf,
    pub project: Option<String>,
    pub home: PathBuf,
    pub peer: i32,
    /// When this bridge attached, in seconds since the epoch.
    pub since: u64,
}

#[derive(Default)]
struct Bridges {
    /// Agent id → its attached bridges, oldest first, each with its guard's ticket.
    by_id: HashMap<String, Vec<(u64, OutsideActor)>>,
    next: u64,
}

type Table = Arc<Mutex<Bridges>>;

/// Told the id of an agent that attached or detached.
type Told = Arc<std::sync::OnceLock<Box<dyn Fn(&str) + Send + Sync>>>;

/// The outside bridges attached now, by id (one agent may run several bridges).
#[derive(Default)]
pub struct Bound {
    live: Table,
    told: Told,
    /// The process of each agent that ever attached, with its start time, and its kind. A process stays here after its
    /// bridge has gone: what runs below it is still the agent's.
    processes: Mutex<HashMap<(i32, u64), String>>,
}

/// One bridge's place in [`Bound`]: its drop detaches it.
pub struct BoundGuard {
    live: Table,
    id: String,
    ticket: u64,
    told: Told,
}

impl Drop for BoundGuard {
    fn drop(&mut self) {
        let mut live = saman::lock(&self.live);
        if let Some(list) = live.by_id.get_mut(&self.id) {
            list.retain(|(t, _)| *t != self.ticket);
            if list.is_empty() {
                live.by_id.remove(&self.id);
            }
        }
        drop(live);
        if let Some(told) = self.told.get() {
            told(&self.id);
        }
    }
}

impl Bound {
    /// A attaches (the latest bridge still attached is the agent's); the guard detaches it.
    pub fn attach(&self, a: OutsideActor) -> BoundGuard {
        let id = a.id.clone();
        let mut live = saman::lock(&self.live);
        live.next += 1;
        let ticket = live.next;
        live.by_id.entry(id.clone()).or_default().push((ticket, a));
        drop(live);
        if let Some(told) = self.told.get() {
            told(&id);
        }
        BoundGuard {
            live: self.live.clone(),
            id,
            ticket,
            told: self.told.clone(),
        }
    }

    /// TOLD hears of every agent that attaches or detaches from now on (the first caller's only).
    pub fn on_change(&self, told: impl Fn(&str) + Send + Sync + 'static) {
        if self.told.set(Box::new(told)).is_err() {
            tracing::warn!("the outside agents already tell their changes");
        }
    }

    /// The agents attached now (each by its latest bridge, with the time of its oldest one), the one attached first,
    /// first.
    pub fn list(&self) -> Vec<OutsideActor> {
        let live = saman::lock(&self.live);
        let mut all: Vec<(u64, OutsideActor)> = live
            .by_id
            .values()
            .filter_map(|l| {
                let (ticket, first) = l.first()?;
                let mut latest = l.last()?.1.clone();
                latest.since = first.since;
                Some((*ticket, latest))
            })
            .collect();
        all.sort_by_key(|(ticket, _)| *ticket);
        all.into_iter().map(|(_, a)| a).collect()
    }

    /// The attached bridge ID (its latest one still attached), if one is.
    pub fn get(&self, id: &str) -> Option<OutsideActor> {
        saman::lock(&self.live)
            .by_id
            .get(id)
            .and_then(|l| l.last())
            .map(|(_, a)| a.clone())
    }

    /// The process PID, started at START, is an agent of KIND.
    pub fn note_process(&self, pid: i32, start: f64, kind: &str) {
        if pid > 1 {
            saman::lock(&self.processes).insert((pid, start.to_bits()), kind.to_owned());
        }
    }

    /// The kind of the agent whose process is PID, started at START.
    pub fn agent_at(&self, pid: i32, start: f64) -> Option<String> {
        saman::lock(&self.processes)
            .get(&(pid, start.to_bits()))
            .cloned()
    }

    /// The attached bridge of an agent of KIND whose process is the first of PIDS that has one (`ext:KIND:PID[-HASH]`).
    pub fn of_process(&self, kind: &str, pids: &[u32]) -> Option<OutsideActor> {
        let live = saman::lock(&self.live);
        pids.iter().find_map(|pid| {
            let tag = format!("ext:{kind}:{pid}");
            live.by_id
                .iter()
                .find(|(id, _)| {
                    id.strip_prefix(tag.as_str())
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
                })
                .and_then(|(_, bridges)| bridges.last())
                .map(|(_, a)| a.clone())
        })
    }
}

/// Whether the bridge process PEER works in HOME, the folder its hello named (both as truenames): `Err` names both
/// folders.  Where the system cannot tell a process's folder (`Unsupported`), the claimed folder is kept.
pub(crate) fn folder_check(b: &saman::Blocking, peer: i32, home: &Path) -> Result<(), String> {
    let real = match stofn::peer::cwd_of(b, peer) {
        Ok(p) => p,
        Err(e) if e.kind() == std::io::ErrorKind::Unsupported => return Ok(()),
        Err(e) => {
            return Err(format!(
                "this outside agent's bridge (pid {peer}) has no folder the hub can read ({e}); its hello named {}",
                home.display()
            ));
        }
    };
    // a folder that is gone (or a deleted one, `/proc`'s " (deleted)") has no truename: compared as it is, it differs
    let truename = |p: &Path| eitri::fs::canonicalize(b, p).unwrap_or_else(|_| p.to_path_buf());
    let (claimed, actual) = (truename(home), truename(&real));
    if claimed == actual {
        Ok(())
    } else {
        Err(format!(
            "this outside agent's bridge works in {}, not in {}, the folder its hello named: start the bridge in the \
             project's folder",
            actual.display(),
            claimed.display()
        ))
    }
}

/// [`folder_check`] from async code: the reads run on the FS class (a failed hand-off is a refusal that says so).
async fn folder_check_async(peer: i32, home: &Path) -> Result<(), String> {
    let home = home.to_path_buf();
    saman::blocking::FS
        .run("stjorn-folder-check", move |b| folder_check(b, peer, &home))
        .await
        .unwrap_or_else(|e| Err(format!("the folder check did not run: {e}")))
}

/// What `mcp/attach` hands the connection on with: the identity (its role as the binding says now) and its place in
/// [`Bound`] for the connection's life.
pub struct Attached {
    pub who: Identity,
    pub guard: Option<BoundGuard>,
    /// How many tools the bridge asked for (`mcp-bridge --tier`; `process` unless the front sets it).
    pub tier: verk::ToolTier,
}

/// The binding's role for KIND in ROOT, read now.
async fn role_now(
    f: &dyn Host,
    kind: &str,
    root: &Path,
) -> Result<Option<norn::matrix::Role>, Error> {
    let (kind, root) = (kind.to_owned(), root.to_path_buf());
    f.writer()
        .db
        .read(move |c| Ok(bindings::role_for(c, &kind, &root)?))
        .await
        .map_err(fail)
}

/// An outside bridge WHO attaches over a connection whose peer is the bridge process PEER: its folder's project (a
/// worktree's main repository) and the role the user bound there.  A bridge in no project has no role and no place
/// in [`Bound`]; one whose process does not work in the folder its hello named has no role ([`folder_check`]; every
/// later call is refused with both folders named).
pub async fn attach(f: &dyn Host, who: Identity, peer: i32) -> Attached {
    let (Some(id), Some(kind), Some(home)) = (who.id(), who.outside_kind(), who.home()) else {
        return Attached::of(who, None);
    };
    // the agent is the bridge's parent: known from now on, also in a folder that is no project
    if let Ok(parent) = stofn::peer::parent_of(peer)
        && let (Ok(pid), Some(start)) = (i32::try_from(parent.pid), parent.start)
    {
        f.outside().note_process(pid, start, kind);
    }
    let in_folder = match folder_check_async(peer, home).await {
        Ok(()) => true,
        Err(why) => {
            tracing::warn!(identity = id, "an outside agent's folder: {why}");
            false
        }
    };
    // a folder that is no repository is no project: the answer waits for no commit (the hello's answer is on the bridge's
    // 5 s)
    let found = match crate::graph::repo_of(&f.writer().db, home).await {
        Ok(Some(p)) => p,
        Ok(None) => return Attached::of(who, None),
        Err(e) => {
            tracing::warn!(identity = id, "an outside agent's project: {e}");
            return Attached::of(who, None);
        }
    };
    let actor = OutsideActor {
        id: id.to_owned(),
        kind: kind.to_owned(),
        root: found.root,
        project: Some(found.id),
        home: home.to_path_buf(),
        peer,
        since: stund::wall()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
    };
    let role = match role_now(f, &actor.kind, &actor.root).await {
        Ok(r) => r.filter(|_| in_folder),
        Err(e) => {
            tracing::warn!(identity = id, "an outside agent's binding: {}", e.message);
            None
        }
    };
    let guard = f.outside().attach(actor);
    Attached::of(who.with_role(role), Some(guard))
}

impl Attached {
    fn of(who: Identity, guard: Option<BoundGuard>) -> Attached {
        Attached {
            who,
            guard,
            tier: verk::ToolTier::default(),
        }
    }

    /// This attachment serving TIER's tools (`mcp/attach`'s `tier`; left out: `process`).
    pub fn at(self, tier: Option<verk::ToolTier>) -> Attached {
        Attached {
            tier: tier.unwrap_or_default(),
            ..self
        }
    }
}

/// The attached outside actor SID with its role as the binding says now: refused when no bridge holds SID, its
/// bridge no longer works in the folder its hello named ([`folder_check`]), or the user's binding for its kind and
/// root is gone.
pub async fn actor_for(
    f: &dyn Host,
    sid: &str,
) -> Result<(OutsideActor, norn::matrix::Role), Error> {
    let a = f.outside().get(sid).ok_or_else(|| refuse(NOT_BOUND))?;
    folder_check_async(a.peer, &a.home).await.map_err(refuse)?;
    let role = role_now(f, &a.kind, &a.root)
        .await?
        .ok_or_else(|| refuse(NOT_BOUND))?;
    Ok((a, role))
}

/// Who caller C is to the matrix, and what it acts in.  A session: its columns (the worker column when the hub does
/// not hold it) and its run's plan and project.  An outside agent (`ext:`): only through [`Bound`] and the binding
/// read now; its role's column and `Agent("ext:KIND")`, its project, no plan.
pub async fn who_for(f: &dyn Host, c: &Caller) -> Result<(Who, ActionCtx), Error> {
    match c.sid.as_deref() {
        Some(sid) if is_ext(sid) => {
            let (a, role) = actor_for(f, sid).await?;
            Ok((
                Who {
                    role: Some(role),
                    agent: Some(format!("ext:{}", a.kind)),
                    provider: None,
                },
                ActionCtx {
                    project: a.project,
                    session: Some(sid.to_owned()),
                    own_record: false,
                    ..ActionCtx::default()
                },
            ))
        }
        Some(sid) => Ok((
            f.agents().who(sid).unwrap_or(Who {
                role: Some(norn::matrix::Role::Worker),
                ..Who::default()
            }),
            ActionCtx::of_session(&f.runs().scopes(), sid),
        )),
        None => Ok((
            Who {
                role: Some(norn::matrix::Role::Worker),
                ..Who::default()
            },
            ActionCtx::default(),
        )),
    }
}

/// An outside actor SID's scope: its project's records (and those of no project it wrote itself), after the binding
/// is read again.
pub async fn scope_of(f: &dyn Host, sid: &str) -> Result<Scope, Error> {
    let (a, _) = actor_for(f, sid).await?;
    Ok(Scope::Project {
        id: a.project,
        root: Some(a.root),
        jobs: Vec::new(),
        sessions: vec![sid.to_owned()],
    })
}

/// The binding an outside agent's records are counted under: the id of the binding it acts under now and that
/// binding's project root.  A record is "own" per binding, never per process, session or kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ownership {
    pub binding: String,
    pub root: PathBuf,
}

/// The ownership of the attached outside actor SID, its binding read now (the same refusals as [`actor_for`]).
pub async fn ownership_of(f: &dyn Host, sid: &str) -> Result<Ownership, Error> {
    let (a, _) = actor_for(f, sid).await?;
    let (kind, root) = (a.kind, a.root);
    let at = root.clone();
    let b = f
        .writer()
        .db
        .read(move |c| Ok(bindings::binding_for(c, &kind, &at)?))
        .await
        .map_err(fail)?
        .ok_or_else(|| refuse(NOT_BOUND))?;
    Ok(Ownership {
        binding: b.id,
        root,
    })
}

/// Whether every entity of NS was created by an outside agent under the binding of ME (its `created_tx`'s actor is an
/// `ext:KIND:…` id whose binding for ME's root, read now, is ME's), so a change to them is a change to a record of its
/// own binding.  A record of the user, of a hub agent or of an agent under another binding is not.
pub fn own_record(conn: &Tx, ns: &[i64], me: &Ownership) -> Result<bool, CoordError> {
    if ns.is_empty() {
        return Ok(false);
    }
    for n in ns {
        let by: Option<String> = conn
            .query_row(
                "select t.actor from entity e join tx t on t.id = e.created_tx where e.n = ?1",
                [n],
                |r| r.get(0),
            )
            .ok();
        let Some(actor) = by.filter(|a| is_ext(a)) else {
            return Ok(false);
        };
        // an id that is its pid alone (`ext:KIND:PID`, no start time) is another process's once the pid is reused: it
        // owns nothing
        let mut parts = actor.splitn(3, ':').skip(1);
        let (Some(kind), Some(tag)) = (parts.next(), parts.next()) else {
            return Ok(false);
        };
        if !tag.contains('-') {
            return Ok(false);
        }
        let same = bindings::binding_for(conn, kind, &me.root)?.is_some_and(|b| b.id == me.binding);
        if !same {
            return Ok(false);
        }
    }
    Ok(true)
}

fn row(b: bindings::Binding) -> BindingRow {
    BindingRow {
        id: b.id,
        kind: b.kind,
        root: b.root.to_string_lossy().into_owned(),
        role: b.role,
        at: b.at,
        reads: None,
    }
}

fn users_only(c: &Caller) -> Result<(), Error> {
    if c.class == Class::User {
        Ok(())
    } else {
        Err(refuse(bindings::BINDINGS_ARE_THE_USERS))
    }
}

/// `$HOME` as a truename.
async fn home_dir() -> Option<PathBuf> {
    let home = stig::var_os(stig::HOME_VAR).filter(|h| !h.is_empty())?;
    eitri::fs::canonicalize_async(home).await.ok()
}

/// `outside/bind`.
pub async fn bind(f: &dyn Host, c: &Caller, p: BindParams) -> Result<BindingRow, Error> {
    bind_in(f, c, p, home_dir().await).await
}

/// `outside/bind` with HOME for the home folder: ROOT's project top-level (a worktree's main repository) is bound;
/// a folder in no repository, the home folder and `/` are refused.
pub async fn bind_in(
    f: &dyn Host,
    c: &Caller,
    p: BindParams,
    home: Option<PathBuf>,
) -> Result<BindingRow, Error> {
    users_only(c)?;
    let not_home = |r: &Path| {
        if r == Path::new("/") || home.as_deref() == Some(r) {
            Err(invalid(
                "a binding names a project's folder, never the home folder or /",
            ))
        } else {
            Ok(())
        }
    };
    let given = PathBuf::from(p.root.as_str());
    not_home(&given)?;
    let to_resolve = given.clone();
    let at = crate::clock::blocking(move |b| eitri::fs::canonicalize(b, &to_resolve))
        .await
        .map_err(internal)?
        .map_err(|e| invalid(format!("{}: {e}", given.display())))?;
    not_home(&at)?;
    let found = crate::graph::project_of(&f.writer().db, &at)
        .await
        .map_err(internal)?
        .ok_or_else(|| {
            invalid(format!(
                "{} is in no git repository: a binding names a project's folder",
                at.display()
            ))
        })?;
    not_home(&found.root)?;
    let (kind, top, role, own) = (p.kind.as_str().to_owned(), found.root, p.role, found.n);
    let now = crate::clock::wall_secs();
    let bound = f
        .writer()
        .write(c, "outside/bind", move |tx| {
            let b = bindings::bind(tx, &kind, &top, role)?;
            // a binding entity another writer once touched never counts (`role_for`): say so, and write nothing
            if bindings::role_for(tx.sql(), &kind, &top)? != Some(role) {
                return Err(CoordError::Refused(format!(
                    "{} was written by someone other than you and never counts: graph excise it, then bind again",
                    b.id
                )));
            }
            let reads = read_around(tx, own, &top, now)?;
            Ok((b, reads))
        })
        .await
        .map(|(b, reads)| BindingRow { reads, ..row(b) })
        .map_err(fail);
    // a role that moved changes what the live bridges of the binding are served (the manager's tools)
    f.outside_refresh();
    bound
}

/// The project of the repository TOP (`n`: OWN) reads the records of the project folder around it, if that folder is
/// a registered project: the plans of a folder are about the repositories in it. A read grant, so it gives no write;
/// only the user's bind makes it. The folder's path when this call made the grant.
fn read_around(
    tx: &mut norn::store::WTx<'_>,
    own: i64,
    top: &Path,
    now: f64,
) -> Result<Option<String>, CoordError> {
    let Some(around) = norn::project::around(tx.sql(), top)?.filter(|n| *n != own) else {
        return Ok(None);
    };
    if grants::project_reads(tx.sql(), own, around, now)? {
        return Ok(None);
    }
    let (who, what) = (grants::Who::Project(own), grants::What::Project(around));
    grants::create(tx, who, what, grants::Access::Read, None)?;
    Ok(urdr::graph::entity::by_n(tx.sql(), around)?
        .and_then(|e| e.data["path"].as_str().map(str::to_owned)))
}

/// `outside/unbind`: the binding's agents' next call has no role.
pub async fn unbind(f: &dyn Host, c: &Caller, p: UnbindParams) -> Result<bool, Error> {
    users_only(c)?;
    let id = p.id.as_str().to_owned();
    let unbound = f
        .writer()
        .write(c, "outside/unbind", move |tx| {
            Ok(bindings::unbind(tx, &id)?)
        })
        .await
        .map_err(fail);
    f.outside_refresh();
    unbound
}

/// `outside/bindings`.
pub async fn list(f: &dyn Host, c: &Caller, _: Empty) -> Result<Bindings, Error> {
    users_only(c)?;
    let rows = f
        .writer()
        .db
        .read(|c| Ok(bindings::list(c)?))
        .await
        .map_err(fail)?;
    Ok(Bindings {
        bindings: rows.into_iter().map(row).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_outside_agent_comes_and_goes_with_its_connection() {
        let bound = Bound::default();
        let heard = Arc::new(Mutex::new(Vec::new()));
        let told = heard.clone();
        bound.on_change(move |id| saman::lock(&told).push(id.to_owned()));
        let agent = OutsideActor {
            id: "ext:codex:1".into(),
            kind: "codex".into(),
            root: PathBuf::from("/p"),
            project: None,
            home: PathBuf::from("/h"),
            peer: 1,
            since: 7,
        };
        let guard = bound.attach(agent);
        assert_eq!(
            bound
                .list()
                .iter()
                .map(|a| a.id.as_str())
                .collect::<Vec<_>>(),
            ["ext:codex:1"]
        );
        drop(guard);
        assert!(bound.list().is_empty());
        assert_eq!(*saman::lock(&heard), ["ext:codex:1", "ext:codex:1"]);
    }
}

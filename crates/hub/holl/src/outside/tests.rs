//! Outside agents through a real front: bindings, attach, the bound table, the gate, the scope and the tx actor
//! (Tasks 8, 10 and 11).  Each test has its own temp folder: the hub's `work.db` and two git repositories.

use super::*;
use crate::dispatch::Caller;
use crate::front::Front;
use crate::runner::effects::Scope;
use crate::runner::effects::tests::graph_front_in;
use norn::bindings;
use norn::identity::Identity;
use norn::matrix::Role;
use runstav::methods::outside::{BindParams, BindingRow, UnbindParams};
use runstav::methods::{Empty, Params};
use runstav::registry::Class;
use runstav::wire::ErrorCode;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use urdr::graph::entity::Home;
use verk::Hub as _;

mod intake;

fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) {
    let ok = crate::proc::Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .status(b)
        .unwrap()
        .success();
    assert!(ok, "git {args:?}");
}

/// [`git`] from async code: one blocking hop.
async fn git_on(dir: &Path, args: &[&str]) {
    let dir = dir.to_owned();
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    crate::clock::blocking(move |b| {
        git(
            b,
            &dir,
            &args.iter().map(String::as_str).collect::<Vec<_>>(),
        )
    })
    .await
    .unwrap();
}

/// A repository NAME under DIR with one commit: its truename.
fn repo(b: &saman::Blocking, dir: &Path, name: &str) -> PathBuf {
    let r = dir.join(name);
    eitri::fs::create_dir_all(b, &r).unwrap();
    git(b, &r, &["init", "-q", "-b", "main"]);
    eitri::fs::write(b, r.join("README"), name).unwrap();
    git(b, &r, &["add", "."]);
    git(b, &r, &["commit", "-q", "-m", "first"]);
    eitri::fs::canonicalize(b, r).unwrap()
}

struct World {
    /// The hub's runtime.db, open for the settings.
    _runtime: urdr::Store,
    runtime: urdr::Handle,
    dir: tempfile::TempDir,
    f: Arc<Front>,
    /// The project the agent works in, and another one.
    root: PathBuf,
    other: PathBuf,
    /// The id of `root`'s project (a new plan names it).
    mine: String,
    /// The bridge processes the tests started (each a `sleep` in its folder): killed with the world.
    kids: std::sync::Mutex<Vec<draugr::StdChild>>,
}

impl Drop for World {
    fn drop(&mut self) {
        for k in self.kids.get_mut().unwrap_or_else(|e| e.into_inner()) {
            if let Err(e) = k.kill().and_then(|()| k.wait().map(drop)) {
                annall::err_line(&format!("a bridge process: {e}"));
            }
        }
    }
}

/// [`world_in`] from async code: one blocking hop.
async fn world() -> World {
    let w = crate::clock::blocking(world_in).await.unwrap();
    w.f.start_owners();
    w
}

fn world_in(b: &saman::Blocking) -> World {
    let dir = tempfile::tempdir().unwrap();
    let hub = dir.path().join("hub");
    eitri::fs::create_dir_all(b, &hub).unwrap();
    let f = Arc::new(graph_front_in(b, dir.path()));
    f.tool_hub.bind(&f);
    // the debugger is made by its bind, as at the server's start
    f.debug.bind(f.clone());
    let config = dir.path().join("config");
    eitri::fs::create_dir_all(b, &config).unwrap();
    let (store, runtime) = crate::runtime_db::open(b, dir.path()).unwrap();
    f.settings.open(config, runtime.clone());
    let root = repo(b, dir.path(), "org");
    let other = repo(b, dir.path(), "other");
    let mine = format!(
        "project:{}",
        f.door().identify_blocking(b, &root).unwrap().id
    );
    World {
        _runtime: store,
        runtime,
        dir,
        f,
        root,
        other,
        mine,
        kids: std::sync::Mutex::default(),
    }
}

fn user() -> Caller {
    Caller {
        class: Class::User,
        sid: None,
        job: None,
        conn_id: 0,
    }
}

fn agent(sid: &str) -> Caller {
    Caller {
        class: Class::Agent,
        sid: Some(sid.into()),
        job: None,
        conn_id: 0,
    }
}

fn bind_params(kind: &str, root: &Path, role: &str) -> BindParams {
    serde_json::from_value(json!({"kind": kind, "root": root, "role": role})).unwrap()
}

impl World {
    async fn bind(&self, kind: &str, root: &Path, role: &str) -> BindingRow {
        bind_in(&self.f, &user(), bind_params(kind, root, role), None)
            .await
            .unwrap()
    }

    /// A claude bridge started in CWD, attached.
    async fn attach(&self, b: &saman::Blocking, cwd: &Path) -> Attached {
        let peer = self.bridge_in(b, cwd);
        self.attach_as(cwd, peer).await
    }

    /// A claude bridge whose hello names CLAIMED, attached over a connection whose peer is PEER.
    async fn attach_as(&self, claimed: &Path, peer: i32) -> Attached {
        let who =
            Identity::outside("claude", 4242, Some(1_700_000_000.0), Some(claimed.into())).unwrap();
        attach(&self.f, who, peer).await
    }

    /// A bridge of KIND (agent process PID) started in CWD, attached.
    async fn attach_kind(&self, b: &saman::Blocking, kind: &str, pid: u32, cwd: &Path) -> Attached {
        let peer = self.bridge_in(b, cwd);
        let who = Identity::outside(kind, pid, Some(1_700_000_000.0), Some(cwd.into())).unwrap();
        attach(&self.f, who, peer).await
    }

    /// A process working in DIR (a bridge's stand-in, killed with the world): its pid.
    fn bridge_in(&self, b: &saman::Blocking, dir: &Path) -> i32 {
        let kid = crate::proc::Command::new("sleep")
            .arg("600")
            .current_dir(dir)
            .spawn(
                b,
                crate::proc::Io::Inherit,
                crate::proc::Io::Inherit,
                crate::proc::Io::Inherit,
            )
            .unwrap();
        self.keep(kid)
    }

    fn keep(&self, kid: draugr::StdChild) -> i32 {
        let pid = kid.id() as i32;
        saman::lock(&self.kids).push(kid);
        pid
    }

    /// The search as the hub's start sets it up, with a deny list that keeps the FILES out. The store that it needs is
    /// open while the caller has it.
    async fn search_keeps_out(&self, files: &[&Path]) -> urdr::Store {
        let home = self.dir.path().join("home");
        let env = runstav::paths::Env::new(
            &[(stig::HOME_VAR, home.to_str().unwrap())],
            rustix::process::geteuid().as_raw(),
        );
        let config = runstav::paths::config_dir(&env);
        let entries: Vec<Value> = files
            .iter()
            .map(|at| json!({"kind": "file", "path": at}))
            .collect();
        let list = json!({"version": 1, "entries": entries}).to_string();
        let deny = crate::clock::blocking(move |b| {
            eitri::fs::create_dir_all(b, &config).unwrap();
            eitri::fs::write(b, config.join(norn::deny::DENY_FILE), list).unwrap();
            norn::deny::SharedDeny::load(b, &home, &config)
        })
        .await
        .unwrap();
        let disks = urdr::disk::Disks::default();
        let db = &self.runtime;
        let (store, kept) = muninn::search::kept::open(self.dir.path(), db, &disks)
            .await
            .unwrap();
        self.f.gate.open_store(db.clone());
        let parsers = Arc::new(hrafn::chunk::Parsers::text_only());
        self.f
            .search
            .configure(&self.f, &env, deny, kept, parsers, disks);
        store
    }

    async fn exec(&self, id: &str, method: &'static str, p: Value) -> Result<Value, String> {
        self.f
            .tool_hub
            .exec(id, method, p)
            .await
            .map_err(|f| f.message)
    }

    /// The project of ROOT, registered as the hub does: its id.
    async fn project(&self, root: &Path) -> String {
        let who = self.f.door().identify(root).await.unwrap();
        format!("project:{}", who.id)
    }

    /// A plan of the user's in PROJECT at REL (under that project's root): its id.
    async fn user_plan(&self, project: &str, rel: &str) -> String {
        let p = serde_json::from_value(json!({"project": project, "title": "The user's",
            "path": rel, "tasks": [{"number": "1", "title": "one"}]}))
        .unwrap();
        crate::runner::effects::plans_write(&self.f, &user(), p)
            .await
            .unwrap()
            .plan
    }

    /// A spec of the user's in PROJECT at REL: (its head's id, its version).
    async fn user_spec(&self, project: &str, rel: &str) -> (String, u64) {
        let p = serde_json::from_value(json!({"kind": "spec", "project": project, "path": rel,
            "title": "The user's spec", "sections": [{"heading": "Why", "body": "Because.\n"}],
            "base_version": 0}))
        .unwrap();
        let w = crate::records::write::records_write(&self.f, &user(), p)
            .await
            .unwrap();
        (w.record, w.version)
    }

    async fn cards(&self) -> i64 {
        self.f
            .writer
            .db
            .read(|c| {
                Ok(
                    c.query_row("select count(*) from card where kind = 'matrix'", [], |r| {
                        r.get(0)
                    })?,
                )
            })
            .await
            .unwrap()
    }

    /// Call the tool NAME as WHO's connection would (WHO's list, the hub's tools state).
    async fn tool(&self, who: &Identity, name: &str, args: Value) -> Result<String, String> {
        let list = self.list_for(who).await;
        let t = list
            .iter()
            .find(|t| t.name() == name)
            .ok_or_else(|| format!("no tool {name} in the list"))?;
        t.check(&args).map_err(|e| e.to_string())?;
        match t.call(&(self.f.mcp.coord(), who.clone()), args).await {
            mimir::ToolResult::Ok { text, .. } | mimir::ToolResult::Rich { text, .. } => Ok(text),
            mimir::ToolResult::Err(fail) => Err(fail.to_string()),
        }
    }

    /// The bodies WHO's bridge is served at its default tier (one blocking hop: the state reads the project's files).
    async fn list_for(&self, who: &Identity) -> crate::sessions::ToolList {
        self.list_at(who, verk::ToolTier::Process).await
    }

    /// The bodies WHO's bridge is served at TIER: the ones its surface is made of.
    async fn list_at(&self, who: &Identity, tier: verk::ToolTier) -> crate::sessions::ToolList {
        let caller = self.caller_at(who, tier).await;
        verk::surface::bodies_for(&caller).into()
    }

    /// What WHO's bridge is served at TIER, as the owner of what a caller is served has it.
    async fn caller_at(&self, who: &Identity, tier: verk::ToolTier) -> verk::surface::Caller {
        let (f, who) = (self.f.clone(), who.clone());
        crate::clock::blocking(move |b| f.mcp.outside_caller_at(b, &who, tier))
            .await
            .unwrap()
    }

    /// A live seat for WHO's bridge at TIER, and its state's channel.
    async fn watch(
        &self,
        who: &Identity,
        tier: verk::ToolTier,
    ) -> (
        crate::sessions::OutsideSeat,
        tokio::sync::watch::Receiver<verk::surface::Caller>,
    ) {
        self.f.mcp.outside_watch(who, tier).await
    }
}

impl World {
    /// A new plan at REL in the agent's project.
    fn new_plan(&self, rel: &str) -> Value {
        json!({"title": "Mine", "project": self.mine, "path": rel,
               "tasks": [{"number": "1", "title": "one"}]})
    }
}

// ---- Task 8: the binding ----

/// [MP-1] A folder in a linked worktree binds its main repository's top-level.
#[test]
fn bind_resolves_the_root_to_its_project_top_level() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let w = world().await;
        git_on(&w.root, &["worktree", "add", "-q", "../wt", "-b", "x"]).await;
        let sub = w.dir.path().join("wt").join("deep");
        eitri::fs::create_dir_all_async(&sub).await.unwrap();
        let row = w.bind("claude", &sub, "worker").await;
        assert_eq!(row.root, w.root.to_string_lossy());
        assert_eq!((row.kind.as_str(), row.role), ("claude", Role::Worker));
        let (kind, root) = ("claude".to_owned(), w.root.clone());
        let role =
            w.f.writer
                .db
                .read(move |c| Ok(bindings::role_for(c, &kind, &root)?))
                .await
                .unwrap();
        assert_eq!(role, Some(Role::Worker));
        let listed = list(&w.f, &user(), Empty {}).await.unwrap();
        assert_eq!(listed.bindings, vec![row]);
        w.f.end_now().await;
    })
}

/// [MP-1] The home folder, `/` and a folder in no repository are never bound.
#[test]
fn bind_refuses_home_and_a_non_project() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let w = world().await;
        let plain = w.dir.path().join("plain");
        eitri::fs::create_dir_all_async(&plain).await.unwrap();
        for (root, home) in [
            (w.root.clone(), Some(w.root.clone())),
            (PathBuf::from("/"), None),
            (plain.clone(), None),
            (w.dir.path().join("missing"), None),
        ] {
            let r = bind_in(&w.f, &user(), bind_params("claude", &root, "worker"), home).await;
            assert!(r.is_err(), "{root:?}: {r:?}");
        }
        // a folder whose repository's top-level is the home folder is refused too
        let deep = w.root.join("deep");
        eitri::fs::create_dir_all_async(&deep).await.unwrap();
        let r = bind_in(
            &w.f,
            &user(),
            bind_params("claude", &deep, "worker"),
            Some(w.root.clone()),
        )
        .await;
        assert!(r.is_err(), "{r:?}");
        assert!(
            list(&w.f, &user(), Empty {})
                .await
                .unwrap()
                .bindings
                .is_empty()
        );
        w.f.end_now().await;
    })
}

/// [MP-1] An agent's connection never reaches `outside/*` (the registry's classes), and an agent's caller inside the
/// hub is refused by the handlers too.
#[test]
fn an_agent_connection_cannot_bind() {
    saman::Executor::new(2).unwrap().block_on(async move {
    let w = world().await;
    for line in [
        json!({"id": 1, "method": "outside/bind", "params": {"kind": "claude", "root": w.root, "role": "manager"}}),
        json!({"id": 2, "method": "outside/unbind", "params": {"id": "binding:claude-0123456789ab"}}),
        json!({"id": 3, "method": "outside/bindings", "params": {}}),
    ] {
        match crate::dispatch::prelude(Class::Agent, 1, &line.to_string()) {
            Err(crate::dispatch::ErrorAnswerOrDrop::Refused(r)) => {
                assert_eq!(r.error.code, ErrorCode::NotAllowed, "{line}")
            }
            Ok(_) => panic!("{line}: an agent's connection reached it"),
            Err(_) => panic!("{line}: dropped"),
        }
    }
    let r = bind(
        &w.f,
        &agent("s-1"),
        bind_params("claude", &w.root, "manager"),
    )
    .await;
    assert_eq!(r.map_err(|e| e.code), Err(ErrorCode::NotAllowed));
    let r = list(&w.f, &agent("s-1"), Empty {}).await;
    assert_eq!(r.map_err(|e| e.code), Err(ErrorCode::NotAllowed));
    assert!(
        list(&w.f, &user(), Empty {})
            .await
            .unwrap()
            .bindings
            .is_empty()
    );
    w.f.end_now().await;
})
}

/// A repository under a project folder reads that folder's records after the user binds it: not a sister's, and the
/// folder does not read the repository's.
#[test]
fn a_bound_repository_reads_the_project_folder_around_it_and_no_sister() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            let other = w.other.clone();
            let child = repo(b, &w.root, "inner");
            let inner = w.project(&child).await;
            let around = w.user_plan(&w.mine, "docs/plans/org/around.md").await;
            let inside = w.user_plan(&inner, "docs/plans/org/inside.md").await;
            let sister = w.project(&other).await;
            let beside = w.user_plan(&sister, "docs/plans/org/beside.md").await;

            let row = w.bind("claude", &child, "chat").await;
            assert_eq!(row.reads.as_deref(), w.root.to_str(), "the answer says it");
            assert_eq!(w.bind("claude", &child, "chat").await.reads, None, "once");
            assert_eq!(
                w.bind("claude", &other, "chat").await.reads,
                None,
                "a repository that no project folder holds"
            );
            assert_eq!(w.bind("claude", &w.root, "chat").await.reads, None);

            let seen = |text: String| {
                let v: Value = serde_json::from_str(&text).unwrap();
                let mut ids: Vec<String> = v["plans"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|p| p["id"].as_str().unwrap().to_owned())
                    .collect();
                ids.sort();
                ids
            };
            let of = |mut ids: Vec<String>| {
                ids.sort();
                ids
            };
            let in_child = w.attach(b, &child).await;
            let got = seen(
                w.tool(&in_child.who, "work_status", json!({}))
                    .await
                    .unwrap(),
            );
            assert_eq!(
                got,
                of(vec![around.clone(), inside.clone()]),
                "not {beside}"
            );
            w.f.end_now().await;
        })
    })
    .unwrap();
}

// ---- Task 10: the role at attach, the bound table, scope and actor ----

/// [MP-1] A bridge attached from a linked worktree of a bound project has the binding's role.
#[test]
fn attach_fills_the_role_from_a_user_binding() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            w.bind("claude", &w.root, "worker").await;
            git_on(&w.root, &["worktree", "add", "-q", "../wt", "-b", "x"]).await;
            let a = w.attach(b, &w.dir.path().join("wt")).await;
            assert_eq!(a.who.outside_role(), Some(Role::Worker));
            assert!(a.guard.is_some());
            let id = a.who.id().unwrap();
            let held = w.f.core.outside.get(id).unwrap();
            assert_eq!(
                (held.kind.as_str(), held.root.clone()),
                ("claude", w.root.clone())
            );
            let (who, ctx) = who_for(&w.f, &agent(id)).await.unwrap();
            assert_eq!(
                (
                    who.role,
                    who.agent.as_deref(),
                    ctx.session.as_deref(),
                    ctx.plan
                ),
                (Some(Role::Worker), Some("ext:claude"), Some(id), None)
            );
            assert!(ctx.project.is_some());
            // the guard's drop detaches the bridge
            drop(a.guard);
            assert!(w.f.core.outside.get(id).is_none());
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// [MP-1] Without a binding the bridge has no role, and the gate refuses it.
#[test]
fn attach_without_a_binding_has_no_role() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            let a = w.attach(b, &w.root).await;
            assert_eq!(a.who.outside_role(), None);
            let id = a.who.id().unwrap();
            let e = who_for(&w.f, &agent(id)).await.unwrap_err();
            assert_eq!(
                (e.code, e.message.as_str()),
                (ErrorCode::NotAllowed, NOT_BOUND)
            );
            // nothing is open to it, the tools' list is today's
            let names = |l: crate::sessions::ToolList| {
                l.iter().map(|t| t.name().to_owned()).collect::<Vec<_>>()
            };
            let today: Vec<String> = verk::tools().iter().map(|t| t.name().to_owned()).collect();
            assert_eq!(names(w.list_for(&a.who).await), today);
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// The hello's answer waits for no commit: a bridge in a folder that is no repository has no project, so the attach
/// writes nothing to the project table (a disk that is busy took 12 s for it, past the bridge's 5 s).
#[test]
fn an_attach_in_a_folder_that_is_no_repository_writes_nothing() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            let plain = w.dir.path().join("plain");
            eitri::fs::create_dir_all(b, &plain).unwrap();
            let before = w.f.door().projects().await.unwrap();
            let a = w.attach(b, &plain).await;
            assert_eq!(a.who.outside_role(), None);
            let after = w.f.door().projects().await.unwrap();
            assert_eq!(
                before.iter().map(|p| &p.id).collect::<Vec<_>>(),
                after.iter().map(|p| &p.id).collect::<Vec<_>>(),
                "the attach made a project of the folder"
            );
            // a repository is still a project, made at its first attach
            let a = w.attach(b, &w.other).await;
            assert_eq!(a.who.outside_role(), None);
            let other = w.f.door().projects().await.unwrap();
            assert_eq!(
                other.len(),
                after.len() + 1,
                "the repository was not placed"
            );
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// [MP-1] A binding for another kind, or for another project, gives nothing.
#[test]
fn a_binding_for_another_kind_or_root_gives_nothing() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            w.bind("codex", &w.root, "manager").await;
            w.bind("claude", &w.other, "manager").await;
            let a = w.attach(b, &w.root).await;
            assert_eq!(a.who.outside_role(), None);
            assert!(who_for(&w.f, &agent(a.who.id().unwrap())).await.is_err());
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// [Review Focus 2] An unbind reaches a bridge that is open: its next call is refused.
#[test]
fn an_unbind_applies_to_a_live_bridge_at_its_next_call() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            let row = w.bind("claude", &w.root, "worker").await;
            let a = w.attach(b, &w.root).await;
            assert_eq!(a.who.outside_role(), Some(Role::Worker));
            let id = a.who.id().unwrap().to_owned();
            let written = w
                .exec(&id, "plans/write", w.new_plan("docs/plans/org/mine.md"))
                .await
                .unwrap();
            let plan = written["plan"].as_str().unwrap().to_owned();
            assert!(
                w.exec(&id, "plans/get", json!({"plan": plan}))
                    .await
                    .is_ok()
            );
            let p: UnbindParams = serde_json::from_value(json!({"id": row.id})).unwrap();
            assert!(unbind(&w.f, &user(), p).await.unwrap());
            // the bridge still holds the role it was attached with; the hub reads the binding again
            assert_eq!(a.who.outside_role(), Some(Role::Worker));
            for (method, p) in [
                ("plans/get", json!({"plan": plan})),
                (
                    "plans/write",
                    json!({"plan": plan, "tasks": [{"number": "2", "title": "two"}]}),
                ),
                ("records/read", json!({"record": plan})),
            ] {
                let e = w.exec(&id, method, p).await.unwrap_err();
                assert_eq!(e, NOT_BOUND, "{method}");
            }
            let e = w
                .tool(&a.who, "plan_read", json!({"plan": plan}))
                .await
                .unwrap_err();
            // the tool's guard reads the binding first (Doc A F1) and names the bind command
            assert!(
                e.contains("plan_read needs the user's binding for claude agents"),
                "{e}"
            );
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// [Review Focus 5] An `ext:` id no bridge holds is refused, never taken for a worker.
#[test]
fn an_unknown_ext_id_is_refused_not_a_worker() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let w = world().await;
        w.bind("claude", &w.root, "worker").await;
        let ghost = "ext:claude:9-abcdef";
        let e = who_for(&w.f, &agent(ghost)).await.unwrap_err();
        assert_eq!(
            (e.code, e.message.as_str()),
            (ErrorCode::NotAllowed, NOT_BOUND)
        );
        assert!(scope_of(&w.f, ghost).await.is_err());
        for (method, p) in [
            ("plans/write", w.new_plan("docs/plans/org/ghost.md")),
            ("records/read", json!({"record": "spec:x"})),
        ] {
            assert_eq!(
                w.exec(ghost, method, p).await.unwrap_err(),
                NOT_BOUND,
                "{method}"
            );
        }
        assert!(!eitri::fs::present_async(&w.root.join("docs/plans/org/ghost.md")).await);
        // a session id the hub does not hold keeps today's worker column
        let (who, _) = who_for(&w.f, &agent("s-gone")).await.unwrap();
        assert_eq!(who.role, Some(Role::Worker));
        w.f.end_now().await;
    })
}

/// [MP-1] An outside agent's write is a tx with its own actor, of class `ext`, and `graph revert --tx` undoes it.
#[test]
fn an_outside_write_is_a_tx_with_its_ext_actor() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            w.bind("claude", &w.root, "worker").await;
            let a = w.attach(b, &w.root).await;
            let id = a.who.id().unwrap().to_owned();
            let written = w
                .exec(&id, "plans/write", w.new_plan("docs/plans/org/mine.md"))
                .await
                .unwrap();
            let tx = written["tx"].as_i64().unwrap();
            let plan = written["plan"].as_str().unwrap().to_owned();
            let row =
                w.f.writer
                    .db
                    .read(move |c| {
                        Ok(c.query_row(
                            "select actor, class, session from tx where id = ?1",
                            [tx],
                            |r| {
                                Ok((
                                    r.get::<_, String>(0)?,
                                    r.get::<_, String>(1)?,
                                    r.get::<_, Option<String>>(2)?,
                                ))
                            },
                        )?)
                    })
                    .await
                    .unwrap();
            assert_eq!(row, (id.clone(), "ext".to_owned(), Some(id.clone())));
            let revert: Params =
                Params::GraphRevert(serde_json::from_value(json!({"tx": tx})).unwrap());
            let coord = w.f.mcp.coord();
            let r = crate::graph::serve(
                &w.f.writer,
                &coord,
                stjorn::graph::Moves::default(),
                None,
                &w.f.settings,
                &user(),
                revert,
            )
            .await;
            match r {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => panic!("the revert: {}", e.message),
                Err(_) => panic!("graph/revert is not graph::serve's"),
            }
            let gone =
                w.f.writer
                    .db
                    .read(move |c| {
                        Ok(urdr::graph::entity::by_id(c, &plan)?
                            .is_none_or(|e| e.retired_tx.is_some()))
                    })
                    .await
                    .unwrap();
            assert!(gone, "the revert retired the plan");
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// The outside methods are the concatenation of each area's slice (the record area's and the streams'), and the outside
/// tool names are the tool table's `process` rows.
#[test]
fn the_outside_list_is_the_concatenation_of_the_area_slices() {
    assert_eq!(
        outside_methods(),
        [OUTSIDE_RECORD_METHODS, OUTSIDE_STREAM_METHODS].concat()
    );
    assert_eq!(
        verk::outside_tool_names(),
        verk::table::names_of(verk::ToolTier::Process)
    );
    assert_eq!(
        outside_methods(),
        [
            "plans/get",
            "plans/write",
            "records/read",
            "records/write",
            "streams/text",
            "streams/edit"
        ]
    );
}

/// [Review Focus 5] Through the tools' `exec` an outside actor reaches only the listed methods.
#[test]
fn an_outside_actor_reaches_only_the_listed_methods_through_exec() {
    saman::entry(|b| {
    saman::Executor::new(2).unwrap().block_on(async move {
        let w = world().await;
        w.bind("claude", &w.root, "manager").await;
        let a = w.attach(b, &w.root).await;
        let id = a.who.id().unwrap();
        for (method, p) in [
            ("exec/start", json!({"argv": ["true"], "cwd": w.root})),
            (
                "outside/bind",
                json!({"kind": "claude", "root": w.root, "role": "manager"}),
            ),
            ("outside/bindings", json!({})),
            ("agents/list", json!({})),
            ("job/propose", json!({"plan": "plan:x"})),
            // the user's doors (`ratatoskr card|message|task|plan`, `graph forget|grants|settings`): never an agent's
            ("cards/settle", json!({"card": 1, "choice": "yes"})),
            ("messages/send", json!({"recipient": "user", "text": "x"})),
            (
                "tasks/write",
                json!({"op": "update", "id": "task:x", "ver": 1, "status": "done"}),
            ),
            ("graph/put-parsed", json!({"gone": []})),
            ("graph/grants", json!({"list": {}})),
            // a write grant, its edit and its revoke: an outside agent never widens its own rights
            (
                "graph/grants",
                json!({"grant": {"who": "any-outside", "what": "project:1", "access": "task-write", "ops": ["status.done"]}}),
            ),
            (
                "graph/grants",
                json!({"edit": {"id": "grant:x", "ops": ["status.done"]}}),
            ),
            ("graph/grants", json!({"revoke": "grant:x"})),
            ("graph/settings", json!({})),
            (
                "graph/settings",
                json!({"set": {"only_user_closes": false}}),
            ),
            ("records/status", json!({})),
            ("records/conflict", json!({"id": "record:x"})),
            ("records/resolve", json!({"id": "record:x", "keep": "file"})),
            ("graph/excise", json!({"target": 1, "reason": "x"})),
            ("graph/revert", json!({"tx": 1})),
            ("job/approve", json!({"id": "job-1"})),
        ] {
            let e = w.exec(id, method, p).await.unwrap_err();
            assert!(e.contains("not open to an outside agent"), "{method}: {e}");
        }
        // each listed method passes the allowlist (what it answers beyond that is the method's own business)
        for method in outside_methods() {
            if let Err(e) = w.exec(id, method, json!({})).await {
                assert!(!e.contains("not open to an outside agent"), "{method}: {e}");
            }
        }
        w.f.end_now().await;
    })
}).unwrap();
}

/// [Review Focus 3] A record of no project whose file lies under the agent's project root is its project's (for a
/// bound outside agent and for a session alike); one under another project's root is not.
#[test]
fn an_imported_record_of_the_project_is_the_agents_and_one_outside_is_not() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            let mine = w.project(&w.root).await;
            let theirs = w.project(&w.other).await;
            let here = w.user_plan(&mine, "docs/plans/org/users.md").await;
            let there = w.user_plan(&theirs, "docs/plans/other/users.md").await;
            w.bind("claude", &w.root, "worker").await;
            let a = w.attach(b, &w.root).await;
            let id = a.who.id().unwrap();
            let got = w
                .exec(id, "plans/get", json!({"plan": here}))
                .await
                .unwrap();
            assert_eq!(got["tasks"].as_array().map(Vec::len), Some(1), "{got}");
            assert!(
                w.exec(id, "plans/get", json!({"plan": there}))
                    .await
                    .is_err()
            );
            // a session of the project reaches it the same way
            let session = Scope::Project {
                id: Some(mine),
                root: Some(w.root.clone()),
                jobs: Vec::new(),
                sessions: vec!["s-1".into()],
            };
            let r =
                w.f.writer
                    .db
                    .read(move |c| {
                        let e = |id: &str| urdr::graph::entity::by_id(c, id).unwrap().unwrap();
                        Ok((
                            session.allows_ent(c, &e(&here)).is_ok(),
                            session.allows_ent(c, &e(&there)).is_ok(),
                        ))
                    })
                    .await
                    .unwrap();
            assert_eq!(r, (true, false));
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// [Review Focus 3] Another project's plan is refused to a bound agent before the matrix is asked (no card).
#[test]
fn another_projects_plan_is_refused_to_a_bound_agent() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            let theirs = w.project(&w.other).await;
            let there = w.user_plan(&theirs, "docs/plans/other/users.md").await;
            w.bind("claude", &w.root, "worker").await;
            let a = w.attach(b, &w.root).await;
            let id = a.who.id().unwrap();
            let e = w
                .exec(
                    id,
                    "plans/write",
                    json!({"plan": there, "tasks": [{"number": "2", "title": "x"}]}),
                )
                .await
                .unwrap_err();
            assert!(
                e.contains("another") || e.contains("outside your project"),
                "{e}"
            );
            assert!(
                w.exec(id, "plans/get", json!({"plan": there}))
                    .await
                    .is_err()
            );
            // nor may its new plan name the other project
            let mut p = w.new_plan("docs/plans/org/mine.md");
            p["project"] = json!(theirs);
            assert!(w.exec(id, "plans/write", p).await.is_err());
            assert_eq!(w.cards().await, 0);
            w.f.end_now().await;
        })
    })
    .unwrap();
}

// ---- Task 11: the tools opened ----

/// [MP-3] A bound outside agent's list is every outside agent's and the four plan and record tools.
#[test]
fn a_bound_outside_agent_lists_the_four_tools() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            w.bind("claude", &w.root, "worker").await;
            let a = w.attach(b, &w.root).await;
            let names = tool_names(&w.list_for(&a.who).await);
            let mut want: Vec<String> = verk::tools().iter().map(|t| t.name().to_owned()).collect();
            want.extend(verk::outside_tool_names().iter().map(|s| (*s).to_owned()));
            assert_eq!(names, want);
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// [MP-3] An unbound one keeps today's list.
#[test]
fn an_unbound_one_lists_todays_tools() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            let a = w.attach(b, &w.other).await;
            let names = tool_names(&w.list_for(&a.who).await);
            let today: Vec<String> = verk::tools().iter().map(|t| t.name().to_owned()).collect();
            assert_eq!(names, today);
            assert!(
                !names
                    .iter()
                    .any(|n| verk::outside_tool_names().contains(&n.as_str()))
            );
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// An `any` binding binds every kind in its project; a binding for one kind wins over it for that kind.
#[test]
fn an_any_binding_binds_every_kind_and_a_kind_binding_wins() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            let row = w.bind("any", &w.root, "manager").await;
            assert_eq!(row.id, bindings::binding_id("any", &w.root));
            assert!(row.id.starts_with("binding:any-"), "{}", row.id);
            for (kind, pid) in [("claude", 11), ("codex", 12), ("zed", 13)] {
                let a = w.attach_kind(b, kind, pid, &w.root).await;
                assert_eq!(a.who.outside_role(), Some(Role::Manager), "{kind}");
            }
            // a binding for claude wins for claude, and codex still has the any binding's role
            w.bind("claude", &w.root, "worker").await;
            let claude = w.attach_kind(b, "claude", 21, &w.root).await;
            let codex = w.attach_kind(b, "codex", 22, &w.root).await;
            assert_eq!(claude.who.outside_role(), Some(Role::Worker));
            assert_eq!(codex.who.outside_role(), Some(Role::Manager));
            // another project has no binding at all
            let other = w.attach_kind(b, "claude", 23, &w.other).await;
            assert_eq!(other.who.outside_role(), None);
            // no bridge is of the kind `any`
            assert!(Identity::outside("any", 1, Some(1.0), None).is_err());
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// A record counts as own for every outside agent under the same binding (another process, another kind), and a
/// record of the user, or of an agent under another binding, still asks.
#[test]
fn a_record_is_own_for_every_agent_under_the_same_binding() {
    saman::entry(|b2| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            w.bind("any", &w.root, "worker").await;
            let a = w.attach_kind(b2, "claude", 31, &w.root).await;
            let b = w.attach_kind(b2, "codex", 32, &w.root).await;
            let made = w
                .tool(&a.who, "plan_write", w.new_plan("docs/plans/org/mine.md"))
                .await
                .unwrap();
            let plan = serde_json::from_str::<Value>(&made).unwrap()["plan"]
                .as_str()
                .unwrap()
                .to_owned();
            // bridge B (another kind, another process) changes it: no card
            let change = json!({"plan": plan, "tasks": [{"number": "1", "title": "one, by B"}]});
            let r = w.tool(&b.who, "plan_write", change).await;
            assert!(r.is_ok(), "{r:?}");
            assert_eq!(w.cards().await, 0);
            // the user's plan still asks, for either
            let project = w.project(&w.root).await;
            let users = w.user_plan(&project, "docs/plans/org/users.md").await;
            let touch = json!({"plan": users, "tasks": [{"number": "1", "title": "one, by B"}]});
            let r = w.tool(&b.who, "plan_write", touch).await;
            assert!(r.is_err(), "{r:?}");
            assert!(w.cards().await > 0);
            // a plan of an agent under another binding (a binding for codex) is not B's own either
            w.bind("codex", &w.root, "worker").await;
            let c = w.attach_kind(b2, "codex", 33, &w.root).await;
            let before = w.cards().await;
            let again = json!({"plan": plan, "tasks": [{"number": "1", "title": "one, by C"}]});
            let r = w.tool(&c.who, "plan_write", again).await;
            assert!(r.is_err(), "{r:?}");
            assert!(w.cards().await > before);
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// A bound agent is served the tier its bridge asked for: `core` has no plan or process tool, `process` (the default)
/// has them, `full` has all of `process`'s; an unbound one has today's tools at every tier.
#[test]
fn a_bound_agent_is_served_the_tier_its_bridge_asked_for() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            use verk::ToolTier;
            let w = world().await;
            w.bind("claude", &w.root, "worker").await;
            let a = w.attach(b, &w.root).await;
            let (core, process, full) = (
                tool_names(&w.list_at(&a.who, ToolTier::Core).await),
                tool_names(&w.list_at(&a.who, ToolTier::Process).await),
                tool_names(&w.list_at(&a.who, ToolTier::Full).await),
            );
            assert!(!core.iter().any(|n| n == "plan_write" || n == "work_next"));
            assert!(process.iter().any(|n| n == "plan_write"));
            assert!(process.iter().any(|n| n == "work_next"));
            assert_eq!(process, tool_names(&w.list_for(&a.who).await));
            assert!(process.iter().all(|n| full.contains(n)));
            let other = w.attach(b, &w.other).await;
            let today = tool_names(&w.list_at(&other.who, ToolTier::Core).await);
            let at_full = tool_names(&w.list_at(&other.who, ToolTier::Full).await);
            assert_eq!(today, at_full);
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// [MP-3] A bound worker's `plan_write` makes its plan and its view file, as its own tx.
#[test]
fn plan_write_by_a_bound_worker_outside_agent_creates_its_plan() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            w.bind("claude", &w.root, "worker").await;
            let a = w.attach(b, &w.root).await;
            let text = w
                .tool(&a.who, "plan_write", w.new_plan("docs/plans/org/mine.md"))
                .await
                .unwrap();
            let v: Value = serde_json::from_str(&text).unwrap();
            assert!(eitri::fs::is_file_async(&w.root.join("docs/plans/org/mine.md")).await);
            let tx = v["tx"].as_i64().unwrap();
            let actor: String =
                w.f.writer
                    .db
                    .read(move |c| {
                        Ok(c.query_row("select actor from tx where id = ?1", [tx], |r| r.get(0))?)
                    })
                    .await
                    .unwrap();
            assert_eq!(actor, a.who.id().unwrap());
            // its own plan: a later change needs no card
            let plan = v["plan"].as_str().unwrap();
            let r = w
                .tool(
                    &a.who,
                    "plan_write",
                    json!({"plan": plan, "tasks": [{"number": "1", "title": "one, again"}]}),
                )
                .await;
            assert!(r.is_ok(), "{r:?}");
            assert_eq!(w.cards().await, 0);
            let read = w
                .tool(&a.who, "plan_read", json!({"plan": plan}))
                .await
                .unwrap();
            assert!(read.contains("one, again"), "{read}");
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// [MP-3] A bound chat never changes the graph (the chat column's `graph.change` is Never).
#[test]
fn a_bound_chat_outside_agent_cannot_change_the_graph() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            w.bind("claude", &w.root, "chat").await;
            let a = w.attach(b, &w.root).await;
            let e = w
                .tool(&a.who, "plan_write", w.new_plan("docs/plans/org/mine.md"))
                .await
                .unwrap_err();
            // the guard refuses it by the tool's row, before the matrix (Doc A F1)
            assert!(e.contains(verk::guard::CHAT_CHANGES_NO_RECORD), "{e}");
            assert!(!eitri::fs::present_async(&w.root.join("docs/plans/org/mine.md")).await);
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// [MP-2] Rewriting the user's own spec asks the user (one card) and writes nothing.
#[test]
fn records_write_on_a_users_spec_asks_and_writes_nothing() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            let mine = w.project(&w.root).await;
            let (spec, version) = w.user_spec(&mine, "docs/specs/org/users.md").await;
            let file = w.root.join("docs/specs/org/users.md");
            let before = eitri::fs::read_to_string_async(&file).await.unwrap();
            w.bind("claude", &w.root, "worker").await;
            let a = w.attach(b, &w.root).await;
            let read = w
                .tool(&a.who, "records_read", json!({"record": spec}))
                .await
                .unwrap();
            assert!(read.contains("Because."), "{read}");
            let e = w
                .tool(
                    &a.who,
                    "records_write",
                    json!({"record": spec, "kind": "spec", "base_version": version,
                   "sections": [{"heading": "Why", "body": "Rewritten.\n"}]}),
                )
                .await
                .unwrap_err();
            assert!(
                e.starts_with("the matrix asks the user first (card "),
                "{e}"
            );
            assert_eq!(w.cards().await, 1);
            assert_eq!(
                eitri::fs::read_to_string_async(&file).await.unwrap(),
                before
            );
            let again = w
                .tool(&a.who, "records_read", json!({"record": spec}))
                .await
                .unwrap();
            let v: Value = serde_json::from_str(&again).unwrap();
            assert_eq!(v["version"], json!(version));
            w.f.end_now().await;
        })
    })
    .unwrap();
}

impl World {
    /// The user's `task-write` grant for every outside agent of KIND on WHAT, for OPS.
    async fn write_grant(&self, kind: &str, what: norn::grants::What, ops: &[&str]) {
        let (who, ops) = (
            norn::grants::Who::Kind(kind.into()),
            ops.iter().map(|o| (*o).to_owned()).collect::<Vec<_>>(),
        );
        self.f
            .writer
            .write(&user(), "graph/grants", move |tx| {
                Ok(norn::grants::create_task_write(tx, who, what, ops, None)?)
            })
            .await
            .unwrap();
    }

    async fn only_user_closes(&self, on: bool) {
        let settings = self.f.settings.clone();
        crate::clock::blocking(move |b| settings.set_only_user_closes(b, on, None))
            .await
            .unwrap()
            .unwrap();
    }
}

/// A user's `status.done` grant for the plan opens the done the matrix keeps Never, for that plan's tasks only, and
/// "only I close my tasks" makes it inert; with no grant the answer is the matrix's, as before.
#[test]
fn a_status_done_grant_lets_an_outside_agent_mark_done_under_it() {
    saman::entry(|b| {
    saman::Executor::new(2).unwrap().block_on(async move {
    let w = world().await;
    w.bind("claude", &w.root, "manager").await;
    let a = w.attach(b, &w.root).await;
    let mut plans = Vec::new();
    for rel in ["docs/plans/org/one.md", "docs/plans/org/two.md"] {
        let written = w.tool(&a.who, "plan_write", w.new_plan(rel)).await.unwrap();
        plans.push(
            serde_json::from_str::<Value>(&written).unwrap()["plan"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    let done = |plan: &str| json!({"plan": plan, "tasks": [{"number": "1", "status": "done"}]});
    let e = w
        .tool(&a.who, "plan_write", done(&plans[0]))
        .await
        .unwrap_err();
    assert!(e.contains("marking a task done asks the user first"), "{e}");
    let id = plans[0].clone();
    w.write_grant("claude", norn::grants::What::Plan(id), &["status.done"])
        .await;
    // under the plan: done; the other plan and a codex-kind agent are not covered
    w.tool(&a.who, "plan_write", done(&plans[0])).await.unwrap();
    let e = w
        .tool(&a.who, "plan_write", done(&plans[1]))
        .await
        .unwrap_err();
    assert!(e.contains("marking a task done asks the user first"), "{e}");
    let status: String = {
        let p = plans[0].clone();
        w.f.writer
            .db
            .read(move |c| {
                Ok(c.query_row(
                    "select t.status from entity t join link l on l.dst = t.n join entity p on p.n = l.src \
                     where p.id = ?1 and l.kind = 'parent_of' and t.kind = 'task'",
                    [&p],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap()
    };
    assert_eq!(status, "done");
    // inert while only the user closes
    w.only_user_closes(true).await;
    let e = w
        .tool(&a.who, "plan_write", done(&plans[0]))
        .await
        .unwrap_err();
    assert!(e.contains("marking a task done asks the user first"), "{e}");
    w.f.end_now().await;
})
}).unwrap();
}

/// `my_grants` answers an outside agent the active grants that apply to it (its kind's, any outside agent's) and no
/// other: not another kind's, not a session's, not a revoked one.
#[test]
fn my_grants_lists_only_the_callers_own() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            use norn::grants::{self, What, Who};
            let w = world().await;
            w.bind("claude", &w.root, "manager").await;
            let a = w.attach(b, &w.root).await;
            let none = w.tool(&a.who, "my_grants", json!({})).await.unwrap();
            assert!(none.contains("no grants apply"), "{none}");
            let written = w
                .tool(&a.who, "plan_write", w.new_plan("docs/plans/org/one.md"))
                .await
                .unwrap();
            let plan = serde_json::from_str::<Value>(&written).unwrap()["plan"]
                .as_str()
                .unwrap()
                .to_owned();
            let make = |who: Who, ops: &[&str]| {
                let (what, ops) = (
                    What::Plan(plan.clone()),
                    ops.iter().map(|o| (*o).to_owned()).collect::<Vec<_>>(),
                );
                let writer = w.f.writer.clone();
                async move {
                    writer
                        .write(&user(), "graph/grants", move |tx| {
                            Ok(grants::create_task_write(tx, who, what, ops, None)?)
                        })
                        .await
                        .unwrap()
                        .id
                }
            };
            let mine = make(Who::Kind("claude".into()), &["note"]).await;
            let anyone = make(Who::AnyOutside, &["status.done"]).await;
            let other_kind = make(Who::Kind("codex".into()), &["note"]).await;
            let a_session = make(Who::Session("s-other".into()), &["note"]).await;
            let revoked = make(Who::Kind("claude".into()), &["claim"]).await;
            let id = revoked.clone();
            w.f.writer
                .write(&user(), "graph/grants", move |tx| {
                    Ok(grants::revoke(tx, &id)?)
                })
                .await
                .unwrap();
            let text = w.tool(&a.who, "my_grants", json!({})).await.unwrap();
            for own in [&mine, &anyone] {
                assert!(text.contains(own.as_str()), "{own} in {text}");
            }
            for not in [&other_kind, &a_session, &revoked] {
                assert!(!text.contains(not.as_str()), "{not} in {text}");
            }
            assert!(text.starts_with("2 grants apply to you"), "{text}");
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// [MP-2] An outside agent's done is a card, never a write, and it never approves a record, whatever its role.
#[test]
fn an_outside_agent_only_asks_to_mark_done() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            w.bind("claude", &w.root, "manager").await;
            let a = w.attach(b, &w.root).await;
            let written = w
                .tool(&a.who, "plan_write", w.new_plan("docs/plans/org/mine.md"))
                .await
                .unwrap();
            let plan = serde_json::from_str::<Value>(&written).unwrap()["plan"]
                .as_str()
                .unwrap()
                .to_owned();
            let e = w
                .tool(
                    &a.who,
                    "plan_write",
                    json!({"plan": plan, "tasks": [{"number": "1", "status": "done"}]}),
                )
                .await
                .unwrap_err();
            // a done is an Ask at most for an outside agent: a card, and nothing is written until the user answers
            assert!(e.contains("asks the user first"), "{e}");
            let cards = w.cards().await;
            assert_eq!(cards, 1);
            let e = w
                .tool(
                    &a.who,
                    "records_write",
                    json!({"kind": "spec", "path": "docs/specs/org/mine.md", "title": "Mine",
                   "status": "approved", "sections": [], "base_version": 0}),
                )
                .await
                .unwrap_err();
            assert!(e.starts_with("an agent may not approve a record"), "{e}");
            assert!(!eitri::fs::present_async(&w.root.join("docs/specs/org/mine.md")).await);
            assert_eq!(w.cards().await, cards, "the approval made no card");
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// Agents never defer: `parked` is the user's, through plan_write too.
#[test]
fn an_outside_agent_never_parks() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            w.bind("claude", &w.root, "manager").await;
            let a = w.attach(b, &w.root).await;
            let written = w
                .tool(&a.who, "plan_write", w.new_plan("docs/plans/org/mine.md"))
                .await
                .unwrap();
            let plan = serde_json::from_str::<Value>(&written).unwrap()["plan"]
                .as_str()
                .unwrap()
                .to_owned();
            let e = w
                .tool(
                    &a.who,
                    "plan_write",
                    json!({"plan": plan, "tasks": [{"number": "1", "status": "parked"}]}),
                )
                .await
                .unwrap_err();
            assert!(e.contains("agents never defer"), "{e}");
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// An entity ID written by ACTOR (class CLASS) with DATA: its `n`.
async fn entity_by(
    w: &World,
    actor: &str,
    class: urdr::graph::Class,
    id: &str,
    kind: &str,
    data: Value,
) -> i64 {
    use urdr::graph::entity::{EntityNew, Origin};
    let (id, kind) = (id.to_owned(), kind.to_owned());
    w.f.writer
        .db
        .write(urdr::graph::TxMeta::new(actor, class, "test"), move |tx| {
            Ok(urdr::graph::entity::create(
                tx,
                EntityNew {
                    id,
                    kind,
                    home: Home::found(None, "a fixture"),
                    title: Some("t".into()),
                    status: Some("active".into()),
                    body: None,
                    priority: None,
                    assignee: None,
                    data,
                    origin: Origin::Recorded,
                    source: None,
                },
            )?
            .n)
        })
        .await
        .unwrap()
}

/// [review] An id that is its pid alone (no start time) owns nothing: a later process with that pid is another.
#[test]
fn a_pid_alone_id_owns_nothing() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let w = world().await;
        w.bind("claude", &w.root, "worker").await;
        let me = Ownership {
            binding: bindings::binding_id("claude", &w.root),
            root: w.root.clone(),
        };
        let ext = urdr::graph::Class::Ext;
        let alone = entity_by(&w, "ext:claude:42", ext, "note:a", "note", json!({})).await;
        let hashed = entity_by(&w, "ext:claude:42-abcdef", ext, "note:b", "note", json!({})).await;
        let r =
            w.f.writer
                .db
                .read(move |c| {
                    Ok((
                        own_record(c, &[alone], &me)?,
                        own_record(c, &[hashed], &me)?,
                        own_record(c, &[], &me)?,
                    ))
                })
                .await
                .unwrap();
        assert_eq!(r, (false, true, false));
        w.f.end_now().await;
    })
}

/// A record counts as own for every outside agent under the same binding, whatever its process or kind, and for no one
/// else: the user's, a hub agent's, an agent under another binding's, and (once the binding is gone) none.
#[test]
fn ownership_is_per_binding_not_per_process_or_kind() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let w = world().await;
        w.bind("any", &w.root, "worker").await;
        let me = Ownership {
            binding: bindings::binding_id("any", &w.root),
            root: w.root.clone(),
        };
        let ext = urdr::graph::Class::Ext;
        let by_claude =
            entity_by(&w, "ext:claude:42-aaaaaa", ext, "note:a", "note", json!({})).await;
        let by_codex = entity_by(&w, "ext:codex:77-bbbbbb", ext, "note:b", "note", json!({})).await;
        let by_user = entity_by(
            &w,
            "user",
            urdr::graph::Class::User,
            "note:c",
            "note",
            json!({}),
        )
        .await;
        let by_hub = entity_by(
            &w,
            "agent:s-1",
            urdr::graph::Class::Agent,
            "note:d",
            "note",
            json!({}),
        )
        .await;
        // codex has a binding of its own: its records are no longer the any binding's
        w.bind("codex", &w.root, "worker").await;
        let (a, b, u, h) = {
            let me = me.clone();
            w.f.writer
                .db
                .read(move |c| {
                    Ok((
                        own_record(c, &[by_claude], &me)?,
                        own_record(c, &[by_codex], &me)?,
                        own_record(c, &[by_user], &me)?,
                        own_record(c, &[by_hub], &me)?,
                    ))
                })
                .await
                .unwrap()
        };
        assert_eq!((a, b, u, h), (true, false, false, false));
        // the kind binding wins over the any binding for its kind
        let codex = bindings::binding_id("codex", &w.root);
        let codex_me = Ownership {
            binding: codex,
            root: w.root.clone(),
        };
        let c =
            w.f.writer
                .db
                .read(move |c| own_record(c, &[by_codex], &codex_me))
                .await
                .unwrap();
        assert!(c);
        w.f.end_now().await;
    })
}

/// [review] A binding entity another writer made never counts, and `outside/bind` says so instead of answering a
/// binding that gives nothing.
#[test]
fn bind_refuses_a_binding_another_writer_made() {
    saman::entry(|b| {
    saman::Executor::new(2).unwrap().block_on(async move {
    let w = world().await;
    // the hub's guard refuses any other writer of a binding ...
    let id = bindings::binding_id("claude", &w.root);
    let (bid, root) = (id.clone(), w.root.clone());
    let refused =
        w.f.writer
            .db
            .write(
                urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "test"),
                move |tx| {
                    Ok(urdr::graph::entity::create(
                        tx,
                        urdr::graph::entity::EntityNew {
                            id: bid,
                            kind: "binding".into(),
                            home: Home::found(None, "a fixture"),
                            title: None,
                            status: Some("active".into()),
                            body: None,
                            priority: None,
                            assignee: None,
                            data: json!({"kind": "claude", "root": root, "role": "manager"}),
                            origin: urdr::graph::entity::Origin::Recorded,
                            source: None,
                        },
                    )?
                    .n)
                },
            )
            .await;
    assert!(refused.is_err(), "{refused:?}");
    // ... so one is made by hand in the file: the user's binding whose first tx is then not the user's
    w.bind("claude", &w.root, "manager").await;
    let file = w.dir.path().join("hub").join("work.db");
    let raw = urdr::open_fixture(&file).unwrap();
    let n = raw
        .execute(
            "update tx set class = 'system' where id = (select created_tx from entity where id = ?1)",
            [&id],
        )
        .unwrap();
    assert_eq!(n, 1);
    drop(raw);
    let e = bind_in(
        &w.f,
        &user(),
        bind_params("claude", &w.root, "worker"),
        None,
    )
    .await
    .unwrap_err();
    assert!(e.message.contains("never counts"), "{}", e.message);
    let a = w.attach(b, &w.root).await;
    assert_eq!(a.who.outside_role(), None);
    w.f.end_now().await;
})
}).unwrap();
}

// ---- Task 14: the hub checks the folder a bridge claims ----

/// The refusal names both folders: the one the hello claimed and the one the bridge works in.
fn names_both(msg: &str, claimed: &Path, real: &Path) {
    assert!(
        msg.contains(&*claimed.to_string_lossy()) && msg.contains(&*real.to_string_lossy()),
        "{msg}"
    );
}

/// [Task 14] A hello that claims a bound folder the bridge does not work in gets no role, and its calls are refused
/// with both folders named.
#[test]
fn a_claimed_folder_other_than_the_bridges_is_refused() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            w.bind("claude", &w.root, "worker").await;
            let peer = w.bridge_in(b, &w.other);
            let a = w.attach_as(&w.root, peer).await;
            assert_eq!(a.who.outside_role(), None);
            let id = a.who.id().unwrap().to_owned();
            let e = who_for(&w.f, &agent(&id)).await.unwrap_err();
            assert_eq!(e.code, ErrorCode::NotAllowed);
            names_both(&e.message, &w.root, &w.other);
            let e = w
                .exec(&id, "plans/write", w.new_plan("docs/plans/org/mine.md"))
                .await
                .unwrap_err();
            names_both(&e, &w.root, &w.other);
            assert!(!eitri::fs::present_async(&w.root.join("docs/plans/org/mine.md")).await);
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// [Task 14] A claimed folder that is a symlink to the bridge's own folder is that folder.
#[test]
fn a_symlink_to_the_bridges_folder_is_accepted() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            w.bind("claude", &w.root, "worker").await;
            let link = w.dir.path().join("link");
            eitri::fs::symlink_async(&w.root, &link).await.unwrap();
            let peer = w.bridge_in(b, &w.root);
            let a = w.attach_as(&link, peer).await;
            assert_eq!(a.who.outside_role(), Some(Role::Worker));
            let (who, _) = who_for(&w.f, &agent(a.who.id().unwrap())).await.unwrap();
            assert_eq!(who.role, Some(Role::Worker));
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// [Task 14] A bridge that moves to another folder after its hello is refused at its next bound call.
#[test]
fn a_bridge_that_changes_folder_is_refused_at_its_next_call() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            use std::io::{BufRead, Write};
            let w = world().await;
            w.bind("claude", &w.root, "worker").await;
            // it moves when told, and says so once it has
            let mut kid = crate::proc::Command::new("sh")
                .args([
                    "-c",
                    r#"read go; cd "$1" && echo moved && exec sleep 600"#,
                    "sh",
                ])
                .arg(&w.other)
                .current_dir(&w.root)
                .spawn(
                    b,
                    crate::proc::Io::Pipe,
                    crate::proc::Io::Pipe,
                    crate::proc::Io::Inherit,
                )
                .unwrap();
            let (mut go, out) = (kid.stdin.take().unwrap(), kid.stdout.take().unwrap());
            let peer = w.keep(kid);
            let a = w.attach_as(&w.root, peer).await;
            assert_eq!(a.who.outside_role(), Some(Role::Worker));
            let id = a.who.id().unwrap().to_owned();
            assert!(who_for(&w.f, &agent(&id)).await.is_ok());
            writeln!(go, "go").unwrap();
            let mut line = String::new();
            std::io::BufReader::new(out).read_line(&mut line).unwrap();
            assert_eq!(line.trim(), "moved");
            let e = who_for(&w.f, &agent(&id)).await.unwrap_err();
            names_both(&e.message, &w.root, &w.other);
            let e = w
                .exec(&id, "plans/write", w.new_plan("docs/plans/org/mine.md"))
                .await
                .unwrap_err();
            names_both(&e, &w.root, &w.other);
            w.f.end_now().await;
        })
    })
    .unwrap();
}

// ---- Task 15: the user's yes lets the retry through ----

/// The card an Ask's refusal names.
fn card_in(text: &str) -> i64 {
    let at = text
        .find("(card ")
        .unwrap_or_else(|| panic!("no card in {text:?}"));
    text[at + 6..]
        .split(')')
        .next()
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("no card in {text:?}"))
}

impl World {
    /// The user answers card N with CHOICE at NOW.
    async fn settle_at(&self, n: i64, choice: &str, now: f64) {
        crate::graph::settle(&self.f.writer, &user(), n, choice.into(), now)
            .await
            .unwrap();
    }

    async fn settle(&self, n: i64, choice: &str) {
        self.settle_at(n, choice, crate::clock::wall_secs()).await;
    }

    async fn card_data(&self, n: i64) -> Value {
        self.f
            .writer
            .db
            .read(move |c| Ok(norn::write::cards::matrix_card_get(c, n)?.unwrap().data))
            .await
            .unwrap()
    }

    /// A bound worker agent attached in the project, and a plan of the user's there: (its id, the plan).
    async fn agent_and_users_plan(&self, b: &saman::Blocking) -> (Attached, String, String) {
        let mine = self.project(&self.root).await;
        let plan = self.user_plan(&mine, "docs/plans/org/users.md").await;
        self.bind("claude", &self.root, "worker").await;
        let a = self.attach(b, &self.root).await;
        let id = a.who.id().unwrap().to_owned();
        (a, id, plan)
    }

    /// PLAN's first task: (its title, its status).
    async fn task_of(&self, plan: &str) -> (String, String) {
        let plan = plan.to_owned();
        self.f
            .writer
            .db
            .read(move |c| {
                let t = &crate::runner::effects::load_view(c, &plan)?.tasks[0];
                Ok((t.title.clone(), t.status.clone()))
            })
            .await
            .unwrap()
    }

    async fn task_title(&self, plan: &str) -> String {
        self.task_of(plan).await.0
    }
}

fn retitle(plan: &str, title: &str) -> Value {
    json!({"plan": plan, "tasks": [{"number": "1", "title": title}]})
}

/// [Task 15] The user's yes lets exactly that change through once: it lands, the card is spent, and the same call
/// again asks again.
#[test]
fn a_yes_lets_the_retry_through_once() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            let (_a, id, plan) = w.agent_and_users_plan(b).await;
            let p = retitle(&plan, "changed");
            let e = w.exec(&id, "plans/write", p.clone()).await.unwrap_err();
            let n = card_in(&e);
            assert_eq!(w.cards().await, 1);
            w.settle(n, "allow").await;
            let r = w.exec(&id, "plans/write", p.clone()).await;
            assert!(r.is_ok(), "{r:?}");
            assert!(w.task_title(&plan).await.contains("changed"));
            assert!(w.card_data(n).await.get("spent").is_some());
            let e = w.exec(&id, "plans/write", p).await.unwrap_err();
            let m = card_in(&e);
            assert_ne!(m, n, "a spent yes asks again with a new card");
            assert_eq!(w.cards().await, 2);
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// [Task 15] A retry with other arguments is another change: it asks again, and the yes still covers the first.
#[test]
fn changed_arguments_ask_again() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            let (_a, id, plan) = w.agent_and_users_plan(b).await;
            let first = retitle(&plan, "changed");
            let n = card_in(&w.exec(&id, "plans/write", first.clone()).await.unwrap_err());
            w.settle(n, "allow").await;
            let e = w
                .exec(&id, "plans/write", retitle(&plan, "something else"))
                .await
                .unwrap_err();
            assert_ne!(card_in(&e), n);
            assert!(w.card_data(n).await.get("spent").is_none());
            let r = w.exec(&id, "plans/write", first).await;
            assert!(r.is_ok(), "{r:?}");
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// [Task 15] The user's no refuses the retry: no new card, nothing written.
#[test]
fn a_no_refuses_the_retry() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            let (_a, id, plan) = w.agent_and_users_plan(b).await;
            let p = retitle(&plan, "changed");
            let n = card_in(&w.exec(&id, "plans/write", p.clone()).await.unwrap_err());
            w.settle(n, "deny").await;
            let e = w.exec(&id, "plans/write", p).await.unwrap_err();
            assert!(
                e.contains("refused") && e.contains(&format!("card {n}")),
                "{e}"
            );
            assert_eq!(w.cards().await, 1);
            assert!(!w.task_title(&plan).await.contains("changed"));
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// [Task 15] A yes to a change never opens a Never cap: marking the user's task done stays refused.
#[test]
fn a_yes_never_opens_a_never_cap() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            let (_a, id, plan) = w.agent_and_users_plan(b).await;
            let p = json!({"plan": plan, "tasks": [{"number": "1", "status": "done"}]});
            let n = card_in(&w.exec(&id, "plans/write", p.clone()).await.unwrap_err());
            w.settle(n, "allow").await;
            let e = w.exec(&id, "plans/write", p).await.unwrap_err();
            assert_eq!(e, "task.done is never allowed here");
            assert_ne!(w.task_of(&plan).await.1, "done");
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// [Task 15] A yes lasts the card's window: after it the same change asks again; within it, it goes through.
#[test]
fn a_yes_ends_with_its_window() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            use crate::matrix_gate::Gate;
            let w = world().await;
            let (_a, id, plan) = w.agent_and_users_plan(b).await;
            let (who, base) = who_for(&w.f, &agent(&id)).await.unwrap();
            let ctx = crate::matrix_gate::ActionCtx {
                change: Some(norn::grants::Change::of(
                    "plans/write",
                    &plan,
                    &retitle(&plan, "x"),
                )),
                ..base
            };
            let check = |now: f64| {
                let (g, who, ctx) = (w.f.core.matrix.clone(), who.clone(), ctx.clone());
                let c = agent(&id);
                let f = w.f.clone();
                async move {
                    f.writer
                        .write(&c, "test", move |tx| {
                            g.check(tx, &who, norn::matrix::Action::GraphChange, &ctx, now)
                        })
                        .await
                        .unwrap()
                }
            };
            let now = crate::clock::wall_secs();
            let Gate::Ask(n) = check(now).await else {
                panic!("the change asks first")
            };
            w.settle_at(n, "allow", now).await;
            let window = crate::matrix_gate::DEFAULT_ONCE_WINDOW as f64;
            let Gate::Ask(m) = check(now + window + 1.0).await else {
                panic!("an ended yes asks again")
            };
            assert_ne!(m, n);
            assert_eq!(check(now + 1.0).await, Gate::Allow);
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// [Wave 3, the user's call] A no lasts the once window: within it the same change is refused with no card; after it
/// the retry makes a new card the user can answer again.
#[test]
fn a_no_lasts_the_once_window() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            use crate::matrix_gate::Gate;
            let w = world().await;
            let (_a, id, plan) = w.agent_and_users_plan(b).await;
            let (who, base) = who_for(&w.f, &agent(&id)).await.unwrap();
            let ctx = crate::matrix_gate::ActionCtx {
                change: Some(norn::grants::Change::of(
                    "plans/write",
                    &plan,
                    &retitle(&plan, "x"),
                )),
                ..base
            };
            let check = |now: f64| {
                let (g, who, ctx) = (w.f.core.matrix.clone(), who.clone(), ctx.clone());
                let c = agent(&id);
                let f = w.f.clone();
                async move {
                    f.writer
                        .write(&c, "test", move |tx| {
                            g.check(tx, &who, norn::matrix::Action::GraphChange, &ctx, now)
                        })
                        .await
                        .unwrap()
                }
            };
            let now = crate::clock::wall_secs();
            let Gate::Ask(n) = check(now).await else {
                panic!("the change asks first")
            };
            w.settle_at(n, "deny", now).await;
            let window = crate::matrix_gate::DEFAULT_ONCE_WINDOW as f64;
            let within = check(now + window - 1.0).await;
            assert!(
                matches!(&within, Gate::Never(why) if why.contains(&format!("card {n}"))),
                "{within:?}"
            );
            assert_eq!(w.cards().await, 1);
            let Gate::Ask(m) = check(now + window + 1.0).await else {
                panic!("an ended no asks again")
            };
            assert_ne!(m, n);
            // the user answers the new card: a yes now lets the change through
            w.settle_at(m, "allow", now + window + 2.0).await;
            assert_eq!(check(now + window + 3.0).await, Gate::Allow);
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// [Wave 3 review] Only the user answers an outside agent's change card: another caller's yes or no is refused and
/// the card stays open.
#[test]
fn only_the_user_answers_a_change_card() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            let (_a, id, plan) = w.agent_and_users_plan(b).await;
            let p = retitle(&plan, "changed");
            let n = card_in(&w.exec(&id, "plans/write", p.clone()).await.unwrap_err());
            for choice in ["deny", "allow"] {
                let now = crate::clock::wall_secs();
                let e = crate::graph::settle(&w.f.writer, &agent("s-other"), n, choice.into(), now)
                    .await
                    .unwrap_err();
                assert_eq!(e.code, ErrorCode::NotAllowed, "{choice}: {}", e.message);
            }
            let state: String =
                w.f.writer
                    .db
                    .read(move |c| Ok(norn::write::cards::matrix_card_get(c, n)?.unwrap().state))
                    .await
                    .unwrap();
            assert_eq!(state, "open");
            // the agent's retry still asks on the same card
            let e = w.exec(&id, "plans/write", p).await.unwrap_err();
            assert_eq!(card_in(&e), n);
            w.f.end_now().await;
        })
    })
    .unwrap();
}

// ---- ask_user, answered by the user ----

/// An outside agent asks with `ask_user`; the user answers as `ratatoskr message reply` does (`messages/send`
/// naming the question's sender and `answers` its id); the agent's `read_inbox` holds the answer.  `cards/settle`
/// is for cards (an `ask` card's settling writes an `answer` event, not a message), so it is not this path.
#[test]
fn an_outside_agents_question_is_answered_through_message_reply() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            w.bind("claude", &w.root, "worker").await;
            let a = w.attach(b, &w.root).await;
            let asked = w
                .tool(
                    &a.who,
                    "ask_user",
                    json!({"question": "Which one?", "options": ["red", "blue"]}),
                )
                .await
                .unwrap();
            let q = serde_json::from_str::<Value>(&asked).unwrap()["id"]
                .as_i64()
                .unwrap();
            // what `message reply Q TEXT` does: read the sender, send to it naming the question
            let sender: String =
                w.f.writer
                    .db
                    .read(move |c| {
                        Ok(
                            c.query_row("select sender from message where id = ?1", [q], |r| {
                                r.get(0)
                            })?,
                        )
                    })
                    .await
                    .unwrap();
            assert_eq!(Some(sender.as_str()), a.who.id());
            let p = runstav::registry::find("messages/send").unwrap();
            let params = (p.decode)(&json!({"recipient": sender, "text": "blue", "answers": q}))
                .unwrap()
                .0;
            crate::coord::serve(&w.f.writer, &user(), params)
                .await
                .unwrap_or_else(|_| panic!("messages/send is the coordination writer's"))
                .unwrap();
            let inbox = w.tool(&a.who, "read_inbox", json!({})).await.unwrap();
            let rows = serde_json::from_str::<Value>(&inbox).unwrap();
            let all = rows.as_array().cloned().unwrap_or_else(|| {
                rows["messages"]
                    .as_array()
                    .unwrap_or_else(|| panic!("inbox shape: {inbox}"))
                    .clone()
            });
            let got: Vec<&Value> = all.iter().filter(|m| m["text"] == "blue").collect();
            assert_eq!(got.len(), 1, "the answer is in the inbox: {inbox}");
            // the user is no agent: its message has no sender
            assert!(got[0]["sender"].is_null(), "{inbox}");
            // read once: the inbox is empty the second time
            let again = w.tool(&a.who, "read_inbox", json!({})).await.unwrap();
            assert!(!again.contains("blue"), "{again}");
            w.f.end_now().await;
        })
    })
    .unwrap();
}

// ---- work tracking §5.11: an outside agent's setting change is a card ----

impl World {
    /// A bound worker attached in the project (registered).
    async fn outside_worker(&self, b: &saman::Blocking) -> Attached {
        self.project(&self.root).await;
        self.bind("claude", &self.root, "worker").await;
        self.attach(b, &self.root).await
    }

    /// The open settings cards: (id, data).
    async fn setting_cards(&self) -> Vec<(i64, Value)> {
        self.f
            .writer
            .db
            .read(|c| {
                let mut st = c.prepare(
                    "select id, data from card where kind = 'access' and state = 'open' \
                     and json_extract(data, '$.setting') is not null order by id",
                )?;
                let rows =
                    st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
                Ok(rows
                    .map(|r| r.map(|(n, d)| (n, serde_json::from_str(&d).unwrap_or(Value::Null))))
                    .collect::<Result<Vec<_>, _>>()?)
            })
            .await
            .unwrap()
    }

    async fn count(&self, sql: &'static str) -> i64 {
        self.f
            .writer
            .db
            .read(move |c| Ok(c.query_row(sql, [], |r| r.get(0))?))
            .await
            .unwrap()
    }
}

fn wider() -> Value {
    json!({"scope": "global", "name": "fill-column", "value": "100", "reason": "wider lines"})
}

/// [work tracking §5.11] An outside agent's setting change asks the user on a card (its class, the setting, the old
/// and the new value, the agent's reason) and changes nothing.
#[test]
fn an_outside_settings_change_makes_a_card() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            let a = w.outside_worker(b).await;
            let r = w.tool(&a.who, "settings_change", wider()).await;
            let text = r.unwrap_or_else(|e| panic!("refused: {e}"));
            assert!(text.contains("card"), "{text}");
            let cards = w.setting_cards().await;
            assert_eq!(cards.len(), 1, "{cards:?}");
            let d = &cards[0].1;
            assert_eq!(d["class"], "ext", "{d}");
            assert_eq!(d["session"].as_str(), a.who.id(), "{d}");
            assert_eq!(d["setting"]["name"], "fill-column");
            assert_eq!(d["setting"]["value"], "100");
            assert_eq!(d["setting"]["reason"], "wider lines");
            assert!(d.get("old").is_some(), "{d}");
            assert_eq!(
                w.count("select count(*) from entity where kind = 'option'")
                    .await,
                0
            );
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// [work tracking §5.11] A security setting is refused to an outside agent outright: no card asks for it.
/// (Existing behaviour the card must not loosen: not in the red run; m20 proves the order.)
#[test]
fn a_security_setting_is_refused_without_a_card() {
    saman::entry(|b| {
    saman::Executor::new(2).unwrap().block_on(async move {
        let w = world().await;
        let a = w.outside_worker(b).await;
        let e = w
            .tool(
                &a.who,
                "settings_change",
                json!({"scope": "global", "name": "agents.hook-rules", "value": "[]", "reason": "fewer hooks"}),
            )
            .await
            .unwrap_err();
        assert!(e.contains("agents.hook-rules"), "{e}");
        assert!(w.setting_cards().await.is_empty());
        w.f.end_now().await;
    })
}).unwrap();
}

/// [work tracking §5.11] A grant the user made never lets an outside agent's change through on its own: it still
/// asks on a card, and no change is proposed.
#[test]
fn a_grant_never_skips_the_card_for_an_outside_agent() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            let a = w.outside_worker(b).await;
            let who = norn::grants::Who::Session(a.who.id().unwrap().to_owned());
            w.f.writer
                .write(&user(), "graph/grants", move |tx| {
                    Ok(norn::grants::create_options(
                        tx,
                        who,
                        norn::grants::What::OptionsGlobal,
                        Some(vec!["fill-column".into()]),
                        None,
                    )?)
                })
                .await
                .unwrap();
            let text = w
                .tool(&a.who, "settings_change", wider())
                .await
                .unwrap_or_else(|e| panic!("refused: {e}"));
            assert!(text.contains("card"), "{text}");
            assert_eq!(w.setting_cards().await.len(), 1);
            assert_eq!(
            w.count(
                "select count(*) from tx where tool = 'mcp:settings_change' and state = 'proposed'"
            )
            .await,
            0
        );
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// [work tracking §5.11] The user's yes on the card proposes the change as the outside agent's (a proposed tx of
/// class ext, its actor the agent), and the once grant is spent.
#[test]
fn card_settle_applies_it() {
    saman::entry(|b| {
    saman::Executor::new(2).unwrap().block_on(async move {
        let w = world().await;
        let a = w.outside_worker(b).await;
        w.tool(&a.who, "settings_change", wider())
            .await
            .unwrap_or_else(|e| panic!("refused: {e}"));
        let n = w.setting_cards().await.first().map(|c| c.0).unwrap();
        let coord = w.f.mcp.coord();
        stjorn::graph::settle_with(
            &w.f.writer,
            Some(&*coord),
            stjorn::graph::Moves::default(),
            &user(),
            n,
            "once".into(),
            crate::clock::wall_secs(),
        )
        .await
        .unwrap();
        let id = a.who.id().unwrap().to_owned();
        let proposed: i64 = w
            .f
            .writer
            .db
            .read(move |c| {
                Ok(c.query_row(
                    "select count(*) from tx where tool = 'mcp:settings_change' and state = 'proposed' \
                     and class = 'ext' and actor = ?1",
                    [&id],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(proposed, 1);
        assert_eq!(
            w.count(
                "select count(*) from entity where kind = 'option' and id = 'option:global:fill-column' \
                 and json_extract(data, '$.value') = '100'"
            )
            .await,
            1
        );
        w.f.end_now().await;
    })
}).unwrap();
}

/// [work tracking §5.11] The user's no changes nothing: no option, no proposed tx, the agent told.
#[test]
fn a_declined_card_changes_nothing() {
    saman::entry(|b| {
    saman::Executor::new(2).unwrap().block_on(async move {
        let w = world().await;
        let a = w.outside_worker(b).await;
        w.tool(&a.who, "settings_change", wider())
            .await
            .unwrap_or_else(|e| panic!("refused: {e}"));
        let n = w.setting_cards().await.first().map(|c| c.0).unwrap();
        let coord = w.f.mcp.coord();
        stjorn::graph::settle_with(
            &w.f.writer,
            Some(&*coord),
            stjorn::graph::Moves::default(),
            &user(),
            n,
            "refuse".into(),
            crate::clock::wall_secs(),
        )
        .await
        .unwrap();
        assert_eq!(
            w.count("select count(*) from entity where kind = 'option'")
                .await,
            0
        );
        assert_eq!(
            w.count("select count(*) from tx where tool = 'mcp:settings_change' and state = 'proposed'")
                .await,
            0
        );
        let told = w
            .count("select count(*) from message where text like 'your settings request (card %): refused%'")
            .await;
        assert_eq!(told, 1);
        w.f.end_now().await;
    })
}).unwrap();
}

/// A bound outside agent reaches the debugger through the hub as its `ext:` id: a read passes the matrix, a probe is
/// at most an ask (a card, never a pass), and an id no bridge holds is refused with the not-bound text.
#[test]
fn a_bound_outside_agent_reaches_the_debugger_and_an_unattached_id_does_not() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            w.bind("claude", &w.root, "worker").await;
            let a = w.attach(b, &w.root).await;
            let id = a.who.id().unwrap().to_owned();
            let read =
                w.f.tool_hub
                    .debug(&id, "debug_read", json!({"what": "sessions"}))
                    .await
                    .unwrap_or_else(|e| panic!("a bound agent's read was refused: {e}"));
            assert_eq!(read, json!({"sessions": []}).to_string());
            let probe = w
                .f
                .tool_hub
                .debug(
                    &id,
                    "debug_probe",
                    json!({"root": w.root, "op": "probe", "path": "a.rs", "line": 1, "expr": "x"}),
                )
                .await
                .unwrap_err();
            assert!(probe.message.contains("needs the user's yes"), "{probe}");
            let gone =
                w.f.tool_hub
                    .debug(
                        "ext:claude:1-abcdef",
                        "debug_read",
                        json!({"what": "sessions"}),
                    )
                    .await
                    .unwrap_err();
            assert!(gone.message.contains(NOT_BOUND), "{gone}");
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// A bound outside agent lists no stream tool (the edit tools are the editor's, not the MCP server's), and it still
/// reaches the stream methods through the hub as its `ext:` id: it reads a file of a stream, but not one that the user keeps
/// out, and its edit is refused for a path no plan names (the hub's streams, here with no task).
#[test]
fn a_bound_outside_agent_lists_no_stream_tool_and_reaches_the_stream_methods() {
    saman::entry(|b2| {
        saman::Executor::new(2).unwrap().block_on(async move {
            use verk::ToolTier;
            let w = world().await;
            w.bind("claude", &w.root, "worker").await;
            let a = w.attach(b2, &w.root).await;
            let names = tool_names(&w.list_at(&a.who, ToolTier::Process).await);
            assert!(!names.iter().any(|n| n.starts_with("stream_")), "{names:?}");
            let (f, at) = (w.f.clone(), w.dir.path().join("streams"));
            let svc = crate::clock::blocking(move |b| {
                f.streams.start(
                    b,
                    &at,
                    f.bus.bus().clone(),
                    &urdr::disk::Disks::default(),
                    &f.tree,
                )
            })
            .await
            .unwrap()
            .unwrap();
            let (trunk, _) = svc.open_project(&w.root, "main").await.unwrap();
            let id = a.who.id().unwrap().to_owned();
            let text = async |path: &str| {
                let p = json!({"stream": trunk.0, "path": path});
                w.exec(&id, "streams/text", p).await
            };
            // nobody has said yet what the user keeps out
            let early = text("a.rs").await.unwrap_err();
            assert!(early.contains("search is not set up"), "{early}");
            let _kept = w.search_keeps_out(&[&w.root.join("mine.rs")]).await;
            let denied = text("mine.rs").await.unwrap_err();
            assert!(denied.contains("deny-list"), "{denied}");
            let p = json!({"stream": trunk.0, "path": "mine.rs", "text": "x\n"});
            let denied = w.exec(&id, "streams/edit", p).await.unwrap_err();
            assert!(denied.contains("deny-list"), "{denied}");
            let read = text("a.rs")
                .await
                .unwrap_or_else(|e| panic!("a bound agent's read was refused: {e}"));
            assert_eq!(read["text"], json!(null), "no document at the path: {read}");
            // an edit on the trunk has no task, so no declared path: refused, and the stream has no event
            let refused = w
                .exec(
                    &id,
                    "streams/edit",
                    json!({"stream": trunk.0, "path": "a.rs", "text": "x\n"}),
                )
                .await
                .unwrap_err();
            assert!(refused.contains("declared"), "{refused}");
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// The files NAMES of the checkout ROOT, which has TEXTS on its disk since before the session SID began, claimed by it.
async fn claimed(
    svc: &Arc<laekr::streams::Service>,
    root: &Path,
    sid: &str,
    files: &[(&str, &str)],
) {
    use einherjar::history::EditHistory;
    let (tree, root, sid) = (
        laekr::streams::Sessions::new(svc.clone(), Arc::new(|_| false)),
        root.to_owned(),
        sid.to_owned(),
    );
    let files: Vec<(String, String)> = files
        .iter()
        .map(|(p, t)| ((*p).to_owned(), (*t).to_owned()))
        .collect();
    crate::clock::blocking(move |b| {
        for (path, text) in &files {
            eitri::fs::write(b, root.join(path), text).unwrap();
        }
        let names: Vec<String> = files.into_iter().map(|(path, _)| path).collect();
        let tree = tree.of_tree(b, &root).unwrap();
        tree.claim(b, &names, false, &sid, spor::Cause::default(), 0.0)
            .unwrap();
    })
    .await
    .unwrap();
}

/// FILES written in the stream S by the writer of `outside:disk` with no folder, as the hub wrote them before.
async fn from_nowhere(svc: &laekr::streams::Service, s: skra::StreamId, files: &[(&str, &str)]) {
    let files = files
        .iter()
        .map(|(p, t)| (PathBuf::from(p), Some(t.as_bytes().to_vec())))
        .collect();
    svc.call(move |b, st| {
        let (writer, seen) = (bru::outside_writer(st, "disk")?, st.stream_version(b, s)?);
        let by = bru::By {
            writer,
            seen: &seen,
            cause: &spor::Cause::default(),
        };
        bru::ingest_files(b, st, s, files, by)
    })
    .await
    .unwrap()
    .unwrap();
}

/// Two checkouts on one trunk (`other` is made a worktree of the agent's repository, on the same branch). Pattern D.
/// Catches: an agent in one checkout reads there a file of the
/// other one that the user keeps out, also when both have a file with that name, and also through a fork; and an agent that
/// cannot read the files of its own checkout.
#[test]
fn an_agent_gets_no_denied_file_of_another_project_on_the_same_branch() {
    saman::entry(|b2| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            w.bind("claude", &w.root, "worker").await;
            let a = w.attach(b2, &w.root).await;
            let id = a.who.id().unwrap().to_owned();
            let (f, at) = (w.f.clone(), w.dir.path().join("streams"));
            let svc = crate::clock::blocking(move |b| {
                let (bus, disks) = (f.bus.bus().clone(), urdr::disk::Disks::default());
                f.streams.start(b, &at, bus, &disks, &f.tree)
            })
            .await
            .unwrap()
            .unwrap();
            let linked = w.root.join(".git/worktrees/other");
            eitri::fs::create_dir_all(b2, &linked).unwrap();
            eitri::fs::write(b2, linked.join("commondir"), "../..\n").unwrap();
            eitri::fs::write(b2, linked.join("HEAD"), "ref: refs/heads/main\n").unwrap();
            eitri::fs::remove_dir_all(b2, w.other.join(".git")).unwrap();
            let link = format!("gitdir: {}\n", linked.display());
            eitri::fs::write(b2, w.other.join(".git"), link).unwrap();
            // only the agent's project is open in the editor: nothing else tells the hub of the other one
            let (trunk, _) = svc.open_project(&w.root, "main").await.unwrap();
            let _kept = w
                .search_keeps_out(&[
                    &w.other.join("secret.txt"),
                    &w.other.join("both.txt"),
                    &w.other.join("moved.txt"),
                ])
                .await;
            claimed(&svc, &w.root, &id, &[("own.txt", "own\n"), ("both.txt", "mine\n")]).await;
            claimed(&svc, &w.other, "a1", &[("secret.txt", "canary one\n"), ("free.txt", "free\n")]).await;
            // the trunk has the document of the agent's project at this path, and the other project's text goes in it
            claimed(&svc, &w.other, "a1", &[("both.txt", "canary two\n")]).await;
            from_nowhere(&svc, trunk, &[("old.txt", "canary three\n")]).await;
            // the agent itself wrote in the other project (it worked there, or a job of it did), and is in its own one now
            claimed(&svc, &w.other, &id, &[("moved.txt", "canary four\n")]).await;
            // a conflict in the denied file: its row has the texts of both sides
            let total = svc
                .call(move |b, st| -> villa::Result<usize> {
                    let all = st.events(b, trunk, None, &skra::Version::default())?;
                    let doc = st.paths(b, trunk)?[Path::new("secret.txt")];
                    let wrote = |e: &&skra::Event| matches!(&e.op, skra::Op::Insert { doc: d, .. } if *d == doc);
                    let side = all.iter().find(wrote).expect("its text").id;
                    let hub = st.hub_writer();
                    let conflict = skra::Event {
                        id: skra::EventId { writer: hub, seq: st.next_seq(hub)? },
                        parents: skra::Version::default(),
                        task: None,
                        time_ms: 0,
                        op: skra::Op::Conflict {
                            doc,
                            base: skra::Version::default(),
                            sides: [vec![side], vec![]],
                            lines: 0..1,
                        },
                    };
                    st.take(b, trunk, &[conflict], &spor::Cause::default(), spor::TakeFrom::Tool)?;
                    assert_eq!(st.conflicts(b, trunk)?.len(), 1);
                    Ok(st.events(b, trunk, None, &skra::Version::default())?.len())
                })
                .await
                .unwrap()
                .unwrap();
            let main = svc.repo_branch_at(&w.root).await.unwrap();
            let fork = svc.stream_for(Some(skra::TaskId(7)), &main).await.unwrap();
            let canary = "canary".bytes().map(|b| format!("{b:02x}")).collect::<String>();
            // a conflict is of its own stream: the fork has the texts, not the conflict
            for (stream, conflicts) in [(trunk.0, 1), (fork.0, 0)] {
                let text = async |path: &str| {
                    let p = json!({"stream": stream, "path": path});
                    w.exec(&id, "streams/text", p).await
                };
                let own = text("own.txt").await.unwrap();
                assert_eq!(own["text"], "own\n", "stream {stream}: its own checkout's");
                let free = text("free.txt").await.unwrap();
                assert_eq!(free["text"], "free\n", "stream {stream}: the list lets it through");
                let no_project = "does not know which project";
                for path in ["secret.txt", "both.txt", "moved.txt"] {
                    let denied = text(path).await.unwrap_err();
                    let by_the_list = denied.contains("deny-list") && !denied.contains(no_project);
                    assert!(by_the_list, "stream {stream}: {path}: {denied}");
                }
                let unknown = text("old.txt").await.unwrap_err();
                assert!(unknown.contains(no_project), "stream {stream}: {unknown}");
                let p = json!({"stream": stream});
                // these are a hub session's only: called as the hub does it for one, in this agent's checkout
                let hub_session = agent(&id);
                let asked = serde_json::from_value(p.clone()).unwrap();
                let events = laekr::streams::methods::events(&*w.f, &hub_session, asked).await;
                let events = serde_json::to_value(events.unwrap()).unwrap();
                let shown = events["events"].as_array().unwrap();
                assert!(!shown.is_empty(), "stream {stream}: the events of its own files");
                assert!(!events.to_string().contains(&canary), "stream {stream}: {events}");
                let kept = events["kept_out"].as_u64().unwrap() as usize;
                assert_eq!(shown.len() + kept, total - 1 + conflicts, "stream {stream}: each event is shown or counted");
                // each file is longer than this, so the status names each of them, but for the ones kept out
                let setting = json!({"stream": stream, "key": "merge.coarse-above", "value": 1, "req": format!("r{stream}")});
                let setting = serde_json::from_value(setting).unwrap();
                svc.setting_set("user", setting).await.unwrap();
                let asked = serde_json::from_value(p).unwrap();
                let status = laekr::streams::methods::status(&*w.f, &hub_session, asked).await;
                let status = serde_json::to_value(status.unwrap()).unwrap();
                assert_eq!(status["conflicts"], json!([]), "stream {stream}: {status}");
                let coarse = status["coarse"].as_array().unwrap();
                assert_eq!(coarse.len(), 2, "stream {stream}: own.txt and free.txt: {status}");
                assert_eq!(status["kept_out"], 4 + conflicts, "stream {stream}: four files, and the conflict: {status}");
            }
            let asked = serde_json::from_value(json!({"root": w.root})).unwrap();
            let list = laekr::streams::methods::list(&*w.f, &agent(&id), asked).await;
            let list = serde_json::to_string(&list.unwrap()).unwrap();
            assert!(list.contains("main"), "{list}");
            for name in ["canary", "secret.txt", "both.txt", "moved.txt"] {
                assert!(!list.contains(name), "{list}");
            }
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// What an overlay itself wrote is of its worktree, whoever its writer is; what it has from the trunk is not. Pattern D.
/// Catches: the fork's own worktree taken as the folder of the trunk's text, and an agent that cannot read its own overlay.
#[test]
fn an_overlay_proves_the_folder_of_its_own_events_only() {
    saman::entry(|b2| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            w.bind("claude", &w.root, "worker").await;
            let a = w.attach(b2, &w.root).await;
            let id = a.who.id().unwrap().to_owned();
            let (f, at) = (w.f.clone(), w.dir.path().join("streams"));
            let svc = crate::clock::blocking(move |b| {
                let (bus, disks) = (f.bus.bus().clone(), urdr::disk::Disks::default());
                f.streams.start(b, &at, bus, &disks, &f.tree)
            })
            .await
            .unwrap()
            .unwrap();
            let (trunk, _) = svc.open_project(&w.root, "main").await.unwrap();
            let _kept = w.search_keeps_out(&[&w.root.join("mine.rs")]).await;
            from_nowhere(&svc, trunk, &[("theirs.rs", "theirs\n")]).await;
            let (key, root) = (id.clone(), w.root.display().to_string());
            let own = svc
                .call(move |b, st| {
                    let main = laekr::streams::sessions::repo_branch(b, Path::new(&root), "main");
                    st.overlay_open(b, &key, &root, &main)
                })
                .await
                .unwrap()
                .unwrap();
            let base = ".drgnx-overlay-base/mine.rs";
            from_nowhere(
                &svc,
                own,
                &[("a.rs", "ours\n"), ("mine.rs", "x\n"), (base, "x\n")],
            )
            .await;
            let text = async |path: &str| {
                let p = json!({"stream": own.0, "path": path});
                w.exec(&id, "streams/text", p).await
            };
            assert_eq!(text("a.rs").await.unwrap()["text"], "ours\n");
            let unknown = text("theirs.rs").await.unwrap_err();
            assert!(unknown.contains("does not know which project"), "{unknown}");
            for path in ["mine.rs", base] {
                let denied = text(path).await.unwrap_err();
                assert!(
                    denied.contains("deny-list") && !denied.contains("does not know"),
                    "{path}: {denied}"
                );
            }
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// The record-conflict tools name an `ext:` id the hub holds no bridge for: refused with the not-bound text, never read
/// as a session the hub does not know (which would give it an empty scope).
#[test]
fn a_conflict_tool_refuses_an_outside_id_no_bridge_holds() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            // the records' door the conflict tools go through (the hub opens it at start)
            let host: Arc<dyn stjorn::host::Host> = w.f.clone();
            stjorn::records::install_tool(&host);
            w.bind("claude", &w.root, "worker").await;
            let a = w.attach(b, &w.root).await;
            let id = a.who.id().unwrap().to_owned();
            let own =
                w.f.tool_hub
                    .proposal("record:none".into(), None, Some(id))
                    .await
                    .unwrap_err();
            assert!(!own.message.contains(NOT_BOUND), "a bound agent: {own}");
            let gone =
                w.f.tool_hub
                    .proposal(
                        "record:none".into(),
                        None,
                        Some("ext:claude:1-abcdef".into()),
                    )
                    .await
                    .unwrap_err();
            assert!(gone.message.contains(NOT_BOUND), "{gone}");
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// The names in LIST.
fn tool_names(list: &[Box<dyn mimir::Tool<verk::Ctx>>]) -> Vec<String> {
    list.iter().map(|t| t.name().to_owned()).collect()
}

/// A `full` bridge gets the debugger's tools only where its project has something to debug, the hub sessions' rule
/// (the user, 2026-12-05: option (c)): none in a project without a launch configuration, all six once it has one. The
/// conflict tools need no condition, and a `process` bridge never gets the debugger's.
#[test]
fn a_full_bridge_gets_the_debug_tools_only_where_there_is_something_to_debug() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            use verk::{OUTSIDE_DEBUG_TOOLS, ToolTier};
            let w = world().await;
            w.bind("claude", &w.root, "worker").await;
            let a = w.attach(b, &w.root).await;
            let bare = tool_names(&w.list_at(&a.who, ToolTier::Full).await);
            assert!(bare.iter().any(|n| n == "record_conflict_read"), "{bare:?}");
            for n in OUTSIDE_DEBUG_TOOLS {
                assert!(!bare.iter().any(|b| b == n), "{n} with nothing to debug");
            }
            let vscode = w.root.join(".vscode");
            eitri::fs::create_dir_all_async(&vscode).await.unwrap();
            eitri::replace_file_async(&vscode.join("launch.json"), b"{\"configurations\": []}\n")
                .await
                .unwrap();
            let debugging = tool_names(&w.list_at(&a.who, ToolTier::Full).await);
            let process = tool_names(&w.list_at(&a.who, ToolTier::Process).await);
            for n in OUTSIDE_DEBUG_TOOLS {
                assert!(
                    debugging.iter().any(|b| b == n),
                    "{n} missing under a launch configuration"
                );
                assert!(!process.iter().any(|b| b == n), "{n} at process");
            }
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// When a connected `full` bridge's project begins to debug, the hub adds the debugger's tools to its live list (its
/// client is told `tools/list_changed`), as it does for its own sessions; a `process` bridge's list stays as it was.
#[test]
fn a_live_full_bridge_gets_the_debug_tools_when_its_project_begins_to_debug() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            use verk::{OUTSIDE_DEBUG_TOOLS, ToolTier};
            let w = world().await;
            w.bind("claude", &w.root, "worker").await;
            let a = w.attach(b, &w.root).await;
            let (_full_seat, full) = w.watch(&a.who, ToolTier::Full).await;
            let (_process_seat, process) = w.watch(&a.who, ToolTier::Process).await;
            // what each bridge is served now: the bodies of its state (the owner makes them at each request)
            let served = |rx: &tokio::sync::watch::Receiver<verk::surface::Caller>| {
                tool_names(&verk::surface::bodies_for(&rx.borrow()))
            };
            let before = served(&full);
            assert!(!before.iter().any(|n| n == "debug_read"), "{before:?}");
            let process_before = served(&process);
            w.f.mcp
                .debug_seen(vec![w.root.to_string_lossy().into_owned()])
                .await;
            let after = served(&full);
            for n in OUTSIDE_DEBUG_TOOLS {
                assert!(
                    after.iter().any(|b| b == n),
                    "{n} not added to the live bridge"
                );
            }
            assert_eq!(served(&process), process_before);
            w.f.end_now().await;
        })
    })
    .unwrap();
}

// ---- Task 32: an outside manager starts hub-run workers (`agents.outside-manager`) ----

impl World {
    /// The user's value of `agents.outside-manager`.
    async fn outside_manager(&self, on: bool) {
        let settings = self.f.settings.clone();
        crate::clock::blocking(move |b| {
            settings.set_level(b, "agents.outside-manager", json!(on), "user", None)
        })
        .await
        .unwrap()
        .unwrap();
    }

    /// A manager tool OP called by the attached outside agent ID: the answer's text, or the refusal's.
    async fn manager_tool(
        &self,
        id: &str,
        op: &'static str,
        args: Value,
    ) -> Result<String, String> {
        self.f
            .tool_hub
            .manager(id, op, args)
            .await
            .map_err(|f| f.message)
    }
}

/// The setting off: a bound manager's manager tool is refused with the one typed reason (its `Display` is the text), and
/// nothing starts. Every manager tool says the same, not only `agent_start`.
#[test]
fn an_outside_manager_is_refused_with_a_typed_reason_when_the_setting_is_off() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            use stjorn::manager::OutsideRefusal;
            let w = world().await;
            w.bind("claude", &w.root, "manager").await;
            let a = w.attach(b, &w.root).await;
            let id = a.who.id().unwrap().to_owned();
            w.outside_manager(false).await;
            let off = OutsideRefusal::Off.to_string();
            for op in ["agent_start", "agent_message", "agent_stop", "merge"] {
                let got = w
                    .manager_tool(&id, op, json!({"profile": "mock-claude"}))
                    .await;
                assert_eq!(got, Err(off.clone()), "{op} with the setting off");
            }
            use stjorn::host::Host as _;
            assert_eq!(w.f.agents().live_sessions().len(), 0, "no worker started");
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// A bridge bound as a worker (or a chat) has no manager tool, whatever the setting: the reason is the binding's role.
#[test]
fn an_outside_agent_bound_as_a_worker_is_refused_the_manager_tools() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            use stjorn::manager::OutsideRefusal;
            let w = world().await;
            w.bind("claude", &w.root, "worker").await;
            let a = w.attach(b, &w.root).await;
            let id = a.who.id().unwrap().to_owned();
            w.outside_manager(true).await;
            let got = w
                .manager_tool(&id, "agent_start", json!({"profile": "mock-claude"}))
                .await;
            assert_eq!(got, Err(OutsideRefusal::NotManager.to_string()));
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// The parent of an outside manager's workers is its binding, read now (not its `ext:` id, which names a process), and the
/// branch of their merges is `job/` and a name that git accepts as a ref (a binding id holds a colon, which git refuses).
#[test]
fn an_outside_managers_parent_is_its_binding_and_its_branch_is_a_valid_ref() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            let binding = w.bind("claude", &w.root, "manager").await;
            let a = w.attach(b, &w.root).await;
            let sid = a.who.id().unwrap().to_owned();
            let parent = stjorn::manager::outside_parent(&*w.f, &sid).await.unwrap();
            assert_eq!(parent.id, binding.id, "the binding, not {sid}");
            assert_eq!(parent.project.as_deref(), Some(w.mine.as_str()));
            assert_eq!(parent.root, w.root);
            assert!(parent.branch.starts_with("job/"), "{}", parent.branch);
            git_on(&w.root, &["check-ref-format", &parent.branch]).await;
            // a second process of the same binding is the same parent
            let again = w.attach_kind(b, "claude", 4343, &w.root).await;
            let other = stjorn::manager::outside_parent(&*w.f, again.who.id().unwrap())
                .await
                .unwrap();
            assert_eq!(other, parent);
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// The wake of an outside manager is its inbox (the hub cannot start its turn): what changed since its last look is in
/// what `read_inbox` answers, once, and a read with nothing new has no digest.
#[test]
fn an_outside_managers_digest_is_in_its_inbox() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            let w = world().await;
            w.bind("claude", &w.root, "manager").await;
            let a = w.attach(b, &w.root).await;
            let first = w.tool(&a.who, "read_inbox", json!({})).await.unwrap();
            assert!(!first.contains("graph changes"), "{first}");
            let project = w.project(&w.root).await;
            w.user_plan(&project, "docs/plans/x/p.md").await;
            let second = w.tool(&a.who, "read_inbox", json!({})).await.unwrap();
            assert!(
                second.contains("graph changes since your last look") && second.contains("one"),
                "the digest names the new task: {second}"
            );
            let third = w.tool(&a.who, "read_inbox", json!({})).await.unwrap();
            assert!(!third.contains("graph changes"), "told once: {third}");
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// The manager's nine tools are listed to a manager binding (the setting on) and to no worker binding, at every tier.
#[test]
fn only_a_manager_binding_has_the_managers_nine_in_its_list() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            use verk::{MANAGER_TOOLS, ToolTier};
            let w = world().await;
            // the hub's start gives the sessions the front (its settings)
            w.f.mcp.bind_search(&w.f);
            w.bind("claude", &w.root, "worker").await;
            let worker = w.attach(b, &w.root).await;
            w.bind("codex", &w.root, "manager").await;
            let peer = w.bridge_in(b, &w.root);
            let who = Identity::outside("codex", 4343, Some(1_700_000_000.0), Some(w.root.clone()))
                .unwrap();
            let manager = attach(&w.f, who, peer).await;
            for tier in [ToolTier::Core, ToolTier::Process, ToolTier::Full] {
                let has = |l: crate::sessions::ToolList| -> usize {
                    tool_names(&l)
                        .iter()
                        .filter(|n| MANAGER_TOOLS.contains(&n.as_str()))
                        .count()
                };
                assert_eq!(
                    has(w.list_at(&worker.who, tier).await),
                    0,
                    "worker, {tier:?}"
                );
                assert_eq!(
                    has(w.list_at(&manager.who, tier).await),
                    MANAGER_TOOLS.len(),
                    "manager, {tier:?}"
                );
            }
            // the setting off: the manager binding has none either
            w.outside_manager(false).await;
            let l = w.list_at(&manager.who, ToolTier::Full).await;
            assert!(
                !tool_names(&l)
                    .iter()
                    .any(|n| MANAGER_TOOLS.contains(&n.as_str()))
            );
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// A live bridge is told (its watch channel changes, which the offer turns into `tools/list_changed`) when its binding's
/// role changes, and when the setting changes; and not when nothing moved.
#[test]
fn a_role_change_tells_the_live_bridge_its_list_changed() {
    saman::entry(|b| {
        saman::Executor::new(2).unwrap().block_on(async move {
            use verk::ToolTier;
            let w = world().await;
            // the hub's start gives the sessions the front (its settings)
            w.f.mcp.bind_search(&w.f);
            w.bind("claude", &w.root, "worker").await;
            let a = w.attach(b, &w.root).await;
            let (_seat, mut rx) = w.watch(&a.who, ToolTier::Full).await;
            assert!(!rx.borrow().manager);
            rx.mark_unchanged();
            // worker to manager: told
            w.bind("claude", &w.root, "manager").await;
            skuld::wait_until_async("the bridge is told", 10, || async {
                rx.has_changed().unwrap().then_some(())
            })
            .await;
            assert!(rx.borrow_and_update().manager);
            // the same role again: nothing moves
            w.f.mcp.outside_refresh_now().await;
            assert!(!rx.has_changed().unwrap(), "no change, no news");
            // the setting off: told
            w.outside_manager(false).await;
            w.f.mcp.outside_refresh_now().await;
            assert!(rx.has_changed().unwrap());
            assert!(!rx.borrow_and_update().manager);
            // on again, then the binding goes: told
            w.outside_manager(true).await;
            w.f.mcp.outside_refresh_now().await;
            assert!(rx.borrow_and_update().manager);
            let id = w.bind("claude", &w.root, "chat").await.id;
            skuld::wait_until_async("told of the new role", 10, || async {
                rx.has_changed().unwrap().then_some(())
            })
            .await;
            assert!(!rx.borrow_and_update().manager, "{id}");
            w.f.end_now().await;
        })
    })
    .unwrap();
}

mod canary;

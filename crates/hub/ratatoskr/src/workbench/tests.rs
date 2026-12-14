//! The claims of an agent end with its process (Task 26): a killed agent runs no `session-end` hook, so the hub ends the
//! claims that its hook ids name, when it sees the process end and when it starts and finds none.
//! test-pattern: D (a temp hub folder with its stores; a real agent process, a `sleep`, that the test kills or lets end)

use super::*;
use crate::runner::effects::tests::front_in;
use runstav::paths::Env;
use std::sync::Arc;
use urdr::graph::{Class, TxMeta};

/// The hook session the agent's claims are kept under.
const HOOK: &str = "claude:s1";
const OTHER: &str = "claude:s2";

struct World {
    dir: tempfile::TempDir,
    f: Arc<Front>,
    db: urdr::Handle,
    _store: urdr::Store,
}

fn world_in(b: &saman::Blocking) -> World {
    let dir = tempfile::tempdir().unwrap();
    let hub = dir.path().join("hub");
    eitri::fs::create_dir_all(b, &hub).unwrap();
    let f = Arc::new(front_in(b, &hub));
    let (store, db) = crate::runtime_db::open(b, dir.path()).unwrap();
    let socket = dir.path().join("hub-x.sock");
    let env = Env::new(&[("TMPDIR", dir.path().to_str().unwrap())], f.uid);
    f.mcp.open_store(env, socket, db.clone());
    f.mcp.bind_search(&f);
    World {
        dir,
        f,
        db,
        _store: store,
    }
}

async fn world() -> World {
    let w = crate::clock::blocking(world_in).await.unwrap();
    w.f.start_owners();
    w
}

/// An agent process (a `sleep`): the child and its bridge identity `ext:claude:PID-HASH`.
fn agent_process(b: &saman::Blocking) -> (draugr::StdChild, AgentId) {
    let kid = crate::proc::Command::new("sleep")
        .arg("600")
        .spawn(
            b,
            crate::proc::Io::Inherit,
            crate::proc::Io::Inherit,
            crate::proc::Io::Inherit,
        )
        .unwrap();
    let pid = kid.id();
    let start = crate::peer::start_of(pid as i32).unwrap();
    let hash = norn::identity::start_hash(start);
    (kid, AgentId(format!("ext:claude:{pid}-{hash}")))
}

impl World {
    /// A claim of the agent KEY on a file, as `records/claim` leaves one.
    async fn claim(&self, key: &str) {
        let (key, at) = (key.to_owned(), self.dir.path().join("no-such-plan.md"));
        self.f
            .writer
            .db
            .write(TxMeta::new("hub", Class::System, "test"), move |tx| {
                tx.sql().execute(
                    "insert into mirror_claim(agent, path, digest, at) values (?1, ?2, null, 1)",
                    (&key, at.to_string_lossy().into_owned()),
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    /// How many claims KEY holds.
    async fn claims(&self, key: &str) -> i64 {
        let key = key.to_owned();
        self.f
            .writer
            .db
            .read(move |c| {
                Ok(c.query_row(
                    "select count(*) from mirror_claim where agent = ?1",
                    [&key],
                    |r| r.get::<_, i64>(0),
                )?)
            })
            .await
            .unwrap()
    }

    /// The agent KEY has the hook sessions HOOKS.
    async fn hooks(&self, key: &AgentId, hooks: &[&str]) {
        let (k, hooks) = (
            key.clone(),
            hooks.iter().map(|h| (*h).to_owned()).collect::<Vec<_>>(),
        );
        self.db
            .write(move |c| {
                for id in hooks {
                    hefill::session::transition(
                        c,
                        &k,
                        SessionEvent::Hook {
                            id,
                            source: StartSource::Startup,
                        },
                    )?;
                }
                Ok(())
            })
            .await
            .unwrap();
    }
}

// ---- Task 32: the workers of an outside manager end with its process ----

/// A hub with the mock agent profiles (`Fx`) and the agent sessions' store open, as a hub that starts has it.
async fn fx_world() -> crate::agents::session::attach_tests::Fx {
    let fx = crate::agents::session::attach_tests::Fx::open().await;
    let dir = fx.dir.path().to_owned();
    let env = Env::new(&[("TMPDIR", dir.to_str().unwrap())], fx.front.uid);
    fx.front
        .mcp
        .open_store(env, dir.join("hub-x.sock"), fx.runtime.clone());
    fx.front.mcp.bind_search(&fx.front);
    fx
}

/// A worker session of the mock agent whose parent is PARENT: its id.
async fn worker_of(fx: &crate::agents::session::attach_tests::Fx, parent: &str) -> String {
    let p: runstav::methods::agents::StartParams =
        serde_json::from_value(serde_json::json!({"profile": "mock-claude", "cwd": fx.work()}))
            .unwrap();
    let sid = crate::agents::session::new_sid().unwrap();
    fx.front
        .core
        .agents
        .start_child(&fx.front, p, parent, &sid)
        .await
        .unwrap()
        .id
}

/// Whether the hub still holds the worker SID.
fn worker_lives(fx: &crate::agents::session::attach_tests::Fx, sid: &str) -> bool {
    fx.front.core.agents.find_process(sid).is_ok()
}

/// The process of an outside manager ends: the workers whose parent is its binding stop, and a hub manager's worker
/// (a parent that is no binding) does not.
#[test]
fn the_workers_of_an_outside_manager_end_when_its_process_ends() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let fx = fx_world().await;
            let (mut kid, key) = agent_process(b);
            bridge_attached(&fx.front.mcp, &key.0).await;
            let mine = worker_of(&fx, "binding:claude-0a1b2c3d4e5f").await;
            let hub_managers = worker_of(&fx, "a-hub-manager-session").await;
            assert!(worker_lives(&fx, &mine));
            kid.kill().unwrap();
            kid.wait().unwrap();
            skuld::wait_until_async("the worker of the gone manager ends", 20, || async {
                (!worker_lives(&fx, &mine)).then_some(())
            })
            .await;
            assert!(
                worker_lives(&fx, &hub_managers),
                "a hub manager's worker stays"
            );
            fx.front.core.agents.shutdown().await;
            fx.front.end_now().await;
        })
    })
    .unwrap();
}

/// The hub starts and finds the outside manager gone: its workers end at once; the workers of a kind that a live process
/// serves stay.
#[test]
fn at_start_the_workers_of_a_gone_outside_manager_end() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let fx = fx_world().await;
            let (mut live, key) = agent_process(b);
            bridge_attached(&fx.front.mcp, &key.0).await;
            let served = worker_of(&fx, "binding:claude-0a1b2c3d4e5f").await;
            let gone = worker_of(&fx, "binding:codex-0a1b2c3d4e5f").await;
            restore(&fx.front.mcp).await;
            assert!(!worker_lives(&fx, &gone), "the gone manager's worker ended");
            assert!(
                worker_lives(&fx, &served),
                "a served manager's worker stays"
            );
            live.kill().unwrap();
            live.wait().unwrap();
            fx.front.core.agents.shutdown().await;
            fx.front.end_now().await;
        })
    })
    .unwrap();
}

/// The hub sees the agent process end with no `session-end`: the claims that its hook ids name end, and only those. The
/// wait is the process's end (a pidfd event) and the writes after it; the look repeats until they are there.
#[test]
fn a_claim_ends_when_its_agent_process_ends() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let w = world().await;
            let (mut kid, key) = agent_process(b);
            bridge_attached(&w.f.mcp, &key.0).await;
            w.hooks(&key, &[HOOK]).await;
            w.claim(HOOK).await;
            w.claim(OTHER).await;
            kid.kill().unwrap();
            kid.wait().unwrap();
            skuld::wait_until_async("the claims of the agent end", 10, || async {
                (w.claims(HOOK).await == 0).then_some(())
            })
            .await;
            assert_eq!(w.claims(OTHER).await, 1, "another agent's claim stays");
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// The hub starts and finds no process for a live session: its hook ids' claims end at once, and the claims of a session
/// whose process runs stay.
#[test]
fn at_start_the_claims_of_a_gone_agent_end() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let w = world().await;
            // a process that has ended
            let (mut dead, gone) = agent_process(b);
            dead.kill().unwrap();
            dead.wait().unwrap();
            // a process that runs
            let (mut live, runs) = agent_process(b);
            w.hooks(&gone, &[HOOK]).await;
            w.hooks(&runs, &[OTHER]).await;
            w.claim(HOOK).await;
            w.claim(OTHER).await;
            restore(&w.f.mcp).await;
            assert_eq!(w.claims(HOOK).await, 0, "the gone agent's claim ended");
            assert_eq!(w.claims(OTHER).await, 1, "the running agent's stays");
            live.kill().unwrap();
            live.wait().unwrap();
            w.f.end_now().await;
        })
    })
    .unwrap();
}

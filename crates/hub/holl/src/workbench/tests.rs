//! The claims of an agent end with its process (Task 26): a killed agent runs no `session-end` hook, so the hub ends the
//! claims that its hook ids name, when it sees the process end and when it starts and finds none.
//! test-pattern: D (a temp hub folder with its stores; a real agent process, a `sleep`, that the test kills or lets end)

use super::*;
use crate::runner::effects::tests::graph_front_in;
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
    let f = Arc::new(graph_front_in(b, dir.path()));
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

/// A git repository NAME under DIR with one commit: its canonical folder.
fn repo_in(b: &saman::Blocking, dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    let r = dir.join(name);
    eitri::fs::create_dir_all(b, &r).unwrap();
    eitri::fs::write(b, r.join("README"), name).unwrap();
    for args in [
        vec!["init", "-q", "-b", "main"],
        vec!["add", "."],
        vec!["commit", "-q", "-m", "first"],
    ] {
        let ok = crate::proc::Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(&args)
            .current_dir(&r)
            .status(b)
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }
    eitri::fs::canonicalize(b, r).unwrap()
}

/// What `checkouts_of` says of a repository with one commit after PREPARE, for a write of PATHS from it.
fn checkouts_after(
    paths: &[&str],
    prepare: impl FnOnce(&saman::Blocking, &std::path::Path),
) -> Result<Option<(String, Vec<String>)>, ()> {
    let d = tempfile::tempdir().unwrap();
    let paths = paths.iter().map(|p| (*p).to_owned()).collect();
    saman::entry(|b| {
        let repo = repo_in(b, d.path(), "p");
        prepare(b, &repo);
        saman::block_on_current(tree::checkouts_of(repo, paths))
    })
    .unwrap()
}

/// A linked worktree of the repository at DIR, in `.claude/worktrees/NAME`.
fn worktree_in(b: &saman::Blocking, dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    let at = dir.join(".claude/worktrees").join(name);
    let ok = crate::proc::Command::new("git")
        .args(["worktree", "add", "-q", "-b", name])
        .arg(&at)
        .current_dir(dir)
        .status(b)
        .unwrap()
        .success();
    assert!(ok, "git worktree add {name}");
    at
}

#[test]
fn a_worktree_whose_folder_is_gone_is_no_checkout() {
    let there = checkouts_after(&[], |b, repo| {
        worktree_in(b, repo, "w");
    });
    assert_eq!(there, Ok(Some(("p".to_owned(), vec!["w".to_owned()]))));
    let gone = checkouts_after(&[], |b, repo| {
        let at = worktree_in(b, repo, "w");
        eitri::fs::remove_dir_all(b, at).unwrap();
    });
    assert_eq!(gone, Ok(None));
}

#[test]
fn a_path_in_a_nested_repository_asks_for_its_checkouts() {
    let said = checkouts_after(&["sub/README"], |b, repo| {
        worktree_in(b, repo, "w");
        let sub = repo_in(b, repo, "sub");
        worktree_in(b, &sub, "n");
    });
    assert_eq!(said, Ok(Some(("sub".to_owned(), vec!["n".to_owned()]))));
}

#[test]
fn a_repository_that_its_files_do_not_show_has_an_unknown_count_of_checkouts() {
    let said = checkouts_after(&[], |b, repo| {
        let config = repo.join(".git/config");
        let text = eitri::read_string(b, &config, 1 << 16).unwrap();
        eitri::fs::write(b, &config, format!("{text}[include]\n\tpath = /dev/null\n")).unwrap();
    });
    assert_eq!(said, Err(()));
}
/// An agent process of KIND (a `sleep`) working in DIR: the child and its bridge identity `ext:KIND:PID-HASH`.
fn agent_in(b: &saman::Blocking, kind: &str, dir: &std::path::Path) -> (draugr::StdChild, AgentId) {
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
    let pid = kid.id();
    let hash = norn::identity::start_hash(crate::peer::start_of(pid as i32).unwrap());
    (kid, AgentId(format!("ext:{kind}:{pid}-{hash}")))
}

/// The user binds KIND in ROOT as a manager: the binding's id, which is the parent of the workers its agents start.
async fn bind_manager(
    fx: &crate::agents::session::attach_tests::Fx,
    kind: &str,
    root: &std::path::Path,
) -> String {
    let user = crate::dispatch::Caller {
        class: runstav::registry::Class::User,
        sid: None,
        job: None,
        conn_id: 0,
    };
    let p: runstav::methods::outside::BindParams =
        serde_json::from_value(serde_json::json!({"kind": kind, "root": root, "role": "manager"}))
            .unwrap();
    crate::outside::bind_in(&fx.front, &user, p, None)
        .await
        .unwrap()
        .id
}

/// Two outside managers of one kind in two projects. The process of one ends: its workers stop, and the other's workers
/// and a hub manager's worker stay (an ended manager is its binding's, never its kind's).
#[test]
fn the_workers_of_an_outside_manager_end_when_its_process_ends() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let fx = fx_world().await;
            let dir = fx.dir.path().to_owned();
            let (a_root, b_root) = (repo_in(b, &dir, "alpha"), repo_in(b, &dir, "beta"));
            let (a_binding, b_binding) = (
                bind_manager(&fx, "claude", &a_root).await,
                bind_manager(&fx, "claude", &b_root).await,
            );
            let (mut a_kid, a_key) = agent_in(b, "claude", &a_root);
            let (mut b_kid, b_key) = agent_in(b, "claude", &b_root);
            bridge_attached(&fx.front.mcp, &a_key.0).await;
            bridge_attached(&fx.front.mcp, &b_key.0).await;
            let (a_worker, b_worker) = (
                worker_of(&fx, &a_binding).await,
                worker_of(&fx, &b_binding).await,
            );
            let hub_managers = worker_of(&fx, "a-hub-manager-session").await;
            a_kid.kill().unwrap();
            a_kid.wait().unwrap();
            skuld::wait_until_async("the worker of the gone manager ends", 20, || async {
                (!worker_lives(&fx, &a_worker)).then_some(())
            })
            .await;
            assert!(
                worker_lives(&fx, &b_worker),
                "the other manager's worker stays"
            );
            assert!(
                worker_lives(&fx, &hub_managers),
                "a hub manager's worker stays"
            );
            b_kid.kill().unwrap();
            b_kid.wait().unwrap();
            fx.front.core.agents.shutdown().await;
            fx.front.end_now().await;
        })
    })
    .unwrap();
}

/// The hub starts and finds one of two outside managers of a kind gone: its workers end at once; the live one's stay.
#[test]
fn at_start_the_workers_of_a_gone_outside_manager_end() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let fx = fx_world().await;
            let dir = fx.dir.path().to_owned();
            let (live_root, gone_root) = (repo_in(b, &dir, "alpha"), repo_in(b, &dir, "beta"));
            let (live_binding, gone_binding) = (
                bind_manager(&fx, "claude", &live_root).await,
                bind_manager(&fx, "claude", &gone_root).await,
            );
            let (mut live, key) = agent_in(b, "claude", &live_root);
            bridge_attached(&fx.front.mcp, &key.0).await;
            let served = worker_of(&fx, &live_binding).await;
            let gone = worker_of(&fx, &gone_binding).await;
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

/// A hub manager session ends: the workers it started end through the same call, and another session's worker stays.
#[test]
fn the_workers_of_a_hub_manager_end_with_its_session() {
    saman::entry(|_| {
        saman::block_on_current(async move {
            let fx = fx_world().await;
            let manager = worker_of(&fx, "the-user").await;
            let mine = worker_of(&fx, &manager).await;
            let other = worker_of(&fx, "another-manager").await;
            fx.front.core.agents.stop(&manager).await.unwrap();
            skuld::wait_until_async("the manager's worker ends", 20, || async {
                (!worker_lives(&fx, &mine)).then_some(())
            })
            .await;
            assert!(worker_lives(&fx, &other), "another session's worker stays");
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

/// The provider says it cleared tool results out of a hub session's context: the ledger of what the hub sent it is emptied
/// for that reason, and another session's ledger stays.
#[test]
fn an_applied_clear_resets_the_sessions_seen_ledger() {
    use hefill::seen::{SeenEvent, SeenState, transition};
    saman::entry(|_b| {
        saman::block_on_current(async move {
            let w = world().await;
            let open = |key: &'static str| {
                let db = w.db.clone();
                async move {
                    db.write(move |c| {
                        transition(
                            c,
                            key,
                            SeenEvent::Sent {
                                entries: Vec::new(),
                                keep: 10,
                            },
                        )
                    })
                    .await
                    .unwrap();
                }
            };
            open("session:s1").await;
            open("session:s2").await;
            tool_results_cleared(&w.f.mcp, "s1").await;
            let state = |key: &'static str| {
                let db = w.db.clone();
                async move {
                    db.write(move |c| hefill::seen::state_of(c, key))
                        .await
                        .unwrap()
                }
            };
            assert!(matches!(
                state("session:s1").await,
                Some(SeenState::Reset {
                    why: ResetWhy::ToolResultsCleared,
                    ..
                })
            ));
            assert!(
                matches!(state("session:s2").await, Some(SeenState::Open { .. })),
                "another session's ledger stays"
            );
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// `search/read` of a session: a session and its subagents send their calls under one key, so each read is answered
/// with the text.
#[test]
fn a_session_is_sent_the_text_by_every_read() {
    saman::entry(|_b| {
        saman::block_on_current(async move {
            let w = world().await;
            // the read asks the deny list, which search has once it is set up over its folders
            let home = w.dir.path().join("home");
            let env = Env::new(
                &[(stig::HOME_VAR, home.to_str().unwrap())],
                rustix::process::geteuid().as_raw(),
            );
            let (at, config) = (home.clone(), runstav::paths::config_dir(&env));
            let deny = crate::clock::blocking(move |b| {
                eitri::fs::create_dir_all(b, &at).unwrap();
                norn::deny::SharedDeny::load(b, &at, &config)
            })
            .await
            .unwrap();
            let (_kept_store, kept) =
                muninn::search::kept::open(w.dir.path(), &w.db, &urdr::disk::Disks::default())
                    .await
                    .unwrap();
            w.f.gate.open_store(w.db.clone());
            w.f.search.configure(
                &w.f,
                &env,
                deny,
                kept,
                Arc::new(hrafn::chunk::Parsers::text_only()),
                urdr::disk::Disks::default(),
            );
            let root = w.dir.path().join("work");
            eitri::fs::create_dir_all_async(&root).await.unwrap();
            eitri::fs::write_async(root.join("a.txt"), "one\ntwo\n")
                .await
                .unwrap();
            let p: runstav::methods::search::ReadParams = serde_json::from_value(
                serde_json::json!({"root": root, "session": "session:s1", "path": "a.txt"}),
            )
            .unwrap();
            let read = async || {
                let asked = runstav::methods::Params::SearchRead(p.clone());
                let served = crate::front::index::serve(&w.f, asked).await.ok();
                served.unwrap().unwrap()["text"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            };
            let first = read().await;
            assert_eq!(read().await, first);
            w.f.end_now().await;
        })
    })
    .unwrap();
}

/// An argument that holds a handle or a place must lose its tag before the hub reads it: each argument of `change` and
/// `tx` is on one of the two lists, so a new one is sorted when it is added.
#[test]
fn each_argument_of_the_workbench_is_known_to_hold_a_place_or_none() {
    /// `changes` holds a `handle` or an `at` in each of its own items, and a flat edit becomes one of them before any
    /// place is read ([`tree::one_edit`]).
    const NO_PLACE: [&str; 22] = [
        "changes", "patch", "old", "new", "word", "pattern", "rewrite", "partial", "to", "add",
        "remove", "prune", "edits", "paths", "commit", "show", "at", "path", "from", "after",
        "lines", "create",
    ];
    const TEXT: [&str; 2] = ["token", "message"];
    for op in runstav::methods::workbench::OP_ARGS {
        for key in op.required.iter().chain(op.optional) {
            assert!(
                tree::PLACE_KEYS.contains(key) || NO_PLACE.contains(key) || TEXT.contains(key),
                "{} {}: is `{key}` a handle or a place? Sort it here or in `tree::PLACE_KEYS`",
                op.tool,
                op.op,
            );
        }
    }
}

/// A definition with a proof is the proof of a rename, a change of a signature and a move; a name is none.
#[test]
fn a_proven_definition_is_the_proof_of_the_changes_of_it() {
    let handle = "H:src/a.rs:1-2@186b349f0dfd.3.e3836c2c~9d902ca33be1";
    for op in ["rename", "signature", "move"] {
        assert!(
            tree::proven(op, &serde_json::json!({"def": handle, "to": "x"})),
            "{op}"
        );
        assert!(
            !tree::proven(op, &serde_json::json!({"def": "src/a.rs:1-2", "to": "x"})),
            "{op}"
        );
    }
}

/// Each argument of `code` too: the one that holds a handle loses its tag, and a new one is sorted when it is added.
#[test]
fn each_argument_of_code_is_known_to_hold_a_place_or_none() {
    const NO_PLACE: [&str; 44] = [
        "answer",
        "any",
        "author",
        "base",
        "budget",
        "case",
        "cursor",
        "docs",
        "exact",
        "exclude",
        "file",
        "focus",
        "fresh",
        "full",
        "git_base",
        "git_scope",
        "handles",
        "include",
        "include_ignored",
        "items",
        "kind",
        "lang",
        "limit",
        "line",
        "lines",
        "match",
        "members",
        "mode",
        "name",
        "numbers",
        "names",
        "path",
        "paths",
        "text",
        "query",
        "ref",
        "scope",
        "sha",
        "since",
        "symbol",
        "until",
        "within",
        "word",
        "worktree",
    ];
    for tool in crate::search_mcp::code_tools().iter() {
        let schema = tool.input_schema();
        for key in schema["properties"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, _)| k)
        {
            assert!(
                tree::CODE_PLACE_KEYS.contains(&key.as_str()) || NO_PLACE.contains(&key.as_str()),
                "{}: is `{key}` a handle or a place? Sort it here or in `tree::CODE_PLACE_KEYS`",
                tool.name(),
            );
        }
    }
}

/// A tag of the call's own checkout is taken off; what is no handle stays as the caller gave it.
#[test]
fn a_tag_is_taken_off_a_handle_and_not_off_what_is_none() {
    let handle = "H:src/a.rs:1-1@2c8b08da5ce6";
    let mut args = serde_json::json!({"changes": [
        {"handle": format!("{handle}~0123456789ab")},
        {"handle": "nothing~0123456789ab"},
    ]});
    let by = laekr::overlay::serve::By::Agent;
    super::tree::take_handles(&mut args, Some("0123456789ab"), by).unwrap();
    assert_eq!(args["changes"][0]["handle"], handle);
    assert_eq!(args["changes"][1]["handle"], "nothing~0123456789ab");
}

/// The tag is of the checkout's top that git names, also when a folder under it was asked about.
#[test]
fn the_tag_of_a_folder_is_the_tag_of_its_checkout() {
    saman::Executor::new(1).unwrap().block_on(async {
        let top = std::path::PathBuf::from("/no/such/worktree");
        let found = Ok((
            std::path::PathBuf::from("/no/such/main"),
            Some(top.display().to_string()),
        ));
        let below = super::tree::checkout_from(&top.join("src"), &found)
            .await
            .unwrap();
        assert_eq!(
            below.tag(),
            Some(hefill::handle::checkout_tag(&top.to_string_lossy()).as_str())
        );
    });
}

/// The checkout that a short proof was read in is looked for among the checkouts of the repository of the call.
#[test]
fn a_refused_proof_is_found_in_another_checkout_of_the_repository() {
    let d = tempfile::tempdir().unwrap();
    let main = d.path().join("p");
    saman::entry(|b| {
        eitri::fs::create_dir_all(b, &main).unwrap();
        let git = |args: &[&str]| {
            let st = crate::proc::Command::new("git")
                .arg("-C")
                .arg(&main)
                .args(args)
                .status(b)
                .unwrap();
            assert!(st.success(), "git {args:?}");
        };
        eitri::fs::write(b, main.join("a.txt"), "one\n").unwrap();
        git(&["init", "-q", "-b", "main"]);
        git(&["add", "-A"]);
        git(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "commit",
            "-q",
            "-m",
            "one",
        ]);
        for name in ["x", "y"] {
            let dir = d.path().join(name);
            git(&["worktree", "add", "-q", "-b", name, dir.to_str().unwrap()]);
        }
        let x = d.path().join("x");
        eitri::fs::write(b, x.join("a.txt"), "only here\n").unwrap();
    })
    .unwrap();
    saman::Executor::new(1).unwrap().block_on(async {
        let (x, y) = (d.path().join("x"), d.path().join("y"));
        let (there, at_y) = crate::clock::blocking(move |b| {
            let there = eitri::fs::canonicalize(b, &x).unwrap();
            (there, eitri::fs::canonicalize(b, &y).unwrap())
        })
        .await
        .unwrap();
        let tag = hefill::handle::checkout_tag(&there.to_string_lossy());
        let index = hefill::handle::Index::new("only here\n");
        let handle = index.handle("a.txt", None, 1, 1);
        let proof = hefill::handle::Checkout::linked(tag).short_line(
            Some("a.txt"),
            &handle,
            index.short_key(1, 1),
        );
        let why = super::tree::of_another_checkout(at_y, vec![proof])
            .await
            .expect("x has the line");
        assert!(why.contains("pass `worktree`: \"x\""), "{why}");
    });
}

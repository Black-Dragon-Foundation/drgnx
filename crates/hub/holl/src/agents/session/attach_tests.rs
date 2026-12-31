//! A launch on the mock agent (`ratatoskr-mock acp`, a real process; each test waits for the launch's answer, then
//! reads the mock's log): an attach by fork carries the lock, and a fork that cannot land is a new conversation at
//! Summary level.

use super::*;
use crate::front::Front;
use crate::settings::AgentProfile;
use hermod::Event;
use runstav::methods::history::RestoreLevel;
use runstav::methods::matrix::Role;
use runstav::wire::Error;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

/// A front whose settings hold the mock profiles, in a folder of its own: `mock-claude` (log `a.log`) and
/// `mock-claude-refusing` (its `default` mode refused, log `b.log`) on one `--state` folder, `mock-agy`
/// (log `g.log`) and `mock-codex` (log `c.log`).  Its hub records sessions in `runtime.db` and keeps transcripts and queues in `hub/`.
pub(crate) struct Fx {
    pub dir: tempfile::TempDir,
    /// In its `Arc` and bound as the sessions' hub, as the server binds it: a session's cell reaches the hub through it
    /// (its row's writes, its end).
    pub front: std::sync::Arc<Front>,
    pub runtime: urdr::Handle,
    _store: urdr::Store,
    /// Whether it has the graph store with the user's lists, as the server's front has.
    lists: bool,
}

impl Fx {
    pub fn new(b: &saman::Blocking) -> Fx {
        let fx = Fx::at(b, tempfile::tempdir().unwrap(), false);
        fx.write_settings(b, None);
        fx
    }

    /// [`Fx::new`] from async code: one blocking hop.
    pub async fn open() -> Fx {
        let fx = crate::clock::blocking(Fx::new).await.unwrap();
        fx.front.start_owners();
        fx
    }

    /// [`Fx::open`] with the graph store, so the hub has a deny list to ask; ROUTE, a line of the settings file beside
    /// the mock profiles.
    pub async fn open_with_graph(route: &'static str) -> Fx {
        let fx = crate::clock::blocking(move |b| {
            let fx = Fx::at(b, tempfile::tempdir().unwrap(), true);
            let (file, text) = settings(b, fx.dir.path(), None);
            settings_file(b, &file, format!("{text}{route}\n"));
            fx
        })
        .await
        .unwrap();
        fx.front.start_owners();
        fx
    }

    /// The hub ends and a new one starts on the same folder (its settings as they are): the sessions its rows keep
    /// come back as a restart brings them ([`crate::agents::Hub::resume_all`]).
    pub async fn restart(self) -> Fx {
        self.front.core.agents.shutdown().await;
        self.front.end_now().await;
        let Fx {
            dir,
            front,
            runtime,
            _store: store,
            lists,
        } = self;
        drop((front, runtime));
        // runtime.db's store ends, joined: its lease is free for the next hub's open
        crate::clock::blocking(move |_b| store.shutdown())
            .await
            .unwrap();
        let fx = crate::clock::blocking(move |b| Fx::at(b, dir, lists))
            .await
            .unwrap();
        fx.front.start_owners();
        fx.front.refresh_settings().await;
        fx.front.core.agents.resume_all(&fx.front).await;
        fx
    }

    /// A hub on DIR (made as `new` makes it, or kept from a hub before it).
    fn at(b: &saman::Blocking, dir: tempfile::TempDir, lists: bool) -> Fx {
        // the graph writer makes work.db at the current schema
        let db = dir.path().join("work.db");
        let p = |s: &str| dir.path().join(s);
        for d in ["config", "work", "state", "home", "hub"] {
            eitri::fs::create_dir_all(b, p(d)).unwrap();
        }
        let cap = runstav::proof::Cap::generate().unwrap();
        let sock = dir.path().join("hub-x.sock");
        let coord = norn::store::CoordDb::spawn(b, db.clone());
        let deny = norn::deny::SharedDeny::load(b, &p("home"), &p("config"));
        let front = std::sync::Arc::new(if lists {
            let graph = verk::GraphStore {
                writer: coord.graph_writer().unwrap().clone(),
                pool: urdr::graph::ReadPool::open(&db, 2),
                deny: deny.clone(),
            };
            let tree = saman::tree::Tree::strict("test-front", saman::tree::Mode::InOrder);
            // first in the tree: the writer ends last, joined
            coord.register(&tree);
            let work = crate::store::WorkDb::spawn(db).unwrap();
            let bus = straumr::Bus::new(straumr::Limits::default());
            Front::with_graph(cap, sock, work, coord, Some(graph), bus, tree)
        } else {
            let work = crate::store::WorkDb::spawn(db).unwrap();
            Front::new(cap, sock, work, coord)
        });
        front.tool_hub.bind(&front);
        // the deny list is there before anything runs, as the server's start has it: the hub's own file tools ask it
        let env = runstav::paths::Env::new(
            &[(stig::HOME_VAR, p("home").to_str().unwrap())],
            rustix::process::geteuid().as_raw(),
        );
        let parsers = std::sync::Arc::new(hrafn::chunk::Parsers::text_only());
        front
            .search
            .open(&env, deny, parsers, urdr::disk::Disks::default());
        let (store, runtime) = crate::runtime_db::open(b, dir.path()).unwrap();
        front.settings.open(p("config"), runtime.clone());
        annall::done(
            front.dirs.set(crate::graph::StoreDirs {
                home: p("home"),
                config: p("config"),
                hub: p("hub"),
                checkpoints: laekr::snapshot::Checkpoints::unguarded(p("hub").join("checkpoints")),
            }),
            "attach_tests",
        );
        front.core.agents.open_store(runtime.clone());
        Fx {
            dir,
            front,
            runtime,
            _store: store,
            lists,
        }
    }

    /// The settings file with every mock profile but WITHOUT.
    pub fn write_settings(&self, b: &saman::Blocking, without: Option<&str>) {
        let (file, text) = settings(b, self.dir.path(), without);
        settings_file(b, &file, text);
    }

    /// [`Fx::write_settings`] from async code: one blocking hop.
    pub async fn rewrite_settings(&self, without: Option<&str>) {
        let (dir, without) = (self.dir.path().to_path_buf(), without.map(str::to_owned));
        crate::clock::blocking(move |b| {
            let (file, text) = settings(b, &dir, without.as_deref());
            settings_file(b, &file, text);
        })
        .await
        .unwrap();
    }
}

/// The settings file's path and its text under DIR with every mock profile but WITHOUT.
fn settings(b: &saman::Blocking, dir: &Path, without: Option<&str>) -> (PathBuf, String) {
    {
        let p = |s: &str| dir.join(s);
        let mock = skuld::workspace_bin_built(b, "domr", "ratatoskr-mock", None);
        let cmd = |kind: &str, log: &str, extra: &str| {
            format!(
                "[{mock:?}, \"acp\", \"--as\", \"{kind}\", \"--state\", {:?}, \"--log\", {:?}{extra}]",
                p("state"),
                p(log)
            )
        };
        let profiles = [
            ("mock-claude", "claude", cmd("claude", "a.log", "")),
            (
                "mock-claude-refusing",
                "claude",
                cmd("claude", "b.log", ", \"--refuse-mode\", \"default\""),
            ),
            ("mock-agy", "agy", cmd("agy", "g.log", "")),
            ("mock-codex", "codex", cmd("codex", "c.log", "")),
        ];
        let list: Vec<String> = profiles
            .iter()
            .filter(|(name, ..)| Some(*name) != without)
            .map(|(name, provider, c)| {
                // Claude Code reads a resumed conversation under its config dir: the fixture's own home
                let env = if *provider == "claude" {
                    format!(
                        ", env = [\"CLAUDE_CONFIG_DIR={}\"]",
                        p("home/.claude").display()
                    )
                } else if *provider == "agy" {
                    // Antigravity CLI starts only with a key in its profile
                    ", env = [\"GEMINI_API_KEY=mock\"]".to_owned()
                } else {
                    String::new()
                };
                format!(
                    "agents.profiles.{name} = {{ provider = \"{provider}\", command = {c}{env} }}"
                )
            })
            .collect();
        (
            p("config").join("settings.toml"),
            format!("{}\n", list.join("\n")),
        )
    }
}

impl Fx {
    pub fn work(&self) -> PathBuf {
        self.dir.path().join("work")
    }

    pub async fn profile(&self, name: &str) -> AgentProfile {
        self.front.refresh_settings().await;
        find_profile(&self.front, name).expect("the mock profile")
    }

    /// PROFILE's agent launched in the work folder for a new session id, attached by ATTACH.
    async fn launch(
        &self,
        profile: &str,
        attach: &Attach,
    ) -> Result<(Launched, tokio::sync::mpsc::Receiver<Event>), Error> {
        let p = self.profile(profile).await;
        let sid = new_sid().unwrap();
        launch(
            &self.front,
            &p,
            Role::Chat,
            &sid,
            &self.work(),
            attach,
            (None, None, &[], None),
        )
        .await
    }

    /// The values of KEY in the mock's LOG, in order.
    pub async fn logged(&self, log: &str, key: &str) -> Vec<Value> {
        eitri::fs::read_to_string_async(self.dir.path().join(log))
            .await
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter_map(|v| v.get(key).cloned())
            .collect()
    }
}

/// The settings FILE with TEXT, readable by its owner only.
fn settings_file(b: &saman::Blocking, file: &std::path::Path, text: String) {
    eitri::fs::write(b, file, text).unwrap();
    eitri::fs::set_permissions(b, file, std::fs::Permissions::from_mode(0o600)).unwrap();
}

fn fork_of(source: &str, at: Option<&str>) -> Attach {
    Attach::Fork {
        source: source.into(),
        at: at.map(|m| hermod::ForkPoint {
            message_id: m.into(),
        }),
        level: RestoreLevel::Message,
    }
}

#[test]
fn fork_keeps_the_lock() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        let (mut src, _rx) = fx.launch("mock-claude", &Attach::New).await.unwrap();
        let source = src.acp.0.to_string();
        let (mut l, _rx2) = fx
            .launch("mock-claude", &fork_of(&source, None))
            .await
            .expect("a fork");
        assert_eq!(l.level, Some(RestoreLevel::Message));
        assert_ne!(&*l.acp.0, source.as_str());
        let fork = fx.logged("a.log", "session/fork").await;
        assert_eq!(fork.len(), 1, "{fork:?}");
        assert_eq!(fork[0]["from"], json!(source));
        assert!(
            fork[0]["claude_options"].is_object(),
            "the lock's options go with the fork: {fork:?}"
        );
        // the lock is verified after a fork as after `session/new`: one that does not hold ends the launch
        let refused = fx
            .launch("mock-claude-refusing", &fork_of(&source, None))
            .await;
        let Err(e) = refused else {
            panic!("a fork whose lock does not hold launched")
        };
        assert!(e.message.contains("refused"), "{}", e.message);
        assert_eq!(
            fx.logged("b.log", "session/fork").await.len(),
            1,
            "it was a fork"
        );
        src.end_net().await;
        l.end_net().await;
        fx.front.end_now().await;
    })
}

#[test]
fn fork_failure_falls_back_to_summary() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        let (mut src, _rx) = fx.launch("mock-claude", &Attach::New).await.unwrap();
        let source = src.acp.0.to_string();
        // the provider's transcript is gone
        eitri::fs::remove_file_async(fx.dir.path().join("state").join(format!("{source}.json")))
            .await
            .unwrap();
        src.end_net().await;
        drop(src);
        let (mut l, _rx2) = fx
            .launch("mock-claude", &fork_of(&source, Some("a-1-1")))
            .await
            .expect("the session lands though its fork does not");
        assert_eq!(l.level, Some(RestoreLevel::Summary));
        assert!(l.level_why.is_some(), "the reason is returned");
        assert!(fx.logged("a.log", "session/fork").await.is_empty());
        let new: Vec<Value> = fx.logged("a.log", "session/new").await;
        assert!(
            new.iter().any(|n| n["sessionId"] == json!(&*l.acp.0)),
            "a new conversation: {new:?}"
        );
        let block = hermod::ContentBlock::Text(hermod::schema::v1::TextContent::new("hello"));
        l.conn
            .prompt(&l.acp, vec![block], None)
            .await
            .expect("the session is alive");
        l.end_net().await;
        fx.front.end_now().await;
    })
}

#[test]
fn agy_lands_as_summary() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        let (mut l, _rx) = fx
            .launch("mock-agy", &fork_of("s1", None))
            .await
            .expect("a session");
        assert_eq!(l.level, Some(RestoreLevel::Summary));
        assert!(l.level_why.is_some());
        assert_eq!(fx.logged("g.log", "session/new").await.len(), 1);
        l.end_net().await;
        fx.front.end_now().await;
    })
}

/// The queue is the session's row's: a message queued behind a busy turn is in `asession` once the turn has taken its
/// own prompt (the row that held both was written again when the turn began), and no queue file is made.
#[test]
fn the_queue_is_kept_in_the_sessions_row() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let fx = Fx::open().await;
        let p: runstav::methods::agents::StartParams =
            serde_json::from_value(json!({"profile": "mock-claude", "cwd": fx.work()})).unwrap();
        let agents = &fx.front.core.agents;
        let sid = agents
            .start(&fx.front, p, &crate::runner::user())
            .await
            .expect("a session")
            .id;
        agents.send(&sid, "silent 30".into()).unwrap();
        agents.send(&sid, "later".into()).unwrap();
        let s = agents.find_process(&sid).unwrap();
        // the turn takes "silent 30" on a task of its own: the row holds "later" alone once it has
        let (db, id) = (fx.runtime.clone(), sid.clone());
        let row = crate::clock::blocking(move |_b| {
            skuld::wait_until("the queue in the row", 60, || {
                saman::block_on_current(async {
                    s.commit().await;
                    crate::agents::session::store::read(&db, &id)
                        .await
                        .ok()
                        .flatten()
                })
                .filter(|r| r.queue.texts() == ["later"])
            })
        })
        .await
        .unwrap();
        assert!(row.rev > 0, "{row:?}");
        assert!(
            !eitri::fs::present_async(
                &fx.dir
                    .path()
                    .join(format!("hub/transcripts/{sid}.queue.json"))
            )
            .await
        );
        fx.front.end_now().await;
    })
}

/// F6b: a session's role is its row's: a role change is a change of the row, and the hub's view of the session (its
/// matrix columns, the live session's role) reads the new role at once, with no rotation to carry a copy.
#[test]
fn a_role_change_is_read_from_the_row_at_once() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let fx = Fx::open().await;
        let p: runstav::methods::agents::StartParams =
            serde_json::from_value(json!({"profile": "mock-claude", "cwd": fx.work()})).unwrap();
        let agents = &fx.front.core.agents;
        let sid = agents
            .start(&fx.front, p, &crate::runner::user())
            .await
            .expect("a session")
            .id;
        assert_eq!(
            agents.who(&sid).and_then(|w| w.role),
            Some(norn::matrix::Role::Chat)
        );
        crate::agents::session::record_role(agents, &sid, "manager").await;
        assert_eq!(
            agents.who(&sid).and_then(|w| w.role),
            Some(norn::matrix::Role::Manager),
            "the matrix columns read the row's role"
        );
        assert_eq!(
            agents.find_process(&sid).unwrap().role(),
            norn::matrix::Role::Manager,
            "the live session reads the row's role"
        );
        fx.front.end_now().await;
    })
}

/// `status` names the busy sessions (`ratatoskr update` waits on them and names them when it gives up).
#[test]
fn the_status_names_the_busy_sessions() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let fx = Fx::open().await;
            let p: runstav::methods::agents::StartParams =
                serde_json::from_value(json!({"profile": "mock-claude", "cwd": fx.work()}))
                    .unwrap();
            let sid = fx
                .front
                .core
                .agents
                .start(&fx.front, p, &crate::runner::user())
                .await
                .expect("a session")
                .id;
            let s = fx.front.core.agents.find_process(&sid).unwrap();
            s.steps_written().await;
            let busy = || fx.front.status(b).busy;
            assert!(busy().is_empty(), "an idle session");
            s.flow.sent.fetch_add(1, Ordering::SeqCst);
            assert_eq!(busy(), vec![sid.clone()]);
            s.flow.written.send_modify(|w| *w += 1);
            assert!(busy().is_empty(), "written: idle again");
            fx.front.end_now().await;
        })
    })
    .unwrap();
}

/// A turn counts as busy until its last step is written: restart-when-idle asks [`Agents::busy_count`], and a restart that
/// began while the step writer still held a closed step lost its anchors ("the store is closed").  A step handed to the
/// writer and not yet written (`sent` ahead of `written`) is busy; once the row is written the session is idle again.
#[test]
fn a_session_is_busy_until_its_last_step_is_written() {
    saman::block_on_current(async move {
        let fx = Fx::open().await;
        let p: runstav::methods::agents::StartParams =
            serde_json::from_value(json!({"profile": "mock-claude", "cwd": fx.work()})).unwrap();
        let agents = &fx.front.core.agents;
        let sid = agents
            .start(&fx.front, p, &crate::runner::user())
            .await
            .expect("a session")
            .id;
        let s = agents.find_process(&sid).unwrap();
        s.steps_written().await;
        assert_eq!(
            agents.busy_count(),
            0,
            "an idle session with its steps written"
        );
        // a step closed and handed to the writer, its row not yet written
        s.flow.sent.fetch_add(1, Ordering::SeqCst);
        assert_eq!(
            agents.busy_count(),
            1,
            "the last step is still to be written"
        );
        // the writer wrote it
        s.flow.written.send_modify(|w| *w += 1);
        assert_eq!(agents.busy_count(), 0, "written: idle again");
        fx.front.end_now().await;
    })
}

/// The hub's end ends each session's network: once `shutdown` returns, the session's `proxy.sock` is gone (the
/// agent's exit, when it is seen, leaves the network to the hub's end).
#[test]
fn the_hubs_end_ends_each_sessions_network() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let fx = Fx::open().await;
            let p: runstav::methods::agents::StartParams =
                serde_json::from_value(json!({"profile": "mock-claude", "cwd": fx.work()}))
                    .unwrap();
            let agents = &fx.front.core.agents;
            let sid = agents
                .start(&fx.front, p, &crate::runner::user())
                .await
                .expect("a session")
                .id;
            let env = fx.front.shell_env.paths_env();
            let sock =
                runstav::paths::session_dir(&env, &runstav::paths::socket_path(b, &env), &sid)
                    .unwrap()
                    .join(runstav::paths::SESSION_PROXY_SOCKET);
            assert!(
                eitri::fs::symlink_metadata_async(&sock).await.is_ok(),
                "no proxy socket at {}",
                sock.display()
            );
            agents.shutdown().await;
            assert!(
                eitri::fs::symlink_metadata_async(&sock).await.is_err(),
                "the session's proxy socket stays after the hub's end"
            );
            fx.front.end_now().await;
        })
    })
    .unwrap();
}

/// A kill whose caller is cut part way (the hub's stop ends the task that ran it, as with the workers of an outside
/// manager whose process ended) does not cut the session's clean-up: the hub's end waits for it, and its `proxy.sock`
/// is gone.
#[test]
fn the_hubs_end_waits_for_a_clean_up_whose_caller_is_gone() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let fx = Fx::open().await;
            let p: runstav::methods::agents::StartParams =
                serde_json::from_value(json!({"profile": "mock-claude", "cwd": fx.work()}))
                    .unwrap();
            let agents = &fx.front.core.agents;
            let sid = agents
                .start(&fx.front, p, &crate::runner::user())
                .await
                .expect("a session")
                .id;
            let env = fx.front.shell_env.paths_env();
            let sock =
                runstav::paths::session_dir(&env, &runstav::paths::socket_path(b, &env), &sid)
                    .unwrap()
                    .join(runstav::paths::SESSION_PROXY_SOCKET);
            {
                let mut kill = std::pin::pin!(agents.kill(&sid));
                // polled until the process left its cell: the clean-up has begun, and the kill is not polled again
                let begun = std::future::poll_fn(|cx| {
                    let ended = std::future::Future::poll(kill.as_mut(), cx).is_ready();
                    if ended || agents.find_process(&sid).is_err() {
                        std::task::Poll::Ready(ended)
                    } else {
                        cx.waker().wake_by_ref();
                        std::task::Poll::Pending
                    }
                });
                let ended = crate::clock::real_timeout(std::time::Duration::from_secs(20), begun)
                    .await
                    .expect("the kill begins its clean-up");
                assert!(!ended, "the kill ended before it could be cut");
            }
            agents.shutdown().await;
            assert!(
                eitri::fs::symlink_metadata_async(&sock).await.is_err(),
                "the session's proxy socket stays after the hub's end"
            );
            fx.front.end_now().await;
        })
    })
    .unwrap();
}

/// A start's row is on the disk before its agent is up, and the hub's start pass runs while the hub serves. The pass
/// must make no second session of that row: the second one took the table from the first, and the first one's end then
/// wrote `Exited` over the row, so that no next hub brought the session back.
#[test]
fn the_start_pass_leaves_a_session_that_is_starting() {
    saman::Executor::new(2).unwrap().block_on(async move {
        let fx = Fx::open().await;
        let (work, dir) = (fx.work(), fx.dir.path().to_path_buf());
        let (reached, release) = (work.join("reached"), work.join("release"));
        let (at, go) = (reached.clone(), release.clone());
        // a profile whose first agent says that it is there and waits; the agents after it do not wait
        crate::clock::blocking(move |b| {
            let mock = skuld::workspace_bin_built(b, "domr", "ratatoskr-mock", None);
            for fifo in [&at, &go] {
                let made = crate::proc::Command::new("mkfifo").arg(fifo).status(b);
                assert!(made.unwrap().success(), "mkfifo");
            }
            let script = format!(
                "mkdir {first:?} 2>/dev/null && {{ : >{at:?}; cat {go:?} >/dev/null; }}; \
                 exec {mock:?} acp --as claude --state {state:?} --log {log:?}",
                first = work.join("first"),
                state = dir.join("state"),
                log = dir.join("gated.log"),
            );
            let (file, text) = settings(b, &dir, None);
            let env = format!("CLAUDE_CONFIG_DIR={}", dir.join("home/.claude").display());
            let line = format!(
                "agents.profiles.mock-gated = {{ provider = \"claude\", command = [\"/bin/sh\", \"-c\", {}], \
                 env = [{}] }}",
                json!(script),
                json!(env),
            );
            settings_file(b, &file, format!("{text}{line}\n"));
        })
        .await
        .unwrap();
        fx.front.refresh_settings().await;
        let p: runstav::methods::agents::StartParams =
            serde_json::from_value(json!({"profile": "mock-gated", "cwd": fx.work()})).unwrap();
        let agents = &fx.front.core.agents;
        let user = crate::runner::user();
        // a fifo is not a regular file, so the crate's own file calls refuse it: a shell opens it
        let sh = |line: String| {
            crate::clock::blocking(move |b| {
                let ran = crate::proc::Command::new("sh").args(["-c", &line]).status(b);
                assert!(ran.unwrap().success(), "{line}");
            })
        };
        let mut start = std::pin::pin!(agents.start(&fx.front, p, &user));
        // ends when the first agent runs: the start's row is written and its launch waits
        let mut runs = std::pin::pin!(sh(format!("cat {reached:?} >/dev/null")));
        tokio::select! {
            ended = &mut start => {
                // nobody else opens it: the reader above ends too
                sh(format!(": >{reached:?}")).await.unwrap();
                panic!("the start ended before its agent ran: {:?}", ended.err());
            }
            ran = &mut runs => ran.unwrap(),
        }
        let pass = async {
            agents.resume_all(&fx.front).await;
            sh(format!(": >{release:?}")).await.unwrap();
        };
        let (started, ()) = tokio::join!(start, pass);
        started.expect("a session");
        let made = fx.logged("gated.log", "session/new").await;
        let resumed = fx.logged("gated.log", "session/resume").await;
        assert_eq!(
            (made.len(), resumed.len()),
            (1, 0),
            "the start pass made a second session of the one that was starting"
        );
        agents.shutdown().await;
        fx.front.end_now().await;
    });
}

//! Launch specs (unit): the spec each cell and role yields, validated as the hub will.  Fixtures live under
//! /tmp/glp-XXXXXX and never reach `~`; the real runs are `tests/launch_sandboxed.rs`.

use super::*;
use crate::{context_for, session_spec};
use gleipnir::{Mode, Net, Target, Tier};
use las::Enforced;
use std::fs;

struct Fx {
    _dir: tempfile::TempDir,
    b: PathBuf,
}

impl Fx {
    fn new(b2: &saman::Blocking) -> Fx {
        let dir = tempfile::Builder::new()
            .prefix("glp-")
            .tempdir_in("/tmp")
            .unwrap();
        let b = eitri::fs::canonicalize(b2, dir.path()).unwrap();
        for d in [
            "home/.claude",
            "home/.codex",
            "home/.ssh",
            "wt/.codex",
            "run",
            "t",
        ] {
            eitri::fs::create_dir_all(b2, b.join(d)).unwrap();
        }
        Fx { _dir: dir, b }
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.b.join(rel)
    }

    fn env(&self) -> Env {
        let s = |rel: &str| self.p(rel).to_str().unwrap().to_owned();
        Env::new(
            &[
                (stig::HOME_VAR, &s("home")),
                (stig::SYSTEM_RUNTIME_VAR, &s("run")),
                ("TMPDIR", &s("t")),
                ("PATH", "/usr/bin:/bin"),
            ],
            1000,
        )
    }

    fn plan(&self, login: &str) -> LaunchPlan {
        LaunchPlan {
            // a program every target has at this path (macOS has no `/bin/true`)
            argv: vec!["/bin/sh".into()],
            env: vec![("DRGNX_ROLE_HINT".into(), "x".into())],
            session_meta: None,
            protected_ro: vec![self.p("wt/.codex")],
            login_dir: Some(self.p(&format!("home/{login}"))),
            enforced: Enforced::Yes,
            gateway: false,
            trace: None,
            ro_files: Vec::new(),
            gateway_url_env: Vec::new(),
            secrets_bus: false,
            starts_apart: false,
            own_home: None,
        }
    }

    fn shape(&self, net: NetCell) -> SessionShape {
        SessionShape {
            sid: "S1".into(),
            cwd: self.p("wt"),
            write: vec![self.p("wt")],
            read: vec![],
            net,
            sockets: vec![],
            browser: None,
            resume: None,
            view: None,
        }
    }

    /// The spec for `shape`, validated for the reduced tier, in `launch_on`'s order: nothing has made the session dir
    /// before the spec is built.
    fn spec(&self, b: &saman::Blocking, plan: &LaunchPlan, shape: &SessionShape) -> gleipnir::Spec {
        self.spec_on(b, plan, shape, Tier::Reduced, Target::LinuxReduced)
    }

    /// [`Fx::spec`] for TIER and TARGET.
    fn spec_on(
        &self,
        b: &saman::Blocking,
        plan: &LaunchPlan,
        shape: &SessionShape,
        tier: Tier,
        target: Target,
    ) -> gleipnir::Spec {
        let env = self.env();
        let mut ctx = context_for(b, &env, None);
        super::open_for(b, &mut ctx, &env, shape);
        let scratch = scratch_dir(b, &env, &shape.sid).unwrap();
        let on = crate::On { b, tier, target };
        let spec = session_spec(b, on, &env, &ctx, plan, shape, &scratch)
            .unwrap()
            .spec;
        let valid = gleipnir::validate(b, spec, &ctx, target).unwrap();
        valid.spec().clone()
    }
}

/// The folder Claude Code keeps a project's sessions in, under `~/.claude/projects`: its path with every character
/// that is not an ASCII letter or digit made `-`.
fn claude_folder(project: &Path) -> String {
    project
        .to_str()
        .unwrap()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Pattern D. The CLI writes only its token file and its own session's state in its login dir (Claude's
/// `.credentials.json`, `todos` and the project folder of its cwd), never `settings.json`, hooks, commands or anything
/// else your own, unsandboxed CLI runs or reads later; and it reads only what it loads (its settings, `CLAUDE.md`, your
/// commands, …): never the folder itself, so not the keys of your Claude Code's daemon and sessions, nor another
/// project's transcripts and auto memory.
#[test]
fn a_worker_reads_and_writes_only_what_its_cli_needs_in_its_login_dir() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let login = fx.p("home/.claude");
        for d in ["commands", "daemon", "sessions", "projects/-other/memory"] {
            eitri::fs::create_dir_all(b, login.join(d)).unwrap();
        }
        for f in [
            ".credentials.json",
            "settings.json",
            "daemon/control.key",
            "sessions/9.key",
            "projects/-other/t.jsonl",
            "history.jsonl",
        ] {
            eitri::fs::write(b, login.join(f), "{}").unwrap();
        }
        let spec = fx.spec(b, &fx.plan(".claude"), &fx.shape(NetCell::ProviderOnly));
        assert_eq!(
            spec.write,
            vec![
                fx.p("wt"),
                login.join(".credentials.json"),
                login.join("todos"),
                login.join("projects").join(claude_folder(&fx.p("wt"))),
            ]
        );
        for r in ["settings.json", "commands"] {
            assert!(spec.read.contains(&login.join(r)), "{r}: {:?}", spec.read);
        }
        let all: Vec<&PathBuf> = spec.read.iter().chain(&spec.write).collect();
        let others = login.join("projects").join("-other");
        for never in [
            fx.p("home"),
            fx.p("home/.ssh"),
            fx.p("home/.codex"),
            login.clone(),
            login.join("daemon"),
            login.join("sessions"),
            login.join("projects"),
            others,
            login.join("history.jsonl"),
        ] {
            assert!(
                !all.iter().any(|p| never.starts_with(p)),
                "{} is bound: {all:?}",
                never.display()
            );
        }
        assert!(spec.home.is_none());
        assert_eq!(spec.chdir, fx.p("wt"));
    })
    .unwrap();
}

/// Pattern D. A file the CLI loads that is a link into your dotfiles is read at its true name, and on the full tier
/// bound read-only where the CLI looks for it; the folder it lies in is not shown.
#[test]
fn a_linked_settings_file_is_read_where_it_really_is() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        eitri::fs::create_dir_all(b, fx.p("home/dotfiles")).unwrap();
        eitri::fs::write(b, fx.p("home/dotfiles/settings.json"), "{}").unwrap();
        let link = fx.p("home/.claude/settings.json");
        eitri::fs::symlink(b, fx.p("home/dotfiles/settings.json"), &link).unwrap();
        let shape = fx.shape(NetCell::ProviderOnly);
        let reduced = fx.spec(b, &fx.plan(".claude"), &shape);
        let real = fx.p("home/dotfiles/settings.json");
        assert!(reduced.read.contains(&real), "{:?}", reduced.read);
        assert!(!reduced.read.contains(&link) && !reduced.read.contains(&fx.p("home/dotfiles")));
        let full = fx.spec_on(
            b,
            &fx.plan(".claude"),
            &shape,
            Tier::Full,
            Target::LinuxBwrap,
        );
        assert!(
            full.binds
                .iter()
                .any(|b| b.mode == Mode::Ro && b.source == real && b.dest == link),
            "{:?}",
            full.binds
        );
    })
    .unwrap();
}

/// Pattern D. Codex gets its token file writable in place, what it loads readable, and nothing of another CLI's.
/// Its sessions' folder (`sessions`) holds your own sessions too: on the full tier each session gets an empty one of
/// its own, from its scratch, bound over yours; the reduced tier cannot bind and gives none.
#[test]
fn each_cli_keeps_its_sessions_in_a_folder_of_its_own() {
    saman::entry(|b2| {
        let fx = Fx::new(b2);
        eitri::fs::write(b2, fx.p("home/.codex/auth.json"), "{}").unwrap();
        eitri::fs::write(b2, fx.p("home/.codex/config.toml"), "").unwrap();
        eitri::fs::create_dir_all(b2, fx.p("home/.codex/sessions")).unwrap();
        let shape = fx.shape(NetCell::ProviderOnly);
        let c = fx.p("home/.codex");
        let own = scratch_path(&fx.env(), "S1").join("login");
        for (tier, target) in [
            (Tier::Reduced, Target::LinuxReduced),
            (Tier::Full, Target::LinuxBwrap),
        ] {
            let codex = fx.spec_on(b2, &fx.plan(".codex"), &shape, tier, target);
            assert_eq!(
                codex.write,
                vec![fx.p("wt"), c.join("auth.json"), c.join("log")]
            );
            assert!(codex.read.contains(&c.join("config.toml")));
            assert!(
                !codex
                    .read
                    .iter()
                    .chain(&codex.write)
                    .any(|p| c.starts_with(p))
            );
            assert!(!codex.read.contains(&c.join("sessions")));
            let bound = codex.binds.iter().find(|b| b.dest == c.join("sessions"));
            match tier {
                Tier::Full => assert_eq!(
                    bound.map(|b| (b.mode, &b.source)),
                    Some((Mode::Rw, &own.join("sessions"))),
                    "{:?}",
                    codex.binds
                ),
                _ => assert!(bound.is_none(), "{:?}", codex.binds),
            }
        }
    })
    .unwrap();
}

#[test]
fn protected_paths_are_bound_read_only() {
    saman::entry(|b2| {
        let fx = Fx::new(b2);
        let spec = fx.spec(b2, &fx.plan(".codex"), &fx.shape(NetCell::ProviderOnly));
        let pin = spec.binds.iter().find(|b| b.source == fx.p("wt/.codex"));
        assert_eq!(pin.map(|b| b.mode), Some(Mode::Ro), "{:?}", spec.binds);
        assert!(spec.binds.iter().all(|b| b.mode == Mode::Ro));
    })
    .unwrap();
}

#[test]
fn the_login_dir_is_the_plans_own_alone() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let claude = fx.spec(b, &fx.plan(".claude"), &fx.shape(NetCell::ProviderOnly));
        let codex = fx.spec(b, &fx.plan(".codex"), &fx.shape(NetCell::ProviderOnly));
        let under = |spec: &gleipnir::Spec, d: &str| {
            spec.read
                .iter()
                .chain(&spec.write)
                .any(|p| p.starts_with(fx.p(d)))
        };
        assert!(under(&claude, "home/.claude"));
        assert!(!claude.read.contains(&fx.p("home/.claude")));
        assert!(!claude.write.contains(&fx.p("home/.claude")));
        assert!(!under(&claude, "home/.codex"));
        assert!(under(&codex, "home/.codex"));
        assert!(!codex.read.contains(&fx.p("home/.codex")));
        assert!(!codex.write.contains(&fx.p("home/.codex")));
        assert!(!under(&codex, "home/.claude"));
    })
    .unwrap();
}

#[test]
fn provider_cells_go_through_the_relay_and_open_shares() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        for cell in [NetCell::ProviderOnly, NetCell::ProviderAndPackages] {
            let spec = fx.spec(b, &fx.plan(".claude"), &fx.shape(cell));
            let Net::Isolated { relay, .. } = &spec.net else {
                panic!("{cell:?} is not isolated: {:?}", spec.net);
            };
            assert_eq!(relay.len(), 1);
            let proxy = format!("http://127.0.0.1:{}", relay[0].port);
            assert!(spec.env.contains(&("HTTPS_PROXY".into(), proxy)));
            assert!(spec.sockets.contains(&relay[0].socket));
        }
        let open = fx.spec(b, &fx.plan(".claude"), &fx.shape(NetCell::Open));
        assert_eq!(open.net, Net::Shared);
        assert!(open.env.iter().all(|(k, _)| k != "HTTPS_PROXY"));
    })
    .unwrap();
}

/// A session on the gateway's socket (a sandboxed gateway profile) gets a second relay port, to its `gateway.sock`,
/// and its `ANTHROPIC_BASE_URL` is that port's, whatever the plan's env said, with loopback kept off the proxy; a
/// subscription profile's spec has the proxy's relay alone and no base URL.  Such a plan with an open network is
/// refused.
#[test]
fn a_gateway_session_gets_a_second_relay_to_its_gateway_socket() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let base = |spec: &gleipnir::Spec| -> Vec<String> {
            spec.env
                .iter()
                .filter(|(k, _)| k == "ANTHROPIC_BASE_URL")
                .map(|(_, v)| v.clone())
                .collect()
        };
        let sub = fx.spec(b, &fx.plan(".claude"), &fx.shape(NetCell::ProviderOnly));
        let Net::Isolated { relay, .. } = &sub.net else {
            panic!("not isolated: {:?}", sub.net);
        };
        assert_eq!(relay.len(), 1);
        assert!(base(&sub).is_empty());

        let mut plan = fx.plan(".claude");
        plan.gateway = true;
        plan.env.extend([
            ("ANTHROPIC_BASE_URL".into(), "http://127.0.0.1:9".into()),
            ("ANTHROPIC_AUTH_TOKEN".into(), "tok".into()),
        ]);
        let gw = fx.spec(b, &plan, &fx.shape(NetCell::ProviderOnly));
        let Net::Isolated { relay, .. } = &gw.net else {
            panic!("not isolated: {:?}", gw.net);
        };
        assert_eq!(relay.len(), 2);
        let run = gw.run.as_ref().expect("a session dir").source.clone();
        assert_eq!(relay[0].socket, run.join("proxy.sock"));
        assert_eq!(relay[1].socket, run.join("gateway.sock"));
        assert_ne!(relay[0].port, relay[1].port);
        assert!(gw.sockets.contains(&relay[1].socket));
        assert_eq!(base(&gw), [format!("http://127.0.0.1:{}", relay[1].port)]);
        assert!(
            gw.env
                .contains(&("NO_PROXY".into(), "127.0.0.1,localhost".into()))
        );
        assert!(
            gw.env
                .contains(&("ANTHROPIC_AUTH_TOKEN".into(), "tok".into()))
        );
        assert!(gw.env.contains(&(
            "HTTPS_PROXY".into(),
            format!("http://127.0.0.1:{}", relay[0].port)
        )));

        let env = fx.env();
        let ctx = context_for(b, &env, None);
        let scratch = scratch_dir(b, &env, "S1").unwrap();
        let open = session_spec(
            b,
            crate::On {
                b,
                tier: Tier::Reduced,
                target: Target::LinuxReduced,
            },
            &env,
            &ctx,
            &plan,
            &fx.shape(NetCell::Open),
            &scratch,
        );
        assert!(open.is_err(), "an open gateway session was built");
    })
    .unwrap();
}

#[test]
fn the_session_dir_is_read_only_and_holds_the_hub_socket() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let spec = fx.spec(b, &fx.plan(".claude"), &fx.shape(NetCell::ProviderOnly));
        let run = spec.run.expect("a session dir");
        assert_eq!(run.mode, Mode::Ro);
        assert!(spec.sockets.contains(&run.source.join("hub.sock")));
        // The lock's env comes last, after the base.
        assert_eq!(spec.env.last().unwrap().0, "DRGNX_ROLE_HINT");
    })
    .unwrap();
}

/// `agents/start` and the probe build the spec of a session id nothing has used yet: no MCP session and no agent
/// socket has made `s/SID`, and Gleipnir requires `run`'s source to exist.  The spec makes it, private; the sockets it
/// names need not exist yet (the hub binds `mcp.sock` after, and nothing inside needs one at start).
#[test]
fn the_spec_makes_the_session_dir_it_binds() {
    saman::entry(|b| {
        use std::os::unix::fs::PermissionsExt;
        let fx = Fx::new(b);
        let env = fx.env();
        let dir = paths::session_dir(&env, &paths::socket_path(b, &env), "S1").unwrap();
        assert!(
            eitri::fs::symlink_metadata(b, &dir).is_err(),
            "made too early"
        );
        let spec = fx.spec(b, &fx.plan(".claude"), &fx.shape(NetCell::ProviderOnly));
        assert_eq!(spec.run.map(|r| r.source), Some(dir.clone()));
        let mode = eitri::fs::metadata(b, &dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "{mode:o}");
        assert!(spec.sockets.iter().all(|s| !eitri::fs::present(b, s)));
    })
    .unwrap();
}

#[test]
fn a_plain_chat_works_in_a_scratch_dir_with_no_home() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let env = fx.env();
        let scratch = scratch_dir(b, &env, "C1").unwrap();
        assert!(scratch.starts_with(fx.p("t")));
        let shape = SessionShape {
            sid: "C1".into(),
            cwd: scratch.clone(),
            write: vec![scratch.clone()],
            read: vec![],
            net: NetCell::ProviderOnly,
            sockets: vec![],
            browser: None,
            resume: None,
            view: None,
        };
        let spec = fx.spec(b, &fx.plan(".claude"), &shape);
        assert_eq!(spec.chdir, scratch);
        let login = fx.p("home/.claude");
        assert_eq!(
            spec.write,
            vec![
                scratch.clone(),
                login.join("todos"),
                login.join("projects").join(claude_folder(&scratch)),
            ]
        );
        assert!(spec.read.iter().all(|p| p != &fx.p("home")));
        assert!(matches!(spec.net, Net::Isolated { .. }));
    })
    .unwrap();
}

#[test]
fn a_chat_is_not_a_worker_and_a_bad_session_id_is_refused() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let req = SandboxReq {
            sid: "S1".into(),
            worktree: fx.p("wt"),
            read: vec![],
            net: NetCell::ProviderOnly,
            role: Role::Chat,
        };
        // the reduced tier's sandbox is found on every host: the role is refused before it is used
        let helper = crate::helper_at(Path::new("/usr/bin/drgnx"));
        let sb = Sandbox::detect(b, Tier::Reduced, helper, None).unwrap();
        let refused = saman::Executor::new(1).unwrap().block_on(spawn(
            &sb,
            &fx.env(),
            &fx.plan(".claude"),
            &req,
            None,
            None,
        ));
        let why = refused.expect_err("a chat has no worktree").message;
        assert!(why.contains("a chat has no worktree"), "{why}");
        assert!(scratch_dir(b, &fx.env(), "../x").is_err());
    })
    .unwrap();
}

/// The editor's agents panel and review start a chat with the project as its cwd (with the trailing slash of
/// `default-directory`): the project is the cwd and read-only, the scratch dir the only writable path beside the login
/// dir, the network provider-only, and nothing is made in the project.
#[test]
fn a_chat_in_a_project_reads_it_and_writes_only_its_scratch() {
    saman::entry(|b| {
        use las::PROTECTED_RO;
        let fx = Fx::new(b);
        let env = fx.env();
        let project = fx.p("proj");
        eitri::fs::create_dir_all(b, project.join(".git/hooks")).unwrap();
        eitri::fs::write(b, project.join(".git/config"), "[core]\n").unwrap();
        let mut plan = fx.plan(".claude");
        plan.protected_ro = PROTECTED_RO.iter().map(PathBuf::from).collect();
        let given = PathBuf::from(format!("{}/", project.display()));
        let (plan, shape) = chat_launch(b, &env, &plan, "C1", &given).unwrap();
        let spec = fx.spec(b, &plan, &shape);
        let scratch = scratch_path(&env, "C1");
        assert_eq!(spec.chdir, project);
        assert!(spec.read.contains(&project), "{:?}", spec.read);
        // the project's folder in `~/.claude/projects` is yours (its transcripts, its auto memory): never the chat's here
        let login = fx.p("home/.claude");
        assert_eq!(spec.write, vec![scratch, login.join("todos")]);
        assert!(
            spec.binds.iter().all(|b| !b.dest.starts_with(&login)),
            "{:?}",
            spec.binds
        );
        for w in &spec.write {
            assert!(
                !w.starts_with(&project) && !project.starts_with(w),
                "{} is writable",
                w.display()
            );
        }
        assert!(
            spec.binds
                .iter()
                .all(|b| b.mode == Mode::Ro && !b.source.starts_with(&project)),
            "{:?}",
            spec.binds
        );
        assert!(matches!(spec.net, Net::Isolated { .. }));
        assert!(spec.env.iter().any(|(k, _)| k == "HTTPS_PROXY"));
        for rel in PROTECTED_RO {
            if !rel.starts_with(".git") {
                assert!(
                    !eitri::fs::present(b, project.join(rel)),
                    "{rel} was made in the project"
                );
            }
        }
        // a plain checkout's git folder is inside the project: nothing more is bound but the login dir
        assert_eq!(
            spec.read
                .iter()
                .filter(|r| !r.starts_with(&project) && **r != login)
                .count(),
            0,
            "{:?}",
            spec.read
        );
        // a linked worktree of a repository elsewhere: its common git folder (which holds its own) is read-only, and
        // nowhere in the write set or the binds
        let common = fx.p("repo/.git");
        let own = common.join("worktrees/lw");
        for d in ["objects", "refs/heads", "hooks"] {
            eitri::fs::create_dir_all(b, common.join(d)).unwrap();
        }
        eitri::fs::create_dir_all(b, &own).unwrap();
        eitri::fs::write(b, own.join("commondir"), "../..\n").unwrap();
        let linked = fx.p("lw");
        eitri::fs::create_dir_all(b, &linked).unwrap();
        eitri::fs::write(
            b,
            linked.join(".git"),
            format!("gitdir: {}\n", own.display()),
        )
        .unwrap();
        let (plan, shape) = chat_launch(b, &env, &fx.plan(".claude"), "C2", &linked).unwrap();
        let spec = fx.spec(b, &plan, &shape);
        assert_eq!(spec.chdir, linked);
        // the login dir holds nothing the CLI loads here: none of it is read
        assert_eq!(spec.read, vec![linked.clone(), common.clone()]);
        assert_eq!(
            spec.write,
            vec![scratch_path(&env, "C2"), login.join("todos")]
        );
        for w in &spec.write {
            assert!(
                !w.starts_with(fx.p("repo")) && !common.starts_with(w),
                "{} is writable",
                w.display()
            );
        }
        assert!(
            spec.binds
                .iter()
                .all(|b| !b.source.starts_with(fx.p("repo")))
        );
        // a `.git` file whose folder does not resolve is refused
        eitri::fs::write(b, linked.join(".git"), "gitdir: /nowhere/at/all\n").unwrap();
        let refused = chat_launch(b, &env, &fx.plan(".claude"), "C2", &linked).unwrap_err();
        assert_eq!(refused.path, Some(linked.join(".git")), "{refused}");
        // a project that is not a folder is refused, and a chat still never takes the worktree launch
        assert!(chat_launch(b, &env, &fx.plan(".claude"), "C1", &fx.p("missing")).is_err());
        assert_eq!(
            kind(Role::Chat, &project, &scratch_path(&env, "C1")),
            Kind::Chat
        );
    })
    .unwrap();
}

/// Pattern D. A chat in your project runs where your own Claude Code keeps that project's transcripts and auto memory
/// (`projects/<the project's path>` in Claude's login dir): on the full tier the chat gets an empty folder of its own,
/// in its scratch, bound over that one, so it neither reads nor writes yours.  The reduced tier cannot bind: it gives
/// none.
#[test]
fn a_project_chat_keeps_its_claude_project_folder_apart_from_yours() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let env = fx.env();
        let project = fx.p("proj");
        eitri::fs::create_dir_all(b, &project).unwrap();
        let yours = fx.p("home/.claude/projects").join(claude_folder(&project));
        eitri::fs::create_dir_all(b, yours.join("memory")).unwrap();
        let (plan, shape) = chat_launch(b, &env, &fx.plan(".claude"), "C1", &project).unwrap();
        let full = fx.spec_on(b, &plan, &shape, Tier::Full, Target::LinuxBwrap);
        let own = scratch_path(&env, "C1").join("claude-project");
        assert!(
            full.binds
                .iter()
                .any(|b| b.mode == Mode::Rw && b.source == own && b.dest == yours),
            "{:?}",
            full.binds
        );
        assert!(eitri::fs::is_dir(b, &own));
        let reduced = fx.spec(b, &plan, &shape);
        for spec in [&full, &reduced] {
            assert!(
                !spec
                    .write
                    .iter()
                    .any(|w| yours.starts_with(w) || w.starts_with(&yours)),
                "{:?}",
                spec.write
            );
        }
        assert!(reduced.binds.iter().all(|b| b.dest != yours));
    })
    .unwrap();
}

/// A chat that goes on in a copy of your past conversation: the launch after it closed (a wake, an exit, an idle close)
/// builds the spec with the same grant. What was written in the copy meanwhile is still there, and a conversation that
/// you went on with in your terminal is not copied over it.
#[test]
fn a_second_launch_keeps_what_was_written_in_the_copy() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let env = fx.env();
        let project = fx.p("proj");
        eitri::fs::create_dir_all(b, &project).unwrap();
        let yours = fx.p("home/.claude/projects").join(claude_folder(&project));
        eitri::fs::create_dir_all(b, yours.join("A/subagents")).unwrap();
        let files = ["A.jsonl", "A/subagents/agent-1.jsonl"];
        for file in files {
            eitri::fs::write(b, yours.join(file), "yours\n").unwrap();
        }
        let (plan, mut shape) = chat_launch(b, &env, &fx.plan(".claude"), "C1", &project).unwrap();
        shape.resume = Some(crate::Grant {
            provider: minni::Provider::Claude,
            root: fx.p("home/.claude"),
            file: yours.join("A.jsonl"),
            route: runstav::methods::past::PastRoute::Copy,
        });
        // the hub makes the copy at the start of the session, before its first launch
        let kept = crate::kept_dir(&runstav::paths::state_dir(&env).join("hub"), "C1");
        let grant = shape.resume.clone().unwrap();
        crate::keep_past(b, &grant, &kept).unwrap();
        let own = kept.join("claude-project");
        let bound = |spec: &gleipnir::Spec| {
            spec.binds
                .iter()
                .filter(|x| x.dest == yours)
                .map(|x| x.source.clone())
                .collect::<Vec<_>>()
        };
        let first = fx.spec_on(b, &plan, &shape, Tier::Full, Target::LinuxBwrap);
        assert_eq!(bound(&first), std::slice::from_ref(&own));
        for file in files {
            eitri::fs::write(b, own.join(file), "yours\nin drgnx\n").unwrap();
            eitri::fs::write(b, yours.join(file), "yours\nin the terminal\n").unwrap();
        }
        // a wake, with the grant and, after a restart of the hub, without it; the original can be gone by then
        eitri::fs::remove_file(b, yours.join("A.jsonl")).unwrap();
        for grant in [Some(grant), None] {
            shape.resume = grant;
            let spec = fx.spec_on(b, &plan, &shape, Tier::Full, Target::LinuxBwrap);
            assert_eq!(bound(&spec), std::slice::from_ref(&own));
            for file in files {
                let now = eitri::fs::read_to_string(b, own.join(file)).unwrap();
                assert_eq!(now, "yours\nin drgnx\n", "{file}");
            }
        }
    })
    .unwrap();
}

/// B3: the lock's real list is relative; it is pinned inside the worktree, missing entries included.
#[test]
fn the_real_protected_list_is_pinned_in_the_worktree() {
    saman::entry(|b2| {
        use las::PROTECTED_RO;
        let fx = Fx::new(b2);
        eitri::fs::create_dir_all(b2, fx.p("wt/.git")).unwrap();
        let mut plan = fx.plan(".claude");
        plan.protected_ro = PROTECTED_RO.iter().map(PathBuf::from).collect();
        let spec = fx.spec(b2, &plan, &fx.shape(NetCell::ProviderOnly));
        for rel in PROTECTED_RO {
            let want = fx.p("wt").join(rel);
            let pin = spec.binds.iter().find(|b| b.source == want);
            assert_eq!(
                pin.map(|b| b.mode),
                Some(Mode::Ro),
                "{rel}: {:?}",
                spec.binds
            );
            assert!(
                eitri::fs::present(b2, &want),
                "{rel} is made so it can be pinned"
            );
        }
        assert!(
            eitri::fs::is_file(b2, fx.p("wt/.envrc")) && eitri::fs::is_dir(b2, fx.p("wt/.claude"))
        );
    })
    .unwrap();
}

/// B3: a linked worktree has `.git` as a file, so `.git/hooks` has no place to be pinned; the rest still are.
#[test]
fn a_linked_worktrees_missing_hooks_dir_is_left_out() {
    saman::entry(|b| {
        use las::PROTECTED_RO;
        let fx = Fx::new(b);
        eitri::fs::write(b, fx.p("wt/.git"), "gitdir: /elsewhere").unwrap();
        let mut plan = fx.plan(".claude");
        plan.protected_ro = PROTECTED_RO.iter().map(PathBuf::from).collect();
        let spec = fx.spec(b, &plan, &fx.shape(NetCell::ProviderOnly));
        assert!(spec.binds.iter().all(|b| !b.source.ends_with(".git/hooks")));
        assert!(spec.binds.iter().any(|b| b.source == fx.p("wt/.envrc")));
    })
    .unwrap();
}

/// B4: a worktree under `<state>/hub/runs` (inside closed folders) is refused by validation unless the context opens
/// the run root; the context opens that root and nothing else of the state folder.
#[test]
fn a_worktree_under_the_hub_run_root_launches_with_only_the_run_root_opened() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let env = fx.env();
        let state = paths::state_dir(&env);
        let wt = state.join("hub/runs/w1");
        eitri::fs::create_dir_all(b, &wt).unwrap();
        let shape = SessionShape {
            sid: "S1".into(),
            cwd: wt.clone(),
            write: vec![wt.clone()],
            read: vec![],
            net: NetCell::ProviderOnly,
            sockets: vec![],
            browser: None,
            resume: None,
            view: None,
        };
        let plan = fx.plan(".claude");
        let scratch = scratch_dir(b, &env, &shape.sid).unwrap();
        let build_of = |ctx: &gleipnir::Context, plan: &LaunchPlan| {
            let on = crate::On {
                b,
                tier: Tier::Reduced,
                target: Target::LinuxReduced,
            };
            let spec = session_spec(b, on, &env, ctx, plan, &shape, &scratch)
                .unwrap()
                .spec;
            gleipnir::validate(b, spec, ctx, Target::LinuxReduced)
        };
        let build = |ctx: &gleipnir::Context| build_of(ctx, &plan);
        let ctx = context_for(b, &env, None);
        // the run root, the data dir's downloaded browsers and the three hub-owned CLI homes: nothing else of the state
        // folder
        let mut open = vec![
            eitri::fs::canonicalize(b, state.join("hub"))
                .unwrap()
                .join("runs"),
            crate::true_name(b, &paths::data_dir(&env).join("browsers")).unwrap(),
            // the homes of the extensions' agent programs
            crate::true_name(b, &paths::data_dir(&env).join(las::AGENT_HOMES)).unwrap(),
            // Kimi Code's, DeepSeek Harness's and a gateway Codex's hub-owned homes
            crate::true_name(b, &state.join("agents").join("kimi-code")).unwrap(),
            crate::true_name(b, &state.join("agents").join("dsh")).unwrap(),
            crate::true_name(b, &state.join("agents").join("codex")).unwrap(),
        ];
        open.sort();
        assert_eq!(ctx.open_inside_closed, open);
        build(&ctx).expect("the shipped layout validates");
        let mut shut = ctx.clone();
        shut.open_inside_closed.clear();
        let refused =
            build(&shut).expect_err("the closed folder refuses the tree when nothing is opened");
        assert_eq!(refused.rule, gleipnir::Rule::Closed, "{refused}");
        // of the opened folder with those homes, a session of an extension has its own one, a session of ours none
        let homes = paths::data_dir(&env).join(las::AGENT_HOMES);
        eitri::fs::create_dir_all(b, homes.join("a")).unwrap();
        eitri::fs::create_dir_all(b, homes.join("b")).unwrap();
        let homes = crate::true_name(b, &homes).unwrap();
        let below = |plan: &LaunchPlan| {
            let valid = build_of(&ctx, plan).expect("the session's spec validates");
            let spec = valid.spec();
            spec.read
                .iter()
                .chain(&spec.write)
                .chain(spec.binds.iter().map(|bind| &bind.source))
                .filter(|path| path.starts_with(&homes))
                .cloned()
                .collect::<std::collections::BTreeSet<_>>()
        };
        for login in [".claude", ".codex"] {
            assert_eq!(below(&fx.plan(login)), Default::default(), "{login}");
        }
        let of_extension = LaunchPlan {
            login_dir: None,
            own_home: Some(homes.join("a")),
            ..fx.plan(".claude")
        };
        assert_eq!(below(&of_extension), [homes.join("a")].into());
        // a folder elsewhere in the state folder is not opened by it
        let mut other = shape.clone();
        other.write = vec![state.join("hub")];
        other.cwd = state.join("hub");
        assert!(
            session_spec(
                b,
                crate::On {
                    b,
                    tier: Tier::Reduced,
                    target: Target::LinuxReduced
                },
                &env,
                &ctx,
                &plan,
                &other,
                &scratch
            )
            .and_then(|s| gleipnir::validate(b, s.spec, &ctx, Target::LinuxReduced))
            .is_err()
        );
    })
    .unwrap();
}

/// The shipped layout: a plan run's or manager worker's tree is a snapshot, `.git` a copy of the run's store inside
/// the tree under `<state>/hub/runs`.  The hooks and config in it (and a submodule's) are pinned read-only; the
/// source repository's `.git` is nowhere in the spec, readable or writable.
#[test]
fn a_snapshot_workers_git_folder_is_its_own_and_the_source_repo_is_not_given() {
    saman::entry(|b2| {
        use las::PROTECTED_RO;
        let fx = Fx::new(b2);
        let env = fx.env();
        let source = fx.p("repo/.git");
        eitri::fs::create_dir_all(b2, source.join("refs/heads")).unwrap();
        let wt = paths::state_dir(&env).join("hub/runs/w1");
        for d in ["objects", "refs/heads", "hooks", "modules/sub/hooks"] {
            eitri::fs::create_dir_all(b2, wt.join(".git").join(d)).unwrap();
        }
        eitri::fs::write(b2, wt.join(".git/config"), "[core]\n").unwrap();
        eitri::fs::write(b2, wt.join(".git/modules/sub/config"), "[core]\n").unwrap();
        let mut plan = fx.plan(".claude");
        plan.protected_ro = PROTECTED_RO.iter().map(PathBuf::from).collect();
        let req = SandboxReq {
            sid: "S1".into(),
            worktree: wt.clone(),
            read: vec![],
            net: NetCell::ProviderOnly,
            role: Role::Worker,
        };
        let (plan, shape) = worktree_launch(b2, &plan, &req);
        let spec = fx.spec(b2, &plan, &shape);
        assert_eq!(spec.write[0], wt);
        for pinned in [
            ".git/hooks",
            ".git/config",
            ".git/modules/sub/hooks",
            ".git/modules/sub/config",
        ] {
            let pin = spec.binds.iter().find(|b| b.source == wt.join(pinned));
            assert_eq!(
                pin.map(|b| b.mode),
                Some(Mode::Ro),
                "{pinned}: {:?}",
                spec.binds
            );
        }
        assert!(
            spec.binds
                .iter()
                .all(|b| b.source != wt.join(".git/objects"))
        );
        let named = spec
            .read
            .iter()
            .chain(&spec.write)
            .chain(spec.binds.iter().map(|b| &b.source));
        for p in named {
            assert!(
                !p.starts_with(fx.p("repo")),
                "{} names the source repository",
                p.display()
            );
        }
        // the same for a linked worktree of the source (a session the user started in one): its common folder is the
        // user's repository, so nothing of it is opened or pinned
        eitri::fs::create_dir_all(b2, source.join("worktrees/w2")).unwrap();
        eitri::fs::write(b2, source.join("worktrees/w2/commondir"), "../..\n").unwrap();
        let linked = paths::state_dir(&env).join("hub/runs/w2");
        eitri::fs::create_dir_all(b2, &linked).unwrap();
        eitri::fs::write(
            b2,
            linked.join(".git"),
            format!("gitdir: {}\n", source.join("worktrees/w2").display()),
        )
        .unwrap();
        let req = SandboxReq {
            worktree: linked.clone(),
            ..req
        };
        let (plan, shape) = worktree_launch(b2, &fx.plan(".claude"), &req);
        assert_eq!(shape.write, vec![linked]);
        assert!(
            plan.protected_ro
                .iter()
                .all(|p| !p.starts_with(fx.p("repo")))
        );
        // the stubs the hub made for the lock's files go with the session, unless the agent filled them
        assert!(
            eitri::fs::is_file(b2, wt.join(".envrc"))
                && eitri::fs::is_file(b2, wt.join("mise.toml"))
        );
        eitri::fs::write(b2, wt.join("mise.toml"), "[tools]\n").unwrap();
        crate::remove_stubs(b2, &scratch_path(&env, "S1"), &wt);
        assert!(
            !eitri::fs::present(b2, wt.join(".envrc")),
            "an empty stub is removed"
        );
        assert!(
            eitri::fs::present(b2, wt.join("mise.toml")),
            "a file with content stays"
        );
    })
    .unwrap();
}

/// A home with the usual toolchain layouts: `~/.local/bin/claude` a link into Claude's versioned install, a mise
/// install with an npm credential beside it, mise's shims (links to the mise binary), and cargo's bin dir with the
/// credentials file next to it (not in it).  ENV's `PATH` is `path`, its entries relative to the fixture.
struct Tools {
    fx: Fx,
}

impl Tools {
    fn new(b: &saman::Blocking) -> Tools {
        use std::os::unix::fs::PermissionsExt;
        let fx = Fx::new(b);
        let file = |rel: &str, mode: u32| {
            let p = fx.p(rel);
            eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
            eitri::fs::write(b, &p, "x").unwrap();
            eitri::fs::set_permissions(b, &p, fs::Permissions::from_mode(mode)).unwrap();
            p
        };
        let link = |rel: &str, to: &Path| {
            let p = fx.p(rel);
            eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
            eitri::fs::symlink(b, to, p).unwrap();
        };
        let claude = file("home/.local/share/claude/versions/2.1.0/claude", 0o755);
        link("home/.local/bin/claude", &claude);
        let mise = file("home/.local/bin/mise", 0o755);
        file("home/.local/share/mise/installs/node/22.1/bin/node", 0o755);
        file("home/.local/share/mise/installs/node/22.1/etc/npmrc", 0o600);
        link("home/.local/share/mise/shims/node", &mise);
        file("home/.cargo/bin/cargo", 0o755);
        file("home/.cargo/credentials.toml", 0o600);
        file("home/.cache/agent/run", 0o755);
        Tools { fx }
    }

    fn env(&self, path: &[&str]) -> Env {
        let s = |rel: &str| self.fx.p(rel).to_str().unwrap().to_owned();
        let mut dirs: Vec<String> = path
            .iter()
            .map(|d| {
                if d.starts_with('/') {
                    d.to_string()
                } else {
                    s(d)
                }
            })
            .collect();
        dirs.extend(["/usr/bin".to_string(), "/bin".to_string()]);
        Env::new(
            &[
                (stig::HOME_VAR, &s("home")),
                (stig::SYSTEM_RUNTIME_VAR, &s("run")),
                ("TMPDIR", &s("t")),
                ("PATH", &dirs.join(":")),
            ],
            1000,
        )
    }

    /// The session spec for a worker running ARGV under ENV, built and validated for TIER.
    fn spec(
        &self,
        b: &saman::Blocking,
        env: &Env,
        argv: &[&str],
        tier: Tier,
    ) -> Result<crate::SessionSpec, gleipnir::Refusal> {
        let target = match tier {
            Tier::Full => Target::LinuxBwrap,
            Tier::Reduced => Target::LinuxReduced,
        };
        let ctx = context_for(b, env, None);
        let mut plan = self.fx.plan(".claude");
        plan.argv = argv.iter().map(Into::into).collect();
        let shape = self.fx.shape(NetCell::ProviderOnly);
        let scratch = scratch_dir(b, env, &shape.sid).unwrap();
        let on = crate::On { b, tier, target };
        let built = session_spec(b, on, env, &ctx, &plan, &shape, &scratch)?;
        let valid = gleipnir::validate(b, built.spec, &ctx, target)?;
        Ok(crate::SessionSpec {
            spec: valid.spec().clone(),
            program: built.program,
        })
    }
}

const TOOL_PATH: [&str; 4] = [
    "home/.local/bin",
    "home/.local/share/mise/shims",
    "home/.local/share/mise/installs/node/22.1/bin",
    "home/.cargo/bin",
];

/// The toolchain roots of PATH are read-only: the bin dirs and install roots (Claude's versions behind its link, the
/// mise install), never a tool home or the shims folder; the credential file inside a root is hidden, and the one
/// beside cargo's bin dir is not in any root.  The program is its PATH hit, which the sandbox shows.
#[test]
fn the_toolchain_roots_are_read_only_and_their_credentials_hidden() {
    saman::entry(|b| {
        let t = Tools::new(b);
        let p = |rel: &str| t.fx.p(rel);
        let built = t
            .spec(b, &t.env(&TOOL_PATH), &["claude", "--acp"], Tier::Full)
            .unwrap_or_else(|r| panic!("refused: {r}"));
        let spec = &built.spec;
        for root in [
            "home/.local/bin",
            "home/.local/share/claude/versions",
            "home/.local/share/mise/installs/node/22.1",
            "home/.cargo/bin",
        ] {
            assert!(spec.read.contains(&p(root)), "{root}: {:?}", spec.read);
        }
        for never in [
            "home",
            "home/.local",
            "home/.local/share",
            "home/.local/share/mise",
            "home/.local/share/mise/shims",
            "home/.cargo",
        ] {
            assert!(!spec.read.contains(&p(never)), "{never} is bound");
        }
        assert!(spec.write.iter().all(|w| !w.starts_with(p("home/.local"))));
        assert_eq!(
            spec.hide,
            vec![p("home/.local/share/mise/installs/node/22.1/etc/npmrc")]
        );
        assert!(
            spec.read
                .iter()
                .all(|r| !p("home/.cargo/credentials.toml").starts_with(r))
        );
        assert_eq!(built.program, p("home/.local/bin/claude"));
    })
    .unwrap();
}

/// The reduced tier cannot hide a file inside a root it grants, so a root that holds a credential file is left out
/// rather than shown with it.
#[test]
fn the_reduced_tier_leaves_out_a_root_with_a_credential_file() {
    saman::entry(|b| {
        let t = Tools::new(b);
        let p = |rel: &str| t.fx.p(rel);
        let spec = t
            .spec(b, &t.env(&TOOL_PATH), &["claude"], Tier::Reduced)
            .unwrap_or_else(|r| panic!("refused: {r}"))
            .spec;
        assert!(spec.hide.is_empty(), "{:?}", spec.hide);
        assert!(
            !spec
                .read
                .contains(&p("home/.local/share/mise/installs/node/22.1"))
        );
        assert!(spec.read.contains(&p("home/.local/share/claude/versions")));
        assert!(spec.read.contains(&p("home/.cargo/bin")));
    })
    .unwrap();
}

/// A program the sandbox would not show is refused before anything starts, and the refusal names its path: a mise
/// shim (it runs mise, whose folder of shims is not bound), a program in a cache folder, one not on PATH, and a
/// relative path.  A program on PATH outside the home is the system's; one under a bound root is fine by full path.
#[test]
fn a_program_the_sandbox_does_not_show_is_refused_by_its_path() {
    saman::entry(|b| {
        let t = Tools::new(b);
        let p = |rel: &str| t.fx.p(rel);
        let shims_first = t.env(&[
            "home/.local/share/mise/shims",
            "home/.local/share/mise/installs/node/22.1/bin",
        ]);
        let r = t.spec(b, &shims_first, &["node"], Tier::Full).unwrap_err();
        assert_eq!(r.rule, gleipnir::Rule::Setup, "{r}");
        assert_eq!(r.path, Some(p("home/.local/share/mise/shims/node")), "{r}");
        assert!(r.message.contains("shim"), "{r}");
        let env = t.env(&TOOL_PATH);
        let cache = p("home/.cache/agent/run");
        let r = t
            .spec(b, &env, &[cache.to_str().unwrap()], Tier::Full)
            .unwrap_err();
        assert_eq!(r.path, Some(cache), "{r}");
        let r = t.spec(b, &env, &["no-such-agent"], Tier::Full).unwrap_err();
        assert!(r.message.contains("not found on PATH"), "{r}");
        let r = t.spec(b, &env, &["./claude"], Tier::Full).unwrap_err();
        assert!(r.message.contains("absolute"), "{r}");
        // a link by its full path leads to its install too; a system program is the system's
        let full = p("home/.local/bin/claude");
        let ok = t
            .spec(b, &env, &[full.to_str().unwrap()], Tier::Full)
            .unwrap_or_else(|r| panic!("refused: {r}"));
        assert_eq!(ok.program, full);
        assert_eq!(
            t.spec(b, &env, &["sh"], Tier::Full).unwrap().program,
            system_sh(b)
        );
    })
    .unwrap();
}

/// `sh` as a PATH of `/usr/bin:/bin` finds it, its folder by its true name: `/usr/bin/sh` on a merged `/usr`, `/bin/sh`
/// where `/bin` is its own folder (macOS, older Linux).
fn system_sh(b: &saman::Blocking) -> PathBuf {
    ["/usr/bin", "/bin"]
        .iter()
        .find(|d| eitri::fs::present(b, Path::new(d).join("sh")))
        .and_then(|d| sandbox::true_name(b, Path::new(d)))
        .unwrap()
        .join("sh")
}

/// On macOS the system is what Seatbelt's profile reads (deny-default), not every path outside the home: `/bin/sh`
/// is shown, a program outside those trees and outside every root is refused, by its path.
#[test]
fn a_macos_program_outside_seatbelts_system_reads_is_refused() {
    saman::entry(|b| {
        let t = Tools::new(b);
        let env = t.env(&TOOL_PATH);
        let ctx = context_for(b, &env, None);
        let path = env.vars.get("PATH").unwrap().clone();
        let tool = |program: &str| {
            sandbox::toolchain(
                b,
                &env,
                &ctx,
                &path,
                std::ffi::OsStr::new(program),
                sandbox::Reach {
                    granted: &[],
                    tier: Tier::Full,
                    target: Target::Macos,
                },
            )
        };
        assert_eq!(tool("sh").unwrap().program, system_sh(b));
        let outside = t.fx.p("opt/agent");
        eitri::fs::create_dir_all(b, outside.parent().unwrap()).unwrap();
        eitri::fs::write(b, &outside, "x").unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            eitri::fs::set_permissions(b, &outside, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let r = tool(outside.to_str().unwrap()).unwrap_err();
        assert_eq!(r.rule, gleipnir::Rule::Setup, "{r}");
        assert_eq!(r.path, Some(outside), "{r}");
    })
    .unwrap();
}

/// The launch's sandbox is the one whose check passes (the doctor's check, not bwrap's presence): the full tier, else
/// the reduced tier, else a refusal that says the full tier's reason and fix (a container's bwrap that cannot run).
#[test]
fn the_launch_takes_the_tier_whose_check_passes() {
    use gleipnir::check::Check;
    let ok = || Check {
        ok: true,
        reason: None,
        fix: None,
        ..Check::failed(String::new(), None)
    };
    let container = || {
        Check::failed(
            "inside a container: bubblewrap needs user namespaces the container does not give"
                .into(),
            Some("run it on the host".into()),
        )
    };
    let block = |f: &dyn Fn(Tier) -> Check| {
        saman::Executor::new(1)
            .unwrap()
            .block_on(pick(|t| std::future::ready(f(t))))
    };
    assert_eq!(block(&|_| ok()), Ok(Tier::Full));
    assert_eq!(
        block(&|t| if t == Tier::Full { container() } else { ok() }),
        Ok(Tier::Reduced)
    );
    let refused = block(&|t| {
        if t == Tier::Full {
            container()
        } else {
            Check::failed("Landlock is off".into(), None)
        }
    })
    .unwrap_err();
    assert_eq!(refused.rule, gleipnir::Rule::Setup);
    assert!(
        refused.message.contains("inside a container")
            && refused.message.contains("run it on the host"),
        "{refused}"
    );
}

#[test]
fn the_cdp_secret_is_never_in_argv_or_logs() {
    saman::entry(|b2| {
        let fx = Fx::new(b2);
        let program = fx.p("chrome/chrome");
        eitri::fs::create_dir_all(b2, program.parent().unwrap()).unwrap();
        eitri::fs::write(b2, &program, "#!/bin/sh\n").unwrap();
        let secret = kanna::Secret([0xc3; 32]);
        let hex = secret.hex();
        let shape = SessionShape {
            sockets: vec![],
            browser: Some(crate::BrowserShape {
                program,
                kind: kanna::resolve::Kind::Full,
                web_port: crate::WEB_PORT,
                cdp_port: crate::CDP_PORT,
                local_ports: vec![3000],
                max_message: 1 << 20,
                secret,
            }),
            view: None,
            ..fx.shape(NetCell::ProviderOnly)
        };
        // what a log could show of the launch's inputs: never the secret
        assert!(!format!("{shape:?}").contains(&hex));
        let env = fx.env();
        let ctx = context_for(b2, &env, None);
        let scratch = scratch_dir(b2, &env, "S1").unwrap();
        let built = session_spec(
            b2,
            crate::On {
                b: b2,
                tier: Tier::Full,
                target: Target::LinuxBwrap,
            },
            &env,
            &ctx,
            &fx.plan(".claude"),
            &shape,
            &scratch,
        )
        .unwrap();
        let in_env = built
            .spec
            .env
            .iter()
            .filter(|(_, v)| v.contains(&hex))
            .count();
        assert_eq!(in_env, 2, "the two endpoint names, and nothing else");
        let b = built.spec.browser.as_ref().unwrap();
        assert!(b.host_args.iter().all(|a| !a.contains(&hex)));
        // the prepared launch's argv (bwrap's, the helper's): where this host has a full tier to prepare it on
        let helper = crate::helper_at(&std::env::current_exe().unwrap());
        let Ok(sb) = Sandbox::detect(b2, Tier::Full, helper, None) else {
            let why = "no bubblewrap here: the argv half is the sandbox lane's";
            stig::layer_missing(why);
            annall::err_line(why);
            return;
        };
        // macOS's one backend is Seatbelt, whatever the tier, and the browser is bubblewrap's alone: the launch is
        // refused, and its refusal (a line a log shows) holds no secret either
        if sb.kind() != gleipnir::BackendKind::Bwrap {
            match launch_on(b2, &env, &sb, &fx.plan(".claude"), &shape) {
                Ok(_) => panic!("a browser on a backend other than bubblewrap was launched"),
                Err(refused) => assert!(!refused.to_string().contains(&hex), "{refused}"),
            }
            return;
        }
        let launch = launch_on(b2, &env, &sb, &fx.plan(".claude"), &shape)
            .unwrap_or_else(|r| panic!("refused: {r}"));
        let argv = std::iter::once(launch.spec.program.as_os_str())
            .chain(launch.spec.args.iter().map(|a| a.as_os_str()))
            .map(|a| a.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(argv.iter().all(|a| !a.contains(&hex)), "{argv:?}");
        // the hub keeps its end of the socketpair; the host's end is passed to the sandbox
        assert!(launch.browser.is_some());
        assert!(
            launch
                .spec
                .pass_fds
                .iter()
                .any(|p| p.target == gleipnir::bwrap::BROWSER_FD),
            "{:?}",
            launch.spec.pass_fds
        );
    })
    .unwrap();
}

// Pattern D (pure): a replayed run's sandboxed agent reads the recording and the mock's dir and writes its scratch dir.
#[test]
fn a_replayed_launch_sees_the_recording_and_its_scratch_dir() {
    let shape = SessionShape {
        sid: "a0123456789ab".into(),
        cwd: "/w/t".into(),
        write: vec!["/w/t".into()],
        read: vec!["/w/r".into()],
        net: NetCell::ProviderOnly,
        sockets: vec![],
        browser: None,
        resume: None,
        view: None,
    };
    let dirs = spegill::ReplayDirs {
        read: vec!["/rec/run".into(), "/bin/dir".into()],
        write: vec!["/scratch/replay".into()],
    };
    let s = with_replay_dirs(&shape, Some(&dirs));
    assert_eq!(
        s.read,
        [PathBuf::from("/w/r"), "/rec/run".into(), "/bin/dir".into()]
    );
    assert_eq!(s.write, [PathBuf::from("/w/t"), "/scratch/replay".into()]);
    // not replaying: the shape is the caller's
    let same = with_replay_dirs(&shape, None);
    assert_eq!((same.read, same.write), (shape.read, shape.write));
}

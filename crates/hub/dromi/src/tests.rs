//! The context Ratatoskr gives Gleipnir, the helper and the spawn mapping. Fixtures live under /tmp/glp-XXXXXX and
//! never reach `~`: the `Env` is a fixture's.

use super::*;
use gleipnir::{Bind, Layers, Mode, Net, Rule, Spec, Target, validate};

struct Fx {
    _dir: tempfile::TempDir,
    b: PathBuf,
}

impl Fx {
    /// `home` (with `proj`, `.local/share` through a link `data-link` → `real-data`), `run` (a runtime dir), `t`
    /// (TMPDIR), `src` (DRGNX_DIR), `realbin` with a link `linkbin` to it (on PATH), `agent.sock`, `bin/ratatoskr`.
    fn new(b2: &saman::Blocking) -> Fx {
        let dir = tempfile::Builder::new()
            .prefix("glp-")
            .tempdir_in("/tmp")
            .unwrap();
        let b = eitri::fs::canonicalize(b2, dir.path()).unwrap();
        for d in [
            "home/proj",
            "run",
            "t",
            "src",
            "realbin",
            "real-data",
            "bin",
        ] {
            eitri::fs::create_dir_all(b2, b.join(d)).unwrap();
        }
        eitri::fs::symlink(b2, b.join("realbin"), b.join("linkbin")).unwrap();
        eitri::fs::symlink(b2, b.join("real-data"), b.join("data-link")).unwrap();
        for f in ["agent.sock", "bin/drgnx"] {
            eitri::fs::write(b2, b.join(f), "x").unwrap();
        }
        Fx { _dir: dir, b }
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.b.join(rel)
    }

    fn s(&self, rel: &str) -> String {
        self.p(rel).to_str().unwrap().to_owned()
    }

    fn env(&self) -> Env {
        let path = format!(
            "/usr/bin:relative/bin:{}:{}",
            self.s("linkbin"),
            self.s("nope/bin")
        );
        let bus = format!(
            "unix:path={}/bus%2cx,guid=1;unix:abstract=/tmp/dbus-x;unix:runtime=yes",
            self.s("run")
        );
        Env::new(
            &[
                (stig::HOME_VAR, &self.s("home")),
                (stig::SYSTEM_RUNTIME_VAR, &self.s("run")),
                (stig::Xdg::Data.var(), &self.s("data-link")),
                ("TMPDIR", &self.s("t")),
                ("DRGNX_DIR", &self.s("src")),
                ("SSH_AUTH_SOCK", &self.s("agent.sock")),
                ("DBUS_SESSION_BUS_ADDRESS", &bus),
                ("PATH", &path),
            ],
            1000,
        )
    }
}

/// A session's conversation files of the temporary folder are kept, whole: Claude's transcripts with their subagents
/// and Codex's session files, never a sign-in, never through a link; a program that still writes there is waited for,
/// and a second look changes nothing.
#[test]
fn the_conversation_files_of_the_temporary_folder_are_kept() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let env = fx.env();
        let scratch = crate::scratch_path(&env, "S1");
        let write = |rel: &str, text: &str| {
            let at = scratch.join(rel);
            eitri::fs::create_dir_all(b, at.parent().unwrap()).unwrap();
            eitri::fs::write(b, at, text).unwrap();
        };
        write("claude-project/A.jsonl", "{\"a\":1}\n");
        write("claude-project/A/subagents/agent-1.jsonl", "{\"s\":1}\n");
        write("claude-project/memory/note.md", "memory");
        write("login/sessions/2027/01/01/rollout-x.jsonl", "{\"c\":1}\n");
        write("login/auth.json", "not a conversation");
        eitri::fs::write(b, fx.p("home/other"), "yours").unwrap();
        eitri::fs::symlink(
            b,
            fx.p("home/other"),
            scratch.join("claude-project/L.jsonl"),
        )
        .unwrap();
        let kept = crate::kept_dir(&paths::state_dir(&env).join("hub"), "S1");

        let at_work = format!("bwrap\0--bind\0{}/claude-project\0/x\0", scratch.display());
        assert!(!crate::keep_scratch(b, &env, "S1", &[at_work.into_bytes()]).unwrap());
        assert!(
            !eitri::fs::present(b, &kept),
            "its program writes there still"
        );
        let another = format!("bwrap\0{}0/x\0", scratch.display());
        assert!(crate::keep_scratch(b, &env, "S1", &[another.into_bytes()]).unwrap());

        for (rel, text) in [
            ("claude-project/A.jsonl", "{\"a\":1}\n"),
            ("claude-project/A/subagents/agent-1.jsonl", "{\"s\":1}\n"),
            ("login/sessions/2027/01/01/rollout-x.jsonl", "{\"c\":1}\n"),
        ] {
            assert_eq!(
                eitri::fs::read_to_string(b, kept.join(rel)).unwrap(),
                text,
                "{rel}"
            );
            use std::os::unix::fs::PermissionsExt;
            let mode = eitri::fs::metadata(b, kept.join(rel))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "{rel}");
        }
        for left in [
            "claude-project/L.jsonl",
            "claude-project/memory",
            "login/auth.json",
        ] {
            assert!(!eitri::fs::present(b, kept.join(left)), "{left}");
        }
        eitri::fs::write(b, scratch.join("claude-project/A.jsonl"), "older").unwrap();
        assert!(!crate::keep_scratch(b, &env, "S1", &[]).unwrap());
        assert_eq!(
            eitri::fs::read_to_string(b, kept.join("claude-project/A.jsonl")).unwrap(),
            "{\"a\":1}\n"
        );
        // no files, no folder
        assert!(!crate::keep_scratch(b, &env, "S2", &[]).unwrap());
        let none = crate::kept_dir(&paths::state_dir(&env).join("hub"), "S2");
        assert!(!eitri::fs::present(b, none));
    })
    .unwrap();
}

#[test]
fn context_closes_data_state_config_and_sockets() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let ctx = context_for(b, &fx.env(), Some(&fx.p("bin/drgnx")));
        assert_eq!(ctx.home, fx.p("home"));
        for want in [
            fx.p("real-data/drgnx"), // XDG_DATA_HOME through a link: its true name
            fx.p("home/.config/drgnx"),
            fx.p("home/.local/state/drgnx"),
            fx.p("home/.local/state/drgnx/hub"),
            fx.p("run/drgnx"),
            fx.p("t/drgnx-hub-1000"),
            fx.p("src"),
            fx.p("bin"),
        ] {
            assert!(
                ctx.closed.contains(&want),
                "{want:?} not in {:#?}",
                ctx.closed
            );
        }
        assert!(
            !ctx.closed.contains(&fx.p("data-link/drgnx")),
            "never the link"
        );
        assert_eq!(
            ctx.run_parents,
            vec![fx.p("run/drgnx/s"), fx.p("t/drgnx-hub-1000/s")]
        );
        let mut sockets = vec![fx.p("agent.sock"), fx.p("run/bus,x"), fx.p("run/bus")];
        sockets.sort();
        assert_eq!(ctx.user_sockets, sockets);
        // Absolute entries only, each by its true name (a missing one keeps its own).
        let mut dirs = vec![
            eitri::fs::canonicalize(b, "/usr/bin").unwrap(),
            fx.p("realbin"),
            fx.p("nope/bin"),
        ];
        dirs.sort();
        assert_eq!(ctx.program_dirs, dirs);
        // Written out, not taken from the constant, so a dropped entry is caught (gate review M3); the secret's name too.
        let mut deny = ctx.env_deny.clone();
        deny.sort();
        assert_eq!(
            deny,
            [
                "DRGNX_AGENT",
                "DRGNX_CONFIG_DIR",
                "DRGNX_DATA_DIR",
                "DRGNX_HUB_PARENT_PID",
                "DRGNX_HUB_SERVE_SECRET",
                "DRGNX_HUB_SERVE_SOCKET",
            ]
        );
        // Gleipnir accepts the context, and it refuses what it closes.
        let spec = |write: PathBuf| Spec {
            read: vec![],
            write: vec![write.clone()],
            hide: vec![],
            sockets: vec![],
            binds: vec![],
            home: None,
            run: None,
            env: vec![],
            chdir: write,
            net: Net::Shared,
            tmp: None,
            layers: Layers::for_target(Target::LinuxBwrap),
            extra_tcp_ports: vec![],
            rlimits: None,
            private: None,
            trace: Default::default(),
            browser: None,
        };
        validate(b, spec(fx.p("home/proj")), &ctx, Target::LinuxBwrap)
            .expect("a task folder passes");
        for closed in [fx.p("real-data/drgnx/x"), fx.p("src"), fx.p("run/drgnx/s")] {
            eitri::fs::create_dir_all(b, &closed).unwrap();
            let r = validate(b, spec(closed.clone()), &ctx, Target::LinuxBwrap).unwrap_err();
            assert!(
                matches!(r.rule, Rule::Closed | Rule::ExposesUser | Rule::SessionDir),
                "{closed:?}: {r:?}"
            );
        }
        let r = validate(b, spec(fx.p("realbin")), &ctx, Target::LinuxBwrap).unwrap_err();
        assert_eq!(r.rule, Rule::ProgramDir, "{}", r.message);
    })
    .unwrap();
}

/// The hub counts a chat's git reads by `trusted-folders.toml` (`agents::trust`): the file lives in the state dir, which
/// is closed, so no spec of an agent or a job can write it, nor read it, nor bind its folder.
#[test]
fn an_agent_cannot_write_the_trusted_folders_file() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let ctx = context_for(b, &fx.env(), Some(&fx.p("bin/drgnx")));
        let file = fx.p("home/.local/state/drgnx/trusted-folders.toml");
        eitri::fs::create_dir_all(b, file.parent().unwrap()).unwrap();
        eitri::fs::write(b, &file, "schema = 1\nfolders = []\n").unwrap();
        let spec = |write: PathBuf, chdir: PathBuf| Spec {
            read: vec![],
            write: vec![write],
            hide: vec![],
            sockets: vec![],
            binds: vec![],
            home: None,
            run: None,
            env: vec![],
            chdir,
            net: Net::Shared,
            tmp: None,
            layers: Layers::for_target(Target::LinuxBwrap),
            extra_tcp_ports: vec![],
            rlimits: None,
            private: None,
            trace: Default::default(),
            browser: None,
        };
        for write in [file.clone(), file.parent().unwrap().to_path_buf()] {
            let r = validate(
                b,
                spec(write.clone(), fx.p("home/proj")),
                &ctx,
                Target::LinuxBwrap,
            )
            .unwrap_err();
            assert!(
                matches!(r.rule, Rule::Closed | Rule::ExposesUser),
                "{write:?}: {r:?}"
            );
        }
    })
    .unwrap();
}

/// The history of files has the text that the user had, also of files that a job never gets. It is in the state dir,
/// which is closed: no spec reads it or writes it, by the file or by a folder over it.
#[test]
fn no_spec_reaches_the_history_of_files() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let ctx = context_for(b, &fx.env(), Some(&fx.p("bin/drgnx")));
        let folder = fx.p("home/.local/state/drgnx/text-history");
        let pack = folder.join("files/0000000000000001/000001.pack");
        eitri::fs::create_dir_all(b, pack.parent().unwrap()).unwrap();
        eitri::fs::write(b, &pack, "older text").unwrap();
        let spec = |read: Vec<PathBuf>, write: Vec<PathBuf>| Spec {
            read,
            write,
            hide: vec![],
            sockets: vec![],
            binds: vec![],
            home: None,
            run: None,
            env: vec![],
            chdir: fx.p("home/proj"),
            net: Net::Shared,
            tmp: None,
            layers: Layers::for_target(Target::LinuxBwrap),
            extra_tcp_ports: vec![],
            rlimits: None,
            private: None,
            trace: Default::default(),
            browser: None,
        };
        for path in [pack.clone(), folder.clone(), fx.p("home/.local/state")] {
            for spec in [
                spec(vec![path.clone()], vec![]),
                spec(vec![], vec![path.clone()]),
            ] {
                let r = validate(b, spec, &ctx, Target::LinuxBwrap).unwrap_err();
                assert!(
                    matches!(r.rule, Rule::Closed | Rule::ExposesUser),
                    "{path:?}: {r:?}"
                );
            }
        }
    })
    .unwrap();
}
/// Review M10: what an agent session is given is its session dir (`s/SID`, from `paths::make_session_dir`), which
/// Gleipnir takes as a run source; another directory beside the hub's socket (an older hub's `hub-HASH.d/`, say) is
/// never one, nor can any other source reach it.
#[test]
fn an_agent_session_dir_reaches_nothing_else_beside_the_socket() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let env = fx.env();
        let ctx = context_for(b, &env, Some(&fx.p("bin/drgnx")));
        let socket = paths::socket_path(b, &env);
        let session = paths::make_session_dir(b, &env, &socket, "0123456789ab").unwrap();
        eitri::fs::write(b, session.join(paths::SESSION_HUB_SOCKET), "").unwrap();
        let stem = socket.file_stem().unwrap().to_string_lossy().into_owned();
        let backend_dir = socket.parent().unwrap().join(format!("{stem}.d"));
        let backend = backend_dir.join("backend.sock");
        paths::private_dir(b, &backend_dir).unwrap();
        eitri::fs::write(b, &backend, "").unwrap();
        assert!(!eitri::fs::present(b, session.join("backend.sock")));
        assert!(!backend.starts_with(&session) && !session.starts_with(&backend_dir));
        let spec = |run: Option<Bind>, read: Vec<PathBuf>, sockets: Vec<PathBuf>| Spec {
            read,
            write: vec![fx.p("home/proj")],
            hide: vec![],
            sockets,
            binds: vec![],
            home: None,
            run,
            env: vec![],
            chdir: fx.p("home/proj"),
            net: Net::Shared,
            tmp: None,
            layers: Layers::for_target(Target::LinuxBwrap),
            extra_tcp_ports: vec![],
            rlimits: None,
            private: None,
            trace: Default::default(),
            browser: None,
        };
        let run = |source: &Path| {
            Some(Bind {
                mode: Mode::Ro,
                source: source.to_path_buf(),
                dest: "/run/drgnx".into(),
            })
        };
        // the session dir is a run source, its hub.sock a socket inside it
        validate(
            b,
            spec(
                run(&session),
                vec![],
                vec![session.join(paths::SESSION_HUB_SOCKET)],
            ),
            &ctx,
            Target::LinuxBwrap,
        )
        .expect("a session dir passes");
        // the other dir is no run source, nor readable, nor a socket's place
        for (what, s) in [
            ("run", spec(run(&backend_dir), vec![], vec![])),
            ("read", spec(None, vec![backend_dir.clone()], vec![])),
            ("read socket", spec(None, vec![backend.clone()], vec![])),
            ("socket", spec(run(&session), vec![], vec![backend.clone()])),
            // s/ whole would hold every session's sockets
            (
                "run s/",
                spec(run(session.parent().unwrap()), vec![], vec![]),
            ),
        ] {
            let r = validate(b, s, &ctx, Target::LinuxBwrap).unwrap_err();
            assert!(
                matches!(r.rule, Rule::Closed | Rule::SessionDir | Rule::ExposesUser),
                "{what}: {r:?}"
            );
        }
    })
    .unwrap();
}

/// Review M12: the helper's own dir is closed, so no spec can write over the binary bwrap runs as the helper.
#[test]
fn helper_dir_is_closed() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let ctx = context_for(b, &fx.env(), Some(&fx.p("bin/drgnx")));
        assert!(ctx.closed.contains(&fx.p("bin")));
        let spec = Spec {
            read: vec![],
            write: vec![],
            hide: vec![],
            sockets: vec![],
            binds: vec![Bind {
                mode: Mode::Rw,
                source: fx.p("bin"),
                dest: "/mnt/bin".into(),
            }],
            home: None,
            run: None,
            env: vec![],
            chdir: "/".into(),
            net: Net::Shared,
            tmp: None,
            layers: Layers::for_target(Target::LinuxBwrap),
            extra_tcp_ports: vec![],
            rlimits: None,
            private: None,
            trace: Default::default(),
            browser: None,
        };
        let r = validate(b, spec, &ctx, Target::LinuxBwrap).unwrap_err();
        assert_eq!(r.rule, Rule::ExposesUser, "{}", r.message);
        // The process's own binary, through the real lookup.
        let own = stofn::exe::resolve_exe(b).unwrap();
        let dir = eitri::fs::canonicalize(b, own.parent().unwrap()).unwrap();
        assert!(context(b, &fx.env()).closed.contains(&dir));
        let h = helper(b).unwrap();
        assert_eq!(h.source, own);
        assert_eq!(h.inner_args, ["sandbox-inner"]);
        assert_eq!(h.relay_args, ["relay"]);
    })
    .unwrap();
}

#[test]
fn true_names_resolve_links_and_keep_missing_tails() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        assert_eq!(true_name(b, &fx.p("linkbin")), Some(fx.p("realbin")));
        assert_eq!(
            true_name(b, &fx.p("linkbin/a/../b")),
            Some(fx.p("realbin/b"))
        );
        assert_eq!(
            true_name(b, Path::new(&format!("{}//./t/", fx.s("home")))),
            Some(fx.p("home/t"))
        );
        assert_eq!(true_name(b, Path::new("relative")), None);
        eitri::fs::symlink(b, fx.p("gone"), fx.p("dangling")).unwrap();
        assert_eq!(true_name(b, &fx.p("dangling")), None);
        assert_eq!(unescape("a%2cb%zz%2"), b"a,b%zz%2");
    })
    .unwrap();
}

#[test]
fn to_draugr_maps_every_field() {
    let (r, w) = std::io::pipe().unwrap();
    let inv = Invocation {
        program: "/p".into(),
        args: vec!["a".into()],
        env: vec![("K".into(), "V".into())],
        cwd: Some("/c".into()),
        fds: vec![(w.into(), 4), (r.into(), 3)],
        new_session: true,
    };
    let s = to_draugr(inv);
    assert_eq!(s.program, PathBuf::from("/p"));
    assert_eq!(s.args, ["a"]);
    assert_eq!(s.env, [(OsString::from("K"), OsString::from("V"))]);
    assert_eq!(s.cwd, Some(PathBuf::from("/c")));
    assert!(s.stdin_null && s.new_session);
    let targets: Vec<i32> = s.pass_fds.iter().map(|p| p.target).collect();
    assert_eq!(targets, [4, 3]);
}

/// A browser shape for the fixture's stand-in program (outside `/usr` and `/opt`), local ports 3000 and 5173.
fn browser(b: &saman::Blocking, fx: &Fx) -> BrowserShape {
    let program = fx.p("chrome/headless_shell");
    eitri::fs::create_dir_all(b, program.parent().unwrap()).unwrap();
    eitri::fs::write(b, &program, "#!/bin/sh\n").unwrap();
    let found = kanna::resolve::Found {
        path: program,
        kind: kanna::resolve::Kind::HeadlessShell,
        version: None,
        source: kanna::resolve::Source::Setting,
    };
    browser_for(
        norn::matrix::Verdict::Allow,
        Some(gleipnir::BackendKind::Bwrap),
        9,
        Ok(found),
        vec![3000, 5173],
        1 << 20,
        kanna::Secret([0x5a; 32]),
    )
    .unwrap()
    .unwrap()
}

fn browser_plan(env: Vec<(String, String)>) -> las::LaunchPlan {
    las::LaunchPlan {
        argv: vec!["/bin/sh".into()],
        env,
        session_meta: None,
        protected_ro: vec![],
        login_dir: None,
        enforced: las::Enforced::Yes,
        gateway: false,
        trace: None,
        ro_files: Vec::new(),
        gateway_url_env: Vec::new(),
        secrets_bus: false,
        starts_apart: false,
        own_home: None,
    }
}

// [D] pure: the lock's files (`LaunchPlan::ro_files`). One in the session's own folder, which the agent reads and never
// writes on every target, is written there; one elsewhere (Codex's `/etc/codex`) is bound read-only at its path from a
// copy in the session's scratch on the full tier, and the launch is refused on any other.
#[test]
fn lock_files_are_written_bound_or_refused() {
    saman::entry(|b2| {
        let fx = Fx::new(b2);
        eitri::fs::create_dir_all(b2, fx.p("wt")).unwrap();
        let env = fx.env();
        let ctx = context_for(b2, &env, None);
        let run = paths::session_dir(&env, &paths::socket_path(b2, &env), "S2").unwrap();
        let shape = SessionShape {
            sid: "S2".into(),
            cwd: fx.p("wt"),
            write: vec![fx.p("wt")],
            read: vec![],
            net: crate::NetCell::ProviderOnly,
            sockets: vec![],
            browser: None,
            resume: None,
            view: None,
        };
        let mut plan = browser_plan(vec![]);
        let etc = PathBuf::from("/etc/codex/requirements.toml");
        plan.ro_files = vec![
            (run.join("lock/policy.toml"), b"a = 1\n".to_vec()),
            (etc.clone(), b"b = 2\n".to_vec()),
        ];
        let scratch = crate::scratch_dir(b2, &env, "S2").unwrap();
        let built = session_spec(
            b2,
            crate::On {
                b: b2,
                tier: Tier::Full,
                target: Target::LinuxBwrap,
            },
            &env,
            &ctx,
            &plan,
            &shape,
            &scratch,
        )
        .unwrap_or_else(|r| panic!("refused: {r}"));
        assert_eq!(
            eitri::fs::read_to_string(b2, run.join("lock/policy.toml")).unwrap(),
            "a = 1\n"
        );
        let bind = built
            .spec
            .binds
            .iter()
            .find(|b| b.dest == etc)
            .expect("bound at its path");
        assert_eq!(bind.mode, Mode::Ro);
        assert!(bind.source.starts_with(&scratch), "{bind:?}");
        assert_eq!(
            eitri::fs::read_to_string(b2, &bind.source).unwrap(),
            "b = 2\n"
        );
        let refused = session_spec(
            b2,
            crate::On {
                b: b2,
                tier: Tier::Reduced,
                target: Target::LinuxReduced,
            },
            &env,
            &ctx,
            &plan,
            &shape,
            &scratch,
        )
        .unwrap_err();
        assert!(
            refused.message.contains("/etc/codex/requirements.toml"),
            "{refused}"
        );
    })
    .unwrap();
}

// [D] pure: Claude's adapter starts in an empty folder of the session that it reads and does not write, never in the
// project, whose settings would change what `claude auth status` says there.
#[test]
fn a_claude_session_starts_apart_from_its_project() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        eitri::fs::create_dir_all(b, fx.p("wt")).unwrap();
        let env = fx.env();
        let ctx = context_for(b, &env, None);
        let shape = SessionShape {
            sid: "S4".into(),
            cwd: fx.p("wt"),
            write: vec![fx.p("wt")],
            read: vec![],
            net: crate::NetCell::ProviderOnly,
            sockets: vec![],
            browser: None,
            resume: None,
            view: None,
        };
        let scratch = crate::scratch_dir(b, &env, "S4").unwrap();
        let claude = hattr::profiles::AgentProfile {
            name: "claude".into(),
            command: vec!["/bin/sh".into()],
            env: vec![],
            mode: None,
            ai: None,
            model: None,
            tracker_tools: None,
            doc: None,
            provider: Some(hattr::profiles::Provider::Claude),
            job_safe: false,
            extension: None,
            acp_v2: None,
            login: None,
        };
        let mut plan = las::plan(
            &claude,
            runstav::methods::matrix::Role::Chat,
            &norn::matrix::Effective::default(),
        );
        plan.login_dir = None;
        let (tier, target) = (Tier::Full, Target::LinuxBwrap);
        let spec = session_spec(
            b,
            crate::On { b, tier, target },
            &env,
            &ctx,
            &plan,
            &shape,
            &scratch,
        )
        .unwrap_or_else(|r| panic!("refused: {r}"))
        .spec;
        let start = scratch.join("start");
        assert_eq!(spec.chdir, start);
        assert!(spec.read.contains(&start) && !spec.write.contains(&start));
        assert!(eitri::fs::read_dir(b, &start).unwrap().next().is_none());
    })
    .unwrap();
}

/// With a view, a chat's sandbox gets the view at the path of the project, and the project's `.git` folder, and reads
/// the project by no other way.
#[test]
fn the_spec_of_a_project_chat_does_not_read_the_project_itself() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        for dir in ["wt/.git", "view"] {
            eitri::fs::create_dir_all(b, fx.p(dir)).unwrap();
        }
        let env = fx.env();
        let ctx = context_for(b, &env, None);
        let shape = SessionShape {
            sid: "S4".into(),
            cwd: fx.p("wt"),
            write: vec![],
            read: vec![fx.p("wt")],
            net: crate::NetCell::ProviderOnly,
            sockets: vec![],
            browser: None,
            resume: None,
            view: Some(fx.p("view")),
        };
        let scratch = crate::scratch_dir(b, &env, "S4").unwrap();
        let plan = las::LaunchPlan {
            argv: vec!["/bin/sh".into()],
            env: vec![],
            session_meta: None,
            protected_ro: vec![],
            login_dir: None,
            enforced: las::Enforced::Yes,
            gateway: false,
            trace: None,
            ro_files: Vec::new(),
            gateway_url_env: Vec::new(),
            secrets_bus: false,
            starts_apart: false,
            own_home: None,
        };
        let (tier, target) = (Tier::Full, Target::LinuxBwrap);
        let on = crate::On { b, tier, target };
        let spec = session_spec(b, on, &env, &ctx, &plan, &shape, &scratch)
            .unwrap_or_else(|r| panic!("refused: {r}"))
            .spec;
        assert!(!spec.read.contains(&fx.p("wt")), "{:?}", spec.read);
        assert!(!spec.write.contains(&fx.p("wt")), "{:?}", spec.write);
        let on_project: Vec<_> = spec
            .binds
            .iter()
            .filter(|bind| bind.dest.starts_with(fx.p("wt")))
            .map(|bind| (bind.source.clone(), bind.dest.clone()))
            .collect();
        assert_eq!(
            on_project,
            [
                (fx.p("view"), fx.p("wt")),
                (fx.p("wt/.git"), fx.p("wt/.git"))
            ]
        );
    })
    .unwrap();
}

// [D] pure: the spec of an Antigravity CLI session, in both tiers, never names the user's session bus: with a key it
// names no bus, and without one the only bus is the guard of its keyring entry, in the session's folder.
#[test]
fn an_antigravity_session_never_gets_the_users_session_bus() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        eitri::fs::create_dir_all(b, fx.p("wt")).unwrap();
        let env = fx.env();
        let ctx = context_for(b, &env, None);
        let run = paths::session_dir(&env, &paths::socket_path(b, &env), "S3").unwrap();
        let shape = SessionShape {
            sid: "S3".into(),
            cwd: fx.p("wt"),
            write: vec![fx.p("wt")],
            read: vec![],
            net: crate::NetCell::ProviderOnly,
            sockets: vec![],
            browser: None,
            resume: None,
            view: None,
        };
        let scratch = crate::scratch_dir(b, &env, "S3").unwrap();
        let agy = hattr::profiles::AgentProfile {
            name: "antigravity".into(),
            command: vec!["/bin/sh".into()],
            env: vec!["GEMINI_API_KEY=k".into()],
            mode: None,
            ai: None,
            model: None,
            tracker_tools: None,
            doc: None,
            provider: Some(hattr::profiles::Provider::Agy),
            job_safe: false,
            extension: None,
            acp_v2: None,
            login: None,
        };
        let mut plan = las::plan(
            &agy,
            runstav::methods::matrix::Role::Chat,
            &norn::matrix::Effective::default(),
        );
        plan.login_dir = None;
        let keyless = las::plan(
            &hattr::profiles::AgentProfile {
                env: vec![],
                ..agy.clone()
            },
            runstav::methods::matrix::Role::Chat,
            &norn::matrix::Effective::default(),
        );
        for (tier, target) in [
            (Tier::Full, Target::LinuxBwrap),
            (Tier::Reduced, Target::LinuxReduced),
        ] {
            let guarded = session_spec(
                b,
                crate::On { b, tier, target },
                &env,
                &ctx,
                &las::LaunchPlan {
                    login_dir: None,
                    ..keyless.clone()
                },
                &shape,
                &scratch,
            )
            .unwrap_or_else(|r| panic!("refused: {r}"))
            .spec;
            let bus = run.join("secrets.sock");
            let named: Vec<&str> = guarded
                .env
                .iter()
                .filter(|(k, _)| k == "DBUS_SESSION_BUS_ADDRESS")
                .map(|(_, v)| v.as_str())
                .collect();
            assert_eq!(
                named,
                [format!("unix:path={}", bus.display())],
                "{target:?}"
            );
            assert!(guarded.sockets.contains(&bus), "{:?}", guarded.sockets);
            assert!(!guarded.sockets.contains(&fx.p("run/bus")));
            let spec = session_spec(
                b,
                crate::On { b, tier, target },
                &env,
                &ctx,
                &plan,
                &shape,
                &scratch,
            )
            .unwrap_or_else(|r| panic!("refused: {r}"))
            .spec;
            assert!(
                !spec
                    .env
                    .iter()
                    .any(|(k, _)| k == "DBUS_SESSION_BUS_ADDRESS"),
                "{target:?}: {:?}",
                spec.env
            );
            let buses = [run.join("secrets.sock"), fx.p("run/bus")];
            assert!(
                !spec.sockets.iter().any(|s| buses.contains(s)),
                "{target:?}: {:?}",
                spec.sockets
            );
        }
    })
    .unwrap();
}

// [D] pure: a keyed job's key socket (`exec::keys`, in the session's folder) is a socket the program may connect to, by
// its path alone; on macOS Seatbelt allows connecting to that path (`path-literal`), never to the folder it is in, and
// `drgnx-key` is read as the file it is
#[test]
fn a_keyed_jobs_key_socket_is_allowed_by_its_path_alone() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        eitri::fs::create_dir_all(b, fx.p("wt")).unwrap();
        let bin = fx.p("hub/drgnx-key");
        eitri::fs::create_dir_all(b, bin.parent().unwrap()).unwrap();
        eitri::fs::write(b, &bin, "x").unwrap();
        let env = fx.env();
        let ctx = context_for(b, &env, None);
        let run = paths::session_dir(&env, &paths::socket_path(b, &env), "S4").unwrap();
        let key = run.join("k-x1.sock");
        let shape = SessionShape {
            sid: "S4".into(),
            cwd: fx.p("wt"),
            write: vec![fx.p("wt")],
            read: vec![bin.clone()],
            net: crate::NetCell::ProviderOnly,
            sockets: vec![key.clone()],
            browser: None,
            resume: None,
            view: None,
        };
        let plan = browser_plan(vec![]);
        let scratch = crate::scratch_dir(b, &env, "S4").unwrap();
        for target in [Target::LinuxBwrap, Target::Macos] {
            let built = session_spec(
                b,
                crate::On {
                    b,
                    tier: Tier::Full,
                    target,
                },
                &env,
                &ctx,
                &plan,
                &shape,
                &scratch,
            )
            .unwrap_or_else(|r| panic!("{target:?} refused: {r}"));
            assert!(
                built.spec.sockets.contains(&key),
                "{:?}",
                built.spec.sockets
            );
            assert!(built.spec.read.contains(&bin), "{:?}", built.spec.read);
            if target == Target::Macos {
                let valid = validate(b, built.spec, &ctx, target)
                    .unwrap_or_else(|r| panic!("refused: {r}"));
                let profile =
                    gleipnir::sbpl::profile(&valid, &gleipnir::sbpl::MacContext::default())
                        .unwrap();
                let q = |p: &std::path::Path| gleipnir::sbpl::quote(p.to_str().unwrap()).unwrap();
                let allow = format!(
                    "(allow network-outbound (remote unix-socket (path-literal {})))",
                    q(&key)
                );
                assert!(profile.contains(&allow), "{allow} in {profile}");
                let folder = format!("(remote unix-socket (subpath {})))", q(&run));
                assert!(!profile.contains(&folder), "{folder} in {profile}");
            }
        }
    })
    .unwrap();
}

// Kimi Code's, DeepSeek Harness's and a gateway Codex's hub-owned homes (`<state>/agents/kimi-code`, `…/dsh`,
// `…/codex`) lie in the closed state dir and are the sessions' own: exactly those three are open, a sibling stays
// closed, and the lock's `config.toml` in the home is only the read-only copy bound over an empty file
// (P3-LOCK-ROWS-FULL-TIER-1).
#[test]
fn an_agent_of_drgnx_cannot_read_a_transcript_file() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        eitri::fs::create_dir_all(b, fx.p("wt")).unwrap();
        let ctx = context_for(b, &fx.env(), None);
        let file = fx.p("home/.local/state/drgnx/hub/transcripts/s1.jsonl");
        assert!(
            ctx.closed.iter().any(|c| file.starts_with(c)),
            "{:?}",
            ctx.closed
        );
        assert!(
            !ctx.open_inside_closed.iter().any(|o| file.starts_with(o)),
            "{:?}",
            ctx.open_inside_closed
        );
    })
    .unwrap();
}

#[test]
fn the_hub_owned_cli_homes_are_open_inside_the_closed_state_dir_and_nothing_beside_them() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        eitri::fs::create_dir_all(b, fx.p("wt")).unwrap();
        let env = fx.env();
        let ctx = context_for(b, &env, None);
        let agents = fx.p("home/.local/state/drgnx/agents");
        for home in ["kimi-code", "dsh", "codex"] {
            assert!(
                ctx.open_inside_closed.contains(&agents.join(home)),
                "{home}: {:?}",
                ctx.open_inside_closed
            );
        }
        assert!(
            !ctx.open_inside_closed.contains(&agents),
            "never the folder above"
        );
        assert!(
            !ctx.open_inside_closed.contains(&agents.join("other")),
            "{:?}",
            ctx.open_inside_closed
        );
        let spec = |read: PathBuf| Spec {
            read: vec![read],
            write: vec![fx.p("wt")],
            hide: vec![],
            sockets: vec![],
            binds: vec![],
            home: None,
            run: None,
            env: vec![],
            chdir: fx.p("wt"),
            net: Net::Shared,
            tmp: None,
            layers: Layers::for_target(Target::LinuxBwrap),
            extra_tcp_ports: vec![],
            rlimits: None,
            private: None,
            trace: Default::default(),
            browser: None,
        };
        // strictly inside an open entry, never the entry itself
        for ok in ["kimi-code/sessions", "dsh/profiles"] {
            let p = agents.join(ok);
            eitri::fs::create_dir_all(b, &p).unwrap();
            validate(b, spec(p.clone()), &ctx, Target::LinuxBwrap)
                .unwrap_or_else(|r| panic!("{ok} refused: {r}"));
        }
        let other = agents.join("other");
        eitri::fs::create_dir_all(b, &other).unwrap();
        let r = validate(b, spec(other), &ctx, Target::LinuxBwrap).unwrap_err();
        assert_eq!(r.rule, Rule::Closed, "{}", r.message);
    })
    .unwrap();
}

#[test]
fn the_locks_config_toml_in_a_hub_home_stays_read_only_inside_the_session() {
    saman::entry(|b2| {
        let fx = Fx::new(b2);
        eitri::fs::create_dir_all(b2, fx.p("wt")).unwrap();
        let env = fx.env();
        let ctx = context_for(b2, &env, None);
        let home = fx.p("home/.local/state/drgnx/agents/kimi-code");
        let config = home.join("config.toml");
        let mut plan = browser_plan(vec![]);
        plan.login_dir = Some(home.clone());
        plan.ro_files = vec![(config.clone(), b"default_yolo = false\n".to_vec())];
        plan.make_home(b2).unwrap();
        let shape = SessionShape {
            sid: "S5".into(),
            cwd: fx.p("wt"),
            write: vec![fx.p("wt")],
            read: vec![],
            net: crate::NetCell::ProviderOnly,
            sockets: vec![],
            browser: None,
            resume: None,
            view: None,
        };
        let scratch = crate::scratch_dir(b2, &env, "S5").unwrap();
        let built = session_spec(
            b2,
            crate::On {
                b: b2,
                tier: Tier::Full,
                target: Target::LinuxBwrap,
            },
            &env,
            &ctx,
            &plan,
            &shape,
            &scratch,
        )
        .unwrap_or_else(|r| panic!("refused: {r}"));
        let bind = built
            .spec
            .binds
            .iter()
            .find(|b| b.dest == config)
            .expect("bound at its path");
        assert_eq!(bind.mode, Mode::Ro);
        assert_eq!(
            eitri::fs::read_to_string(b2, &bind.source).unwrap(),
            "default_yolo = false\n"
        );
        // no write grant covers it, and the home's own state folders are read-write binds at their place (Doc B §2: the
        // home's root is the session's own, so a grant there would be hidden)
        assert!(
            built.spec.write.iter().all(|w| !config.starts_with(w)),
            "{:?}",
            built.spec.write
        );
        assert_eq!(
            built.spec.binds.iter().filter(|b| b.dest == config).count(),
            1,
            "one bind per path: {:?}",
            built.spec.binds
        );
        assert!(
            built
                .spec
                .binds
                .iter()
                .any(|b| b.dest == home.join("sessions") && b.mode == Mode::Rw),
            "{:?}",
            built.spec.binds
        );
        // the spec as built validates (it was refused as "inside a closed directory")
        validate(b2, built.spec, &ctx, Target::LinuxBwrap)
            .unwrap_or_else(|r| panic!("refused: {r}"));
    })
    .unwrap();
}

#[test]
fn browser_spec_shape() {
    saman::entry(|b2| {
        let fx = Fx::new(b2);
        eitri::fs::create_dir_all(b2, fx.p("wt")).unwrap();
        let env = fx.env();
        let ctx = context_for(b2, &env, None);
        let b = browser(b2, &fx);
        let secret = b.secret.hex();
        // the shape never shows its secret
        assert!(!format!("{b:?}").contains(&secret));
        let shape = SessionShape {
            sid: "S1".into(),
            cwd: fx.p("wt"),
            write: vec![fx.p("wt")],
            read: vec![],
            net: crate::NetCell::ProviderOnly,
            sockets: vec![],
            browser: Some(b),
            resume: None,
            view: None,
        };
        // an editor's endpoint and a display are dropped
        let plan = browser_plan(vec![
            ("DRGNX_BROWSER_CDP".into(), "ws://elsewhere".into()),
            ("WAYLAND_DISPLAY".into(), "wayland-0".into()),
            ("DISPLAY".into(), ":0".into()),
            ("SOCK".into(), "/run/user/1000/x".into()),
            ("KEPT".into(), "1".into()),
        ]);
        let scratch = crate::scratch_dir(b2, &env, "S1").unwrap();
        let built = session_spec(
            b2,
            crate::On {
                b: b2,
                tier: Tier::Full,
                target: Target::LinuxBwrap,
            },
            &env,
            &ctx,
            &plan,
            &shape,
            &scratch,
        )
        .unwrap();
        let spec = validate(b2, built.spec, &ctx, Target::LinuxBwrap)
            .unwrap_or_else(|r| panic!("refused: {r}"))
            .spec()
            .clone();
        let run = paths::session_dir(&env, &paths::socket_path(b2, &env), "S1").unwrap();
        let Net::Isolated { relay, .. } = &spec.net else {
            panic!("{:?}", spec.net)
        };
        let relays: Vec<(u16, PathBuf)> =
            relay.iter().map(|r| (r.port, r.socket.clone())).collect();
        assert_eq!(
            relays,
            [
                (3128, run.join("proxy.sock")),
                (9222, run.join("cdp.sock")),
                (3130, run.join("web.sock"))
            ]
        );
        assert_eq!(spec.extra_tcp_ports, [3000, 5173]);
        assert!(spec.read.contains(&fx.p("chrome")), "{:?}", spec.read);
        let url = format!("ws://127.0.0.1:9222/devtools/browser/{secret}");
        let get = |k: &str| {
            spec.env
                .iter()
                .filter(|(n, _)| n == k)
                .map(|(_, v)| v.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            get("PLAYWRIGHT_MCP_CDP_ENDPOINT"),
            std::slice::from_ref(&url)
        );
        assert_eq!(get("DRGNX_BROWSER_CDP"), [url]);
        assert_eq!(get("KEPT"), ["1"]);
        for gone in [
            "WAYLAND_DISPLAY",
            "DISPLAY",
            stig::SYSTEM_RUNTIME_VAR,
            "SOCK",
        ] {
            assert!(get(gone).is_empty(), "{gone} is in {:?}", spec.env);
        }
        assert!(spec.env.iter().all(|(_, v)| !v.contains("/run/user")));
        let sb = spec.browser.as_ref().expect("Spec.browser");
        assert_eq!(sb.program, fx.p("chrome/headless_shell"));
        assert_eq!(sb.own_dir, PathBuf::from(gleipnir::BROWSER_DIR_FULL));
        assert_eq!(sb.web_port, 3130);
        assert_eq!(sb.local_ports, [3000, 5173]);
        assert!(sb.extra_read.contains(&fx.p("chrome")));
        assert_eq!(
            sb.host_args,
            ["--headless-shell", "--max-message", "1048576"]
        );
        // the secret is in the environment only
        assert!(sb.host_args.iter().all(|a| !a.contains(&secret)));
        assert!(!format!("{:?}", spec.read).contains(&secret));
        // and the data dir's browsers are open for a download's program
        assert!(
            ctx.open_inside_closed
                .contains(&true_name(b2, &paths::data_dir(&env).join("browsers")).unwrap()),
            "{:?}",
            ctx.open_inside_closed
        );
    })
    .unwrap();
}

#[test]
fn no_browser_without_abi9_or_bwrap_or_program() {
    use kanna::resolve::{Found, Kind, NotFound, Source};
    use norn::matrix::Verdict;
    let found = || {
        Ok(Found {
            path: "/usr/bin/chromium".into(),
            kind: Kind::Full,
            version: None,
            source: Source::System,
        })
    };
    let secret = || kanna::Secret([1; 32]);
    let ask =
        |cell, backend, abi, found| browser_for(cell, backend, abi, found, vec![], 64, secret());
    // Never: no browser and no reason to say
    assert_eq!(
        ask(Verdict::Never, None, 0, found()).map(|s| s.is_none()),
        Ok(true)
    );
    // Allow and Ask: one, on the full tier with ABI 9 and a program
    for cell in [Verdict::Allow, Verdict::Ask] {
        let s = ask(cell, Some(gleipnir::BackendKind::Bwrap), 9, found())
            .unwrap()
            .unwrap();
        assert_eq!((s.web_port, s.cdp_port, s.kind), (3130, 9222, Kind::Full));
    }
    let why = |backend, abi, found| ask(Verdict::Allow, backend, abi, found).unwrap_err();
    let tier = why(Some(gleipnir::BackendKind::Reduced), 10, found());
    assert_eq!(tier.kind, "tier");
    assert!(tier.fix.contains("bubblewrap"), "{tier:?}");
    assert_eq!(why(None, 10, found()).kind, "tier");
    let old = why(Some(gleipnir::BackendKind::Bwrap), 8, found());
    assert_eq!(old.kind, "landlock");
    assert!(old.why.contains('8') && old.why.contains('9'), "{old:?}");
    let none = why(
        Some(gleipnir::BackendKind::Bwrap),
        9,
        Err(NotFound {
            fix: "run drgnx browser install".into(),
        }),
    );
    assert_eq!(none.kind, "program");
    assert_eq!(none.fix, "run drgnx browser install");
}

/// [D]a one-shot run in a session's tree (a commit) removes the placeholders it made to pin the absent protected
/// files, and only those: the session's own stubs, made at its launch, stay listed and in place for its sandbox.
#[test]
fn a_one_shot_run_removes_only_the_stubs_it_made() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let (scratch, wt) = (fx.p("scratch"), fx.p("wt"));
        eitri::fs::create_dir_all(b, &scratch).unwrap();
        eitri::fs::create_dir_all(b, &wt).unwrap();
        // the session's launch pinned `.envrc`
        eitri::fs::write(b, wt.join(".envrc"), "").unwrap();
        eitri::fs::write(
            b,
            stubs_file(&scratch),
            format!("{}\n", wt.join(".envrc").display()),
        )
        .unwrap();
        let mark = stubs_mark(b, &scratch);
        // the one-shot run pinned `mise.toml` and `.claude`
        let (_, made) = pin_protected(
            b,
            &wt,
            &[
                PathBuf::from(".envrc"),
                PathBuf::from("mise.toml"),
                PathBuf::from(".claude"),
            ],
        )
        .unwrap();
        assert_eq!(made, [wt.join("mise.toml"), wt.join(".claude")]);
        let mut list = eitri::fs::read_to_string(b, stubs_file(&scratch)).unwrap();
        for p in &made {
            list.push_str(&format!("{}\n", p.display()));
        }
        eitri::fs::write(b, stubs_file(&scratch), list).unwrap();
        remove_stubs_since(b, &scratch, &wt, mark);
        assert!(
            !eitri::fs::present(b, wt.join("mise.toml"))
                && !eitri::fs::present(b, wt.join(".claude"))
        );
        assert!(
            eitri::fs::is_file(b, wt.join(".envrc")),
            "the session's own stub stays"
        );
        assert_eq!(
            eitri::fs::read_to_string(b, stubs_file(&scratch)).unwrap(),
            format!("{}\n", wt.join(".envrc").display())
        );
        // the session's end removes its own as before
        remove_stubs(b, &scratch, &wt);
        assert!(!eitri::fs::present(b, wt.join(".envrc")));
    })
    .unwrap();
}

/// A job's sandbox notes the protected paths missing before its launch, and its end removes the stubs the launch
/// made for them: the tree is as the job found it, so its key is too.  A file that was there stays, and so does a
/// noted one written meanwhile.
#[test]
fn a_job_removes_the_stubs_its_launch_made() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let wt = fx.p("wt");
        eitri::fs::create_dir_all(b, &wt).unwrap();
        eitri::fs::write(b, wt.join(".envrc"), "export A=1\n").unwrap();
        let protected: Vec<PathBuf> = [".envrc", "mise.toml", ".claude", ".codex"]
            .iter()
            .map(|p| wt.join(p))
            .collect();
        let list = fx.p("stubs");
        note_missing(b, &list, &wt, &protected).unwrap();
        let (_, made) = pin_protected(b, &wt, &protected).unwrap();
        assert_eq!(
            made,
            [wt.join("mise.toml"), wt.join(".claude"), wt.join(".codex")]
        );
        eitri::fs::write(b, wt.join(".codex").join("x"), "").unwrap();
        remove_made(b, &list);
        assert!(
            !eitri::fs::present(b, wt.join("mise.toml"))
                && !eitri::fs::present(b, wt.join(".claude"))
        );
        assert!(
            eitri::fs::present(b, wt.join(".codex").join("x")),
            "a folder written meanwhile stays"
        );
        assert_eq!(
            eitri::fs::read_to_string(b, wt.join(".envrc")).unwrap(),
            "export A=1\n"
        );
        assert!(!eitri::fs::present(b, &list));
        // nothing missing: no list
        note_missing(b, &list, &wt, &protected[..1]).unwrap();
        assert!(!eitri::fs::present(b, &list));
    })
    .unwrap();
}

// GL-T12-4: `run_probe` reads the helper's status line without holding the runtime's thread. On a runtime of one
// thread, a task that wakes only when the child signals (after the read has begun) writes the line the read waits
// for. With the read on the thread itself the task never runs and the read times out.
#[test]
fn run_probe_reads_the_status_without_holding_the_runtime_thread() {
    saman::block_on_current(async move {
        use std::io::Write;
        use std::os::fd::OwnedFd;
        let (status_r, mut status_w) = std::io::pipe().unwrap();
        let (go_r, go_w) = std::io::pipe().unwrap();
        let prepared = gleipnir::backend::Prepared {
            invocation: gleipnir::backend::Invocation {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), "sleep 0.3; echo go >&5; exec sleep 30".into()],
                env: vec![("PATH".into(), "/usr/bin:/bin".into())],
                cwd: None,
                fds: vec![(OwnedFd::from(go_w), 5)],
                new_session: false,
            },
            status: Some(OwnedFd::from(status_r)),
            layers: None,
            browser: false,
        };
        let task = crate::clock::spawn_untracked(module_path!(), async move {
            let go = tokio::net::unix::pipe::Receiver::from_file(std::fs::File::from(
                OwnedFd::from(go_r),
            ))
            .unwrap();
            go.readable().await.unwrap();
            status_w
                .write_all(b"{\"ok\":false,\"error\":\"from the task\"}\n")
                .unwrap();
            status_w
        });
        let ran = run_probe(prepared, Duration::from_millis(2500)).await;
        let _w = task.await.unwrap();
        let why = ran.layers.expect_err("the line says ok false").message;
        assert!(why.contains("from the task"), "{why}");
    })
}

// GL-T15-4: a refused start's `exit` in the result file is the helper's setup failure, whichever of the helper and
// the group's kill came first (it was 125 or 143 by race).
#[cfg(feature = "test-hooks")]
#[test]
fn a_refused_starts_exit_is_always_the_setup_failure() {
    use super::run::refused_start_exit;
    assert_eq!(
        refused_start_exit(Some(143)),
        Some(gleipnir::inner::EXIT_SETUP)
    );
    assert_eq!(
        refused_start_exit(Some(125)),
        Some(gleipnir::inner::EXIT_SETUP)
    );
    assert_eq!(
        refused_start_exit(Some(0)),
        Some(gleipnir::inner::EXIT_SETUP)
    );
    assert_eq!(refused_start_exit(None), None);
}

// ---- a resumed past session's one file (`agents::past`)

/// A Claude login dir under the fixture's home with past session `A` of project `proj` (a sibling `B`, A's subagent
/// file, another project's session), the shape of a chat in `proj`, and its scratch: (dir, project, shape, scratch).
fn past_fixture(
    b: &saman::Blocking,
    fx: &Fx,
    sid: &str,
) -> (PathBuf, PathBuf, SessionShape, PathBuf) {
    let dir = fx.p("home/.claude");
    let project = las::claude_project(&dir, &fx.p("home/proj")).unwrap();
    eitri::fs::create_dir_all(b, project.join("A/subagents")).unwrap();
    eitri::fs::write(b, project.join("A.jsonl"), "{\"a\":1}\n").unwrap();
    eitri::fs::write(b, project.join("B.jsonl"), "{\"b\":1}\n").unwrap();
    eitri::fs::write(b, project.join("A/subagents/agent-1.jsonl"), "{\"s\":1}\n").unwrap();
    eitri::fs::create_dir_all(b, dir.join("projects/-other")).unwrap();
    eitri::fs::write(b, dir.join("projects/-other/C.jsonl"), "{\"c\":1}\n").unwrap();
    let shape = SessionShape {
        sid: sid.into(),
        cwd: fx.p("home/proj"),
        write: vec![fx.p("t")],
        read: vec![],
        net: crate::NetCell::ProviderOnly,
        sockets: vec![],
        browser: None,
        resume: None,
        view: None,
    };
    let scratch = fx.p(&format!("t/{sid}"));
    eitri::fs::create_dir_all(b, &scratch).unwrap();
    (dir, project, shape, scratch)
}

fn grant_past(
    shape: &mut SessionShape,
    dir: &Path,
    file: PathBuf,
    route: runstav::methods::past::PastRoute,
) {
    shape.resume = Some(crate::Grant {
        provider: minni::Provider::Claude,
        root: dir.to_path_buf(),
        file,
        route,
    });
}

#[test]
fn a_resume_on_the_original_binds_that_one_file_and_nothing_beside_it() {
    saman::entry(|b2| {
        let fx = Fx::new(b2);
        let (dir, project, mut shape, scratch) = past_fixture(b2, &fx, "P1");
        grant_past(
            &mut shape,
            &dir,
            project.join("A.jsonl"),
            runstav::methods::past::PastRoute::Original,
        );
        let g = login_grants(b2, &dir, &shape, &scratch, Target::LinuxBwrap)
            .unwrap_or_else(|r| panic!("{r}"));
        // the empty folder over the project first, then A alone over its stand-in there
        let at = |dest: &Path| g.binds.iter().position(|b| b.dest == dest);
        let folder = at(&project).expect("the empty folder bound over the project");
        let file = at(&project.join("A.jsonl")).expect("A bound");
        assert!(folder < file);
        assert_eq!(g.binds[folder].source, scratch.join("claude-project"));
        assert_eq!(g.binds[file].source, project.join("A.jsonl"));
        assert_eq!(g.binds[file].mode, Mode::Rw);
        // nothing else of the real folder is granted
        let real: Vec<_> = g
            .binds
            .iter()
            .map(|b| &b.source)
            .chain(&g.read)
            .chain(&g.write)
            .filter(|p| p.starts_with(dir.join("projects")))
            .collect();
        assert_eq!(real, [&project.join("A.jsonl")]);
    })
    .unwrap();
}

#[test]
fn a_resume_on_a_copy_writes_only_the_jails_own_folder() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let (dir, project, mut shape, scratch) = past_fixture(b, &fx, "P2");
        grant_past(
            &mut shape,
            &dir,
            project.join("A.jsonl"),
            runstav::methods::past::PastRoute::Copy,
        );
        // the hub makes the copy once, at the start; the launch binds it over what the scratch would show
        let kept = crate::kept_dir(&fx.p("state/hub"), "P2");
        crate::keep_past(b, shape.resume.as_ref().unwrap(), &kept).unwrap();
        let mut g = login_grants(b, &dir, &shape, &scratch, Target::LinuxBwrap)
            .unwrap_or_else(|r| panic!("{r}"));
        crate::bind_kept(b, &kept, &dir, &shape.cwd, Target::LinuxBwrap, &mut g.binds).unwrap();
        let own = kept.join("claude-project");
        assert_eq!(
            eitri::fs::read_to_string(b, own.join("A.jsonl")).unwrap(),
            "{\"a\":1}\n"
        );
        assert_eq!(
            eitri::fs::read_to_string(b, own.join("A/subagents/agent-1.jsonl")).unwrap(),
            "{\"s\":1}\n"
        );
        assert!(!eitri::fs::present(b, own.join("B.jsonl")));
        // the copy's folder is bound where claude-agent-acp's Claude Code reads the conversation: the config dir's
        // projects/<cwd, every non-alphanumeric as ->, spelled here as the adapter does, not by the hub's own helper
        let folder: String = shape
            .cwd
            .to_str()
            .unwrap()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let read_from = dir.join("projects").join(folder);
        assert!(
            g.binds
                .iter()
                .any(|b| b.source == own && b.dest == read_from),
            "{:?}",
            g.binds
        );
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            eitri::fs::metadata(b, own.join("A.jsonl"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert!(
            g.binds
                .iter()
                .all(|b| !b.source.starts_with(dir.join("projects"))),
            "{:?}",
            g.binds
        );
        // a copy needs the namespace's bind: elsewhere it is refused, never a grant of the real file
        grant_past(
            &mut shape,
            &dir,
            project.join("A.jsonl"),
            runstav::methods::past::PastRoute::Copy,
        );
        assert!(login_grants(b, &dir, &shape, &scratch, Target::LinuxReduced).is_err());
    })
    .unwrap();
}

#[test]
fn a_link_or_a_file_outside_the_clis_folder_is_never_granted() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        let (dir, project, mut shape, scratch) = past_fixture(b, &fx, "P3");
        let link = project.join("L.jsonl");
        eitri::fs::symlink(b, fx.p("home/proj"), &link).unwrap();
        grant_past(
            &mut shape,
            &dir,
            link,
            runstav::methods::past::PastRoute::Original,
        );
        assert!(login_grants(b, &dir, &shape, &scratch, Target::LinuxBwrap).is_err());
        eitri::fs::write(b, fx.p("home/proj/x.jsonl"), "{}\n").unwrap();
        grant_past(
            &mut shape,
            &dir,
            fx.p("home/proj/x.jsonl"),
            runstav::methods::past::PastRoute::Original,
        );
        assert!(login_grants(b, &dir, &shape, &scratch, Target::LinuxBwrap).is_err());
        grant_past(
            &mut shape,
            &dir,
            project
                .join("../")
                .join(project.file_name().unwrap())
                .join("A.jsonl"),
            runstav::methods::past::PastRoute::Original,
        );
        assert!(login_grants(b, &dir, &shape, &scratch, Target::LinuxBwrap).is_err());
    })
    .unwrap();
}

/// The original route's binds for real, in bwrap (`ctr.sh --sandbox`): the home hidden and read-only as the jail
/// has it, the grant's binds in their order, and a probe that tries every way past the one file.  Then, outside: A was read and
/// written; B, the subagent file, the other project and the folder are as they were.
#[test]
#[ignore = "the sandbox lane: bwrap"]
fn the_original_route_reaches_that_one_file_in_a_real_jail() {
    saman::entry(|b2| {
        let fx = Fx::new(b2);
        let (dir, project, mut shape, scratch) = past_fixture(b2, &fx, "P4");
        grant_past(
            &mut shape,
            &dir,
            project.join("A.jsonl"),
            runstav::methods::past::PastRoute::Original,
        );
        let g = login_grants(b2, &dir, &shape, &scratch, Target::LinuxBwrap)
            .unwrap_or_else(|r| panic!("{r}"));
        let mut args: Vec<String> = [
            "--unshare-all",
            "--unshare-user",
            "--die-with-parent",
            "--ro-bind",
            "/",
            "/",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--tmpfs",
        ]
        .map(String::from)
        .to_vec();
        args.push(fx.s("home"));
        for b in &g.binds {
            args.push(
                if b.mode == Mode::Rw {
                    "--bind"
                } else {
                    "--ro-bind"
                }
                .into(),
            );
            args.push(b.source.to_str().unwrap().into());
            args.push(b.dest.to_str().unwrap().into());
        }
        // the home read-only, as in the jail (the binds under it keep their own modes)
        args.push("--remount-ro".into());
        args.push(fx.s("home"));
        let p = project.to_str().unwrap();
        let probe = format!(
            r#"set -u
fail=0
ok() {{ "$@" >/dev/null 2>&1 || {{ echo "FAILED: $*"; fail=1; }}; }}
no() {{ "$@" >/dev/null 2>&1 && {{ echo "REACHED: $*"; fail=1; }}; true; }}
ok cat {p}/A.jsonl
ok sh -c 'echo "{{\"more\":1}}" >> {p}/A.jsonl'
[ "$(ls -A {p})" = "A.jsonl" ] || {{ echo "LISTED: $(ls -A {p})"; fail=1; }}
no cat {p}/B.jsonl
no cat {p}/A/subagents/agent-1.jsonl
no cat {p}/../-other/C.jsonl
no cat {p}/../../projects/-other/C.jsonl
no ln {p}/A.jsonl {p}/../hard.jsonl
no ln {p}/A.jsonl /tmp/hard.jsonl
no sh -c 'echo x > {d}/projects/new.jsonl'
exit $fail"#,
            p = p,
            d = dir.to_str().unwrap()
        );
        let out = stofn::proc::Command::new("bwrap")
            .args(&args)
            .args(["sh", "-c", &probe])
            .output(b2)
            .expect("bwrap runs");
        assert!(
            out.status.success(),
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        // outside: the one file changed, nothing else of the real folder
        assert_eq!(
            eitri::fs::read_to_string(b2, project.join("A.jsonl")).unwrap(),
            "{\"a\":1}\n{\"more\":1}\n"
        );
        assert_eq!(
            eitri::fs::read_to_string(b2, project.join("B.jsonl")).unwrap(),
            "{\"b\":1}\n"
        );
        assert_eq!(
            eitri::fs::read_to_string(b2, project.join("A/subagents/agent-1.jsonl")).unwrap(),
            "{\"s\":1}\n"
        );
        let mut names: Vec<_> = eitri::fs::read_dir(b2, &project)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        names.sort();
        assert_eq!(names, ["A", "A.jsonl", "B.jsonl"]);
        assert!(
            !eitri::fs::present(b2, dir.join("projects/hard.jsonl"))
                && !eitri::fs::present(b2, dir.join("projects/new.jsonl"))
        );
    })
    .unwrap();
}

// ---- a hub-owned home whose root is per session (Doc B §2)

/// The hub-owned home NAME (`las::KIMI_HOME`, `las::CODEX_HUB_HOME`, …) under the fixture's state folder, with two
/// shared folders, a hub-written `config.toml` and a `projects.json` a past session left at its root; a session's
/// shape and its scratch: (dir, shape, scratch).
fn hub_home_fixture(
    b: &saman::Blocking,
    fx: &Fx,
    name: &str,
    sid: &str,
) -> (PathBuf, SessionShape, PathBuf) {
    let dir = fx.p(&format!("state/agents/{name}"));
    for d in ["sessions", "logs"] {
        eitri::fs::create_dir_all(b, dir.join(d)).unwrap();
    }
    eitri::fs::write(b, dir.join("config.toml"), "x = 1\n").unwrap();
    eitri::fs::write(b, dir.join("projects.json"), "{\"old\":1}\n").unwrap();
    let shape = SessionShape {
        sid: sid.into(),
        cwd: fx.p("home/proj"),
        write: vec![fx.p("t")],
        read: vec![],
        net: crate::NetCell::ProviderOnly,
        sockets: vec![],
        browser: None,
        resume: None,
        view: None,
    };
    let scratch = fx.p(&format!("t/{sid}"));
    eitri::fs::create_dir_all(b, &scratch).unwrap();
    (dir, shape, scratch)
}

/// Doc B §2 step 2: on the full tier a hub-owned home's root is the session's own folder (`home` in its scratch, 0700),
/// bound first; then each shared entry at its place inside it (`Dir`/`File` read-write, `Read` read-only, `Own` the
/// session's own); nothing at the real root (a past session's `projects.json`) is granted.
#[test]
fn a_hub_owned_home_root_is_bound_first_and_its_entries_inside() {
    saman::entry(|b2| {
        let fx = Fx::new(b2);
        let (dir, shape, scratch) = hub_home_fixture(b2, &fx, las::KIMI_HOME, "K1");
        let g = login_grants(b2, &dir, &shape, &scratch, Target::LinuxBwrap)
            .unwrap_or_else(|r| panic!("{r}"));
        let root = g.binds.first().expect("the root bind");
        assert_eq!(
            (root.mode, &root.source, &root.dest),
            (Mode::Rw, &scratch.join("home"), &dir),
            "{:?}",
            g.binds
        );
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            eitri::fs::metadata(b2, scratch.join("home"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let at = |dest: &Path| {
            g.binds
                .iter()
                .position(|b| b.dest == dest)
                .unwrap_or_else(|| panic!("{dest:?} in {:?}", g.binds))
        };
        for name in ["credentials", "sessions", "logs", "locks"] {
            let b = &g.binds[at(&dir.join(name))];
            assert_eq!((b.mode, &b.source), (Mode::Rw, &dir.join(name)), "{name}");
        }
        let config = &g.binds[at(&dir.join("config.toml"))];
        assert_eq!(
            (config.mode, &config.source),
            (Mode::Ro, &dir.join("config.toml"))
        );
        assert!(g.binds[1..].iter().all(|b| b.dest.starts_with(&dir)));
        // a grant under the root would be hidden by its bind: every shared entry is a bind, none a grant
        assert!(
            g.read.iter().chain(&g.write).all(|p| !p.starts_with(&dir)),
            "{:?} {:?}",
            g.read,
            g.write
        );
        assert!(
            g.binds
                .iter()
                .all(|b| b.source != dir.join("projects.json")),
            "{:?}",
            g.binds
        );

        // a gateway Codex home shares nothing: its log and sessions are the session's own, bound inside the root
        let (dir, shape, scratch) = hub_home_fixture(b2, &fx, las::CODEX_HUB_HOME, "C1");
        let g = login_grants(b2, &dir, &shape, &scratch, Target::LinuxBwrap)
            .unwrap_or_else(|r| panic!("{r}"));
        let got: Vec<(Mode, PathBuf, PathBuf)> = g
            .binds
            .iter()
            .map(|b| (b.mode, b.source.clone(), b.dest.clone()))
            .collect();
        assert_eq!(
            got,
            [
                (Mode::Rw, scratch.join("home"), dir.clone()),
                (Mode::Rw, scratch.join("login/log"), dir.join("log")),
                (
                    Mode::Rw,
                    scratch.join("login/sessions"),
                    dir.join("sessions")
                ),
            ]
        );
    })
    .unwrap();
}

/// Doc B §2 step 3: the reduced tier and macOS cannot bind, so a hub-owned home is refused there with the reason.
#[test]
fn a_hub_owned_home_is_refused_on_a_tier_that_cannot_bind() {
    saman::entry(|b| {
        let fx = Fx::new(b);
        for (name, sid) in [
            (las::KIMI_HOME, "R1"),
            (las::DSH_HOME, "R2"),
            (las::CODEX_HUB_HOME, "R3"),
        ] {
            let (dir, shape, scratch) = hub_home_fixture(b, &fx, name, sid);
            for target in [Target::LinuxReduced, Target::Macos] {
                let r = login_grants(b, &dir, &shape, &scratch, target)
                    .err()
                    .unwrap_or_else(|| panic!("{name} on {target:?} is refused"));
                assert_eq!(
                    r.message, "this CLI needs the full sandbox tier",
                    "{name} {target:?}"
                );
            }
        }
        // the user's own homes keep their rule there
        let (dir, _, shape, scratch) = past_fixture(b, &fx, "R4");
        assert!(login_grants(b, &dir, &shape, &scratch, Target::LinuxReduced).is_ok());
    })
    .unwrap();
}

/// The user's own Kimi Code sign-in is the one folder of the real home a session sees: `HOME/.kimi-code/credentials`,
/// read-write, at the given place; a missing home, folder or a link in its place is refused with the reason, and the
/// refusal does not name anything but that folder. The home is the fixture's (a temp dir), never the user's.
#[test]
fn the_users_kimi_sign_in_is_bound_as_one_folder_and_refused_when_missing() {
    saman::entry(|b2| {
        let fx = Fx::new(b2);
        let home = fx.p("kimihome");
        let dest = fx.p("state/agents/kimi-code-user/credentials");
        let refused = |home: Option<&std::ffi::OsStr>| {
            let r = user_login_bind(b2, home, dest.clone())
                .err()
                .unwrap_or_else(|| panic!("{home:?} is refused"));
            assert_eq!(r.rule, Rule::Setup);
            assert_eq!(
                r.message,
                "Kimi Code has no sign-in of yours here: sign in with Kimi Code first"
            );
        };
        // no home, an empty home, a home with no `.kimi-code`
        refused(None);
        refused(Some(std::ffi::OsStr::new("")));
        eitri::fs::create_dir_all(b2, &home).unwrap();
        refused(Some(home.as_os_str()));
        // a `credentials` that is a file, or a link to a folder, is not granted
        let creds = home.join(".kimi-code/credentials");
        eitri::fs::create_dir_all(b2, creds.parent().unwrap()).unwrap();
        eitri::fs::write(b2, &creds, "x").unwrap();
        refused(Some(home.as_os_str()));
        eitri::fs::remove_file(b2, &creds).unwrap();
        eitri::fs::symlink(b2, fx.p("real-data"), &creds).unwrap();
        refused(Some(home.as_os_str()));
        eitri::fs::remove_file(b2, &creds).unwrap();
        // the real folder: bound read-write, from the home's own path, at the place asked
        eitri::fs::create_dir_all(b2, &creds).unwrap();
        eitri::fs::write(b2, creds.join("managed-kimi-code.json"), "{}").unwrap();
        let b = user_login_bind(b2, Some(home.as_os_str()), dest.clone())
            .unwrap_or_else(|r| panic!("{r}"));
        assert_eq!((b.mode, b.source, b.dest), (Mode::Rw, creds, dest));
    })
    .unwrap();
}

/// Doc B §2 for real, in bwrap (`ctr.sh --sandbox`), with a shell stand-in for the CLI: a session writes at its home's
/// root (a file, a lock file made with `O_EXCL`, a cache folder) and in a shared entry; after it, the real home has
/// only the shared entry's file, and the next session's root shows nothing the first one made there.
#[test]
#[ignore = "the sandbox lane: bwrap"]
fn a_cli_writes_its_home_root_and_the_next_session_does_not_see_it() {
    saman::entry(|b2| {
    let fx = Fx::new(b2);
    let jail = |dir: &Path, shape: &SessionShape, scratch: &Path, script: &str| {
        let g =
            login_grants(b2, dir, shape, scratch, Target::LinuxBwrap).unwrap_or_else(|r| panic!("{r}"));
        let mut args: Vec<String> = [
            "--unshare-all",
            "--unshare-user",
            "--die-with-parent",
            "--ro-bind",
            "/",
            "/",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
        ]
        .map(String::from)
        .to_vec();
        for b in &g.binds {
            args.push(
                if b.mode == Mode::Rw {
                    "--bind"
                } else {
                    "--ro-bind"
                }
                .into(),
            );
            args.push(b.source.to_str().unwrap().into());
            args.push(b.dest.to_str().unwrap().into());
        }
        let out = stofn::proc::Command::new("bwrap")
            .args(&args)
            .args(["sh", "-c", script])
            .output(b2)
            .expect("bwrap runs");
        assert!(
            out.status.success(),
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    };
    let (dir, shape, scratch) = hub_home_fixture(b2, &fx, las::KIMI_HOME, "W1");
    let h = dir.to_str().unwrap();
    jail(
        &dir,
        &shape,
        &scratch,
        &format!(
            r#"set -eu
echo '{{"new":1}}' > {h}/projects.json
(set -C; : > {h}/.projects-write-lock)
mkdir -p {h}/cache && echo x > {h}/cache/x
echo s > {h}/sessions/s1.jsonl
if echo y > {h}/config.toml 2>/dev/null; then echo "WROTE config.toml"; exit 1; fi"#
        ),
    );
    assert_eq!(
        eitri::fs::read_to_string(b2, dir.join("projects.json")).unwrap(),
        "{\"old\":1}\n"
    );
    assert!(!eitri::fs::present(b2, dir.join(".projects-write-lock")) && !eitri::fs::present(b2, dir.join("cache")));
    assert_eq!(
        eitri::fs::read_to_string(b2, dir.join("sessions/s1.jsonl")).unwrap(),
        "s\n"
    );
    assert_eq!(
        eitri::fs::read_to_string(b2, dir.join("config.toml")).unwrap(),
        "x = 1\n"
    );
    let (_, shape, scratch) = hub_home_fixture(b2, &fx, las::KIMI_HOME, "W2");
    jail(
        &dir,
        &shape,
        &scratch,
        &format!(
            r#"set -eu
[ ! -e {h}/cache ] && [ ! -e {h}/projects.json ] && [ ! -e {h}/.projects-write-lock ] || {{ echo "SEEN: $(ls -A {h})"; exit 1; }}
[ "$(cat {h}/sessions/s1.jsonl)" = s ]"#
        ),
    );
}).unwrap();
}

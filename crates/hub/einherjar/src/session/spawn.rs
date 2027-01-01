//! A session's launch: the profile, its lock and sandbox, the gateway and the MCP servers (`prepare`), the agent
//! spawned and attached (`launch`), the session assembled.

use super::*;

pub fn find_profile(front: &dyn Host, name: &str) -> Option<AgentProfile> {
    front.settings().find_profile(name)
}

/// REC kept before the launch ([`store::record_noted`]); true when this start made the row (none was there), so a start
/// that fails takes it away again.
async fn record_first(
    db: &urdr::Handle,
    rec: store::Record,
    naming: store::Naming,
    notes: Option<Value>,
) -> Result<bool, urdr::Error> {
    let sid = rec.sid.clone();
    let had = match store::recorded_who(db, &sid).await {
        Ok(row) => row.is_some(),
        Err(e) => {
            tracing::warn!(sid, "cannot read a session's row: {e}");
            true
        }
    };
    store::record_noted(db, rec, Some(naming), notes).await?;
    Ok(!had)
}

/// A launch ready to spawn: the process, the sandbox helper's status pipe, and whether the lock is enforced.
pub(crate) struct Prepared {
    pub(crate) spec: draugr::Spec,
    pub(crate) status: Option<std::os::fd::OwnedFd>,
    pub(super) plan: plock::LaunchPlan,
    pub(super) enforced: bool,
    pub(super) enforced_why: Option<String>,
    pub(super) gateway: Option<String>,
    /// How its shell steps' opens are seen (`work::trace`).
    pub(super) trace: crate::work::trace::TraceMode,
    pub(super) browser: BrowserLaunch,
    pub(super) hooked: Option<runstav::methods::agents::Hooked>,
    /// The writing style the plan carries, and the ways it reaches the agent (none: no style).
    pub(super) style: Option<plock::StyleApplied>,
    /// The chat's row on what was left out of the project's Claude settings (none: nothing was).
    pub(super) project_note: Option<String>,
    /// The text of a `CLAUDE.local.md` that git does not track, which the hub gives the agent itself.
    pub(super) local_memory: Option<String>,
    /// The private view that a chat in a project reads it through, which goes to the session's network.
    pub(super) view: Option<crate::view_server::ViewServer>,
}

/// What a session's browser came to at its launch: the hub's side of it (the session has one), or why it has none
/// though its `browser` cell allows it (OD1 (b)).
#[derive(Default)]
pub(crate) struct BrowserLaunch {
    pub(super) hub: Option<super::super::net::BrowserHub>,
    pub(super) why: Option<String>,
}

/// How PROFILE's sessions are traced: by its CLI's kind and `agents-trace-opens`; never on macOS (a test hub takes
/// `DRGNX_TEST_TRACE_PLATFORM=macos` as macOS).
pub(super) fn trace_mode(
    front: &dyn Host,
    profile: &AgentProfile,
) -> crate::work::trace::TraceMode {
    let provider = profile.provider().and_then(|p| {
        serde_json::to_value(p)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
    });
    let traced = front
        .settings()
        .current()
        .loaded
        .values
        .agents_trace_opens
        .clone();
    #[cfg(feature = "test-hooks")]
    let macos = crate::platform::TRACES_AS_MAC
        || stig::var("DRGNX_TEST_TRACE_PLATFORM").is_some_and(|v| v == "macos");
    #[cfg(not(feature = "test-hooks"))]
    let macos = crate::platform::TRACES_AS_MAC;
    crate::work::trace::TraceMode::of(provider.as_deref(), &traced, macos)
}

/// WHO a session is, for the matrix's columns.
pub(super) fn who_of(role: Role, profile: &AgentProfile) -> Who {
    Who {
        role: Some(role),
        agent: Some(profile.name.clone()),
        provider: profile.ai.clone(),
    }
}

/// The provider a session's step rows name: the gateway's provider environment (`:ai`) when it has one, else whose
/// CLI it starts (`claude`, `codex`, `agy`), so a subscription session's steps still say where they ran.
pub(super) fn step_provider(profile: &AgentProfile) -> Option<String> {
    profile.ai.clone().or_else(|| {
        profile.provider().and_then(|p| {
            serde_json::to_value(p)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
        })
    })
}

/// The role of a session `agents/start` makes: the one asked for, else a worker on a task or job, else a chat.
pub(super) fn start_role(asked: Option<Role>, task_or_job: bool) -> Role {
    asked.unwrap_or(if task_or_job {
        Role::Worker
    } else {
        Role::Chat
    })
}

/// A chat in a project (`launch::Kind::Chat`) has the project bound read-only: refused when the matrix's
/// `chat.project-read` is never for this session (its profile, its preset), rather than started without it.
pub(super) fn project_read_allowed(
    kind: launch::Kind,
    eff: &norn::matrix::Effective,
) -> Result<(), Error> {
    if kind == launch::Kind::Chat
        && eff.cell(Action::ChatProjectRead).verdict == norn::matrix::Verdict::Never
    {
        return Err(refuse(
            "this chat may not read the project (chat.project-read is never): start it without a project",
        ));
    }
    Ok(())
}

/// What a launch is ready to spawn: the process, the helper's status pipe, why it is unsandboxed (a test launch),
/// and its browser.
pub(super) type Spawn = (
    draugr::Spec,
    Option<std::os::fd::OwnedFd>,
    Option<&'static str>,
    BrowserLaunch,
);

/// The launch of a test session: the plan's command, unsandboxed, with a short allowlisted environment.  Only tests
/// and `test-hooks` builds have it, and the hub's unit tests (`test-support`; the mock agent lives outside any
/// sandbox's reach); a shipped build always goes through `launch::spawn` and Gleipnir.  It has no browser host: with
/// `DRGNX_TEST_BROWSER` set and a `browser` cell that is not Never, the hub's side of the browser starts anyway (the
/// web proxy, the broker with the far end of its socketpair held), so the rows reach it.
#[cfg(any(test, feature = "test-hooks", feature = "test-support"))]
#[allow(clippy::too_many_arguments)]
pub(super) async fn spawn_spec(
    front: &dyn Host,
    p: &AgentProfile,
    plan: &plock::LaunchPlan,
    _: &Path,
    cwd: &Path,
    sid: &str,
    _: Role,
    (cell, _): (norn::matrix::Verdict, Option<&gleipnir::Sandbox>),
    _: Option<PathBuf>,
) -> Result<Spawn, Error> {
    let shell = &front.shell_env();
    let (prog, args) = plan
        .argv
        .split_first()
        .ok_or_else(|| invalid("profile", "the profile has no command"))?;
    // the lock's files where the sandbox would show them; Codex's /etc ones have no place outside a sandbox
    let files: Vec<_> = plan
        .ro_files
        .iter()
        .filter(|(p, _)| !p.starts_with("/etc"))
        .cloned()
        .collect();
    crate::clock::blocking(move |b| -> Result<(), String> {
        for (path, bytes) in files {
            if let Some(d) = path.parent() {
                annall::done(eitri::fs::create_dir_all(b, d), "std::fs::create_dir_all");
            }
            eitri::fs::write(b, &path, bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        }
        Ok(())
    })
    .await
    .map_err(|e| internal(e.to_string()))?
    .map_err(internal)?;
    let mut pairs: Vec<(String, std::ffi::OsString)> = p
        .env
        .iter()
        .filter_map(|e| e.split_once('='))
        .map(|(k, v)| (k.to_string(), v.into()))
        .collect();
    pairs.extend(plan.env.iter().map(|(k, v)| (k.clone(), v.into())));
    // per-step tracing without the sandbox: the wrapper is this binary by its name, linked in the session dir
    if plan.trace == Some(gleipnir::trace::Scope::Step) {
        let env = runstav::paths::Env::process();
        let made_for = sid.to_string();
        let run = crate::clock::blocking(move |b| {
            runstav::paths::make_session_dir(
                b,
                &env,
                &runstav::paths::socket_path(b, &env),
                &made_for,
            )
        })
        .await
        .map_err(|e| internal(format!("session dir: {e}")))?
        .map_err(|e| internal(format!("session dir: {e}")))?;
        let link = run.join(gleipnir::trace::WRAPPER_NAME);
        let exe = std::env::current_exe().map_err(|e| internal(e.to_string()))?;
        let at = link.clone();
        crate::clock::blocking(move |b| -> Result<(), String> {
            annall::done(eitri::fs::remove_file(b, &at), "std::fs::remove_file");
            eitri::fs::symlink(b, &exe, &at).map_err(|e| format!("{}: {e}", at.display()))
        })
        .await
        .map_err(|e| internal(e.to_string()))?
        .map_err(internal)?;
        pairs.push(("CLAUDE_CODE_SHELL_PREFIX".into(), link.into()));
        pairs.push((
            gleipnir::trace::SOCK_ENV.into(),
            run.join(runstav::paths::SESSION_TRACE_SOCKET).into(),
        ));
    }
    // the keyring guard's bus without the sandbox: the guard listens in the session dir as in a sandboxed launch
    if plan.secrets_bus && crate::platform::KEYRING_BUS {
        let env = runstav::paths::Env::process();
        let made_for = sid.to_string();
        let run = crate::clock::blocking(move |b| {
            runstav::paths::make_session_dir(
                b,
                &env,
                &runstav::paths::socket_path(b, &env),
                &made_for,
            )
        })
        .await
        .map_err(|e| internal(format!("session dir: {e}")))?
        .map_err(|e| internal(format!("session dir: {e}")))?;
        let bus = run.join(runstav::paths::SESSION_SECRETS_SOCKET);
        pairs.push((
            "DBUS_SESSION_BUS_ADDRESS".into(),
            format!("unix:path={}", bus.display()).into(),
        ));
    }
    let set: Vec<(&str, &std::ffi::OsStr)> = pairs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_os_str()))
        .collect();
    let env = shell.build(&["PATH", stig::HOME_VAR, "LANG", "TMPDIR"], &[], &set);
    // a program that starts apart does so without the sandbox too: in an empty folder of the session dir
    let start_in = if plan.starts_apart {
        let env = runstav::paths::Env::process();
        let made_for = sid.to_string();
        crate::clock::blocking(move |b| -> villa::Result<PathBuf> {
            let run = runstav::paths::make_session_dir(
                b,
                &env,
                &runstav::paths::socket_path(b, &env),
                &made_for,
            )
            .map_err(|e| villa::Error::io(e.to_string()))?;
            let start = run.join("start");
            runstav::paths::private_dir(b, &start).map_err(|e| villa::Error::io(e.to_string()))?;
            Ok(start)
        })
        .await
        .map_err(|e| internal(format!("the start folder: {e}")))?
        .map_err(|e| internal(format!("the start folder: {e}")))?
    } else {
        cwd.to_path_buf()
    };
    let spec = draugr::Spec {
        program: PathBuf::from(prog),
        args: args.to_vec(),
        env,
        cwd: Some(start_in),
        stdin_null: false,
        pass_fds: Vec::new(),
        new_session: false,
    };
    let mut browser = BrowserLaunch::default();
    if cell != norn::matrix::Verdict::Never && stig::var_os("DRGNX_TEST_BROWSER").is_some() {
        let (hub, far) = std::os::unix::net::UnixStream::pair()
            .map_err(|e| internal(format!("the browser's socketpair: {e}")))?;
        let secret = crate::clock::blocking(crate::browser::Secret::new)
            .await
            .map_err(|e| internal(format!("the browser's secret: {e}")))?
            .map_err(|e| internal(format!("the browser's secret: {e}")))?;
        browser.hub = Some(super::super::net::BrowserHub {
            hub,
            secret,
            unit: None,
            held: Some(far),
        });
    }
    Ok((spec, None, Some("a test launch: unsandboxed"), browser))
}

/// The sandboxed launch (`launch::kind`): a worktree session writes its worktree only; a chat in its own scratch
/// directory (`launch::scratch_dir`) is the plain one; a chat in a project reads the project and writes its scratch
/// directory only.  The network is the provider's alone: `Open` is never granted here.  With the browser
/// ([`browser_shape`]) the launch holds the hub's end of its socketpair, and where a user systemd answers, the
/// sandbox runs in a scope of its own with the session's memory cap (`exec::unit::session_scope`).
#[cfg(not(any(test, feature = "test-hooks", feature = "test-support")))]
#[allow(clippy::too_many_arguments)]
pub(super) async fn spawn_spec(
    front: &dyn Host,
    _: &AgentProfile,
    plan: &plock::LaunchPlan,
    scratch: &Path,
    cwd: &Path,
    sid: &str,
    role: Role,
    (cell, sb): (norn::matrix::Verdict, Option<&gleipnir::Sandbox>),
    view: Option<PathBuf>,
) -> Result<Spawn, Error> {
    let sb = sb.ok_or_else(|| internal("a sandboxed launch was given no sandbox"))?;
    let env = front.shell_env().paths_env();
    let (shape, why) = browser_shape(front, cell, sb.kind()).await;
    let secret = shape.as_ref().map(|s| s.secret.clone());
    let resume = front.agent_hub().grant(sid);
    let launched = match launch::kind(role, cwd, scratch) {
        launch::Kind::Plain => launch::spawn_plain(sb, &env, plan, sid, shape, resume).await,
        launch::Kind::Chat => {
            launch::spawn_chat(sb, &env, plan, sid, (cwd, view), shape, resume).await
        }
        launch::Kind::Worktree => {
            launch::spawn(
                sb,
                &env,
                plan,
                &launch::SandboxReq {
                    sid: sid.to_string(),
                    worktree: cwd.to_path_buf(),
                    read: Vec::new(),
                    net: SESSION_NET,
                    role,
                },
                shape,
                resume,
            )
            .await
        }
    }
    .map_err(|r| refuse(&format!("the sandbox refused the launch: {}", r.message)))?;
    let mut spec = launched.spec;
    let mut browser = BrowserLaunch { hub: None, why };
    if let (Some(hub), Some(secret)) = (launched.browser, secret) {
        let memory = front
            .settings()
            .current()
            .loaded
            .values
            .agents_session_memory
            .clone();
        let (own_sid, own_spec) = (sid.to_owned(), spec.clone());
        let units = front.session_units();
        let scoped = crate::clock::blocking(move |b| {
            (units.systemd_user)(b).then(|| {
                (
                    (units.scope)(b, own_spec, &own_sid, &memory),
                    (units.unit_name)(&own_sid),
                )
            })
        })
        .await
        .map_err(|e| refuse(&e.to_string()))?;
        let unit = scoped.map(|(scoped_spec, name)| {
            spec = scoped_spec;
            name
        });
        browser.hub = Some(super::super::net::BrowserHub {
            hub,
            secret,
            unit,
            held: None,
        });
    }
    Ok((spec, launched.status, None, browser))
}

/// The browser a sandboxed session gets under its `browser` cell CELL (`sandbox::browser_for`): the sandbox the
/// launch takes (BACKEND), the kernel's Landlock ABI, the program `browser::resolve` finds (read on a blocking thread:
/// the setting's program is asked its version), the local ports, the message cap and a fresh secret.  Otherwise none, and
/// for a cell that allows it, why (with the hub's notice, once per reason per hub run).
#[cfg(not(any(test, feature = "test-hooks", feature = "test-support")))]
pub(super) async fn browser_shape(
    front: &dyn Host,
    cell: norn::matrix::Verdict,
    backend: gleipnir::BackendKind,
) -> (Option<crate::sandbox::BrowserShape>, Option<String>) {
    if cell == norn::matrix::Verdict::Never {
        return (None, None);
    }
    let cur = front.settings().current();
    let shell = front.shell_env().clone();
    let env = shell.paths_env();
    let looked = cur.clone();
    let found = crate::clock::blocking(move |b| {
        crate::browser::resolve::resolve(b, &looked.loaded.values, &env, &shell)
    })
    .await
    .unwrap_or_else(|e| {
        Err(crate::browser::resolve::NotFound {
            fix: format!("the browser lookup failed: {e}"),
        })
    });
    let secret = match crate::clock::blocking(crate::browser::Secret::new).await {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            return (
                None,
                Some(format!("no random bytes for the CDP secret: {e}")),
            );
        }
        Err(e) => {
            return (
                None,
                Some(format!("no random bytes for the CDP secret: {e}")),
            );
        }
    };
    let v = &cur.loaded.values;
    match crate::sandbox::browser_for(
        cell,
        Some(backend),
        gleipnir::landlock::kernel_abi(),
        found,
        v.agents_browser_local_ports.clone(),
        v.agents_browser_max_message,
        secret,
    ) {
        Ok(shape) => (shape, None),
        Err(n) => {
            super::super::net::no_browser_notice(front, &n);
            (None, Some(format!("{}; fix: {}", n.why, n.fix)))
        }
    }
}

/// The variables an editor module asked to add to a new session's environment (`agents/start`'s `env`).  A name must be
/// on `agents.start-env-names` and must not look like a credential or be a provider's key variable, whatever
/// that setting lists.  The browser's endpoint names (`browser::ENDPOINT_ENV`) are the hub's alone: an editor's value
/// is dropped for every session (the log names the name, never the value).
pub fn module_env(
    front: &dyn Host,
    env: Option<&[EnvVar]>,
) -> Result<Vec<(String, String)>, Error> {
    let Some(env) = env.filter(|e| !e.is_empty()) else {
        return Ok(Vec::new());
    };
    let current = front.settings().current();
    let allowed = &current.loaded.values.agents_start_env_names;
    let key_envs = front.provider_key_envs();
    let mut out = Vec::with_capacity(env.len());
    for (i, var) in env.iter().enumerate() {
        let name = var.name.as_str();
        if crate::browser::ENDPOINT_ENV.contains(&name) {
            tracing::info!(
                name,
                "an editor's value for {name} is dropped: the hub sets it"
            );
            continue;
        }
        if refused_env_name(name) || key_envs.iter().any(|k| k == name) {
            return Err(invalid(
                &format!("env[{i}].name"),
                format!("{name} looks like a credential and is never passed on"),
            ));
        }
        if !allowed.iter().any(|a| a == name) {
            return Err(invalid(
                &format!("env[{i}].name"),
                format!("{name} is not on agents.start-env-names"),
            ));
        }
        if var.value.contains('\0') {
            return Err(invalid(
                &format!("env[{i}].value"),
                "a value cannot hold a NUL",
            ));
        }
        out.push((name.to_string(), var.value.as_str().to_string()));
    }
    Ok(out)
}

/// The module env session SID was started with, from its notes META, as the settings allow it now: a name taken off
/// `agents.start-env-names` since, or one that is now a provider's key variable, is left out (and logged).
pub(super) fn kept_env(front: &dyn Host, sid: &str, meta: &Value) -> Vec<(String, String)> {
    let vars: Vec<EnvVar> = meta
        .get("env")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    vars.iter()
        .filter_map(
            |var| match module_env(front, Some(std::slice::from_ref(var))) {
                Ok(mut one) => one.pop(),
                Err(e) => {
                    tracing::warn!(
                        sid,
                        "a kept module variable is not passed on: {}",
                        e.message
                    );
                    None
                }
            },
        )
        .collect()
}

/// The writing style of a session: OVER (the session's own choice: a style's name, `""` for none) else the setting
/// `ai.writing-style` in effect for PROJECT.  A name that no style has is refused and names the styles that exist.  The
/// style's file is read on the FS class.
pub(super) async fn resolve_style(
    front: &dyn Host,
    project: Option<&str>,
    over: Option<&str>,
) -> Result<Option<hattr::styles::Style>, Error> {
    let name = match over {
        Some(n) => n.to_string(),
        None => front
            .settings()
            .effective("ai.writing-style", project)
            .and_then(|(v, _)| v.as_str().map(str::to_string))
            .unwrap_or_default(),
    };
    saman::blocking::FS
        .run("einherjar-style", move |b| {
            hattr::styles::of_setting(b, &name)
        })
        .await
        .map_err(|e| internal(format!("the writing style was not read: {e}")))?
        .map_err(|e| invalid("style", e.message()))
}

/// What a session's start kept of its style: the session's own choice (`style` of `agents/start`), in its notes.
pub(super) fn style_of_meta(meta: &Value) -> Option<String> {
    meta.get("style")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// What [`prepare`] makes a launch for: the job, the writing style, the MCP servers, and the sandbox it runs in
/// ([`session_sandbox`]).
pub(crate) type PrepareFor<'a> = (
    Option<&'a str>,
    Option<&'a str>,
    &'a [hermod::McpServer],
    Option<&'a gleipnir::Sandbox>,
);

/// Everything before the process: the matrix's cells, the provider's lock plan, the refusal of a lock that is not
/// enforced for a worker or a manager under any preset but the autonomous one, and the spawn spec.  STYLE is the
/// session's own choice of writing style (see [`resolve_style`]).
pub(crate) async fn prepare(
    front: &dyn Host,
    profile: &AgentProfile,
    role: Role,
    sid: &str,
    cwd: &Path,
    (job, style, mcp, sandbox): PrepareFor<'_>,
    module_env: &[(String, String)],
) -> Result<Prepared, Error> {
    // while replaying a run, the agent is the ACP replayer of the recording (the rest of the launch is as live)
    let replayed = crate::recording::replayed_profile(profile);
    let profile = replayed.as_ref().unwrap_or(profile);
    // a gateway profile's agent reaches its provider only through the hub's gateway, with a token of its own
    let (profile, gateway, relayed) = match gateway_env(front, profile, role, sid, job).await? {
        Some((env, token, relayed)) => {
            let mut p = profile.clone();
            p.env.extend(env);
            (p, Some(token), relayed)
        }
        None => (profile.clone(), None, false),
    };
    let profile = &profile;
    let who = who_of(role, profile);
    // chat only unless drgnx holds the agent's lock, and said before the first read of the cells
    let locked = plock::plan(profile, role, &norn::matrix::Effective::default()).enforced
        == plock::Enforced::Yes;
    front.matrix().set_cap(sid, !locked);
    let eff = front
        .matrix()
        .effective_now(
            front.settings(),
            front.writer(),
            who,
            ActionCtx::of_session(&front.runs().scopes(), sid),
        )
        .await
        .map_err(|e| internal(format!("the matrix: {e:?}")))?;
    let mut plan = plock::plan(profile, role, &eff);
    if profile.provider() == Some(crate::settings::profiles::Provider::Claude)
        && let Some(home) = stig::var_os(stig::HOME_VAR).filter(|h| !h.is_empty())
    {
        let (config, at) = (PathBuf::from(home).join(".claude"), cwd.to_path_buf());
        let (deny, ask) = crate::clock::blocking(move |b| plock::claude_deny_ask(b, &config, &at))
            .await
            .map_err(|e| internal(format!("the Claude settings were not read: {e}")))?;
        plan = plan.with_claude_rules(deny, ask);
    }
    // the kinds the before-tool hooks and rules of its plugin set at launch subscribe to: the lock makes the agent
    // ask about them, so they reach the seam; a fork's lock `_meta` is its parent's
    let project = session_project(front, sid, cwd).await?;
    let kinds = crate::hook_points::subscribed_kinds(front.plugins(), project.as_deref());
    let env = runstav::paths::Env::process();
    let made_for = sid.to_string();
    let run = crate::clock::blocking(move |b| {
        runstav::paths::make_session_dir(b, &env, &runstav::paths::socket_path(b, &env), &made_for)
    })
    .await
    .map_err(|e| internal(format!("session dir: {e}")))?
    .map_err(|e| internal(format!("session dir: {e}")))?;
    // a recording hub: Kimi Code's and Codex's hook payloads go to the run's `hooks` folder
    // the hub's MCP servers: Codex's managed file defines each one completely (the lock's `LockAt::mcp`)
    let mut at = plock::LockAt::new(cwd, &run).mcp(mcp_entries(mcp));
    if let Some(rec) = spegill::status()
        && rec.mode == runstav::methods::hub::RecordingMode::Record
    {
        at = at.recording(PathBuf::from(rec.dir).join("hooks"));
    }
    let asked = plan.with_hook_asks(&kinds);
    let (locked_for, lock_kinds) = (profile.clone(), kinds.clone());
    plan = crate::clock::blocking(move |b| asked.with_locks(b, &locked_for, &lock_kinds, &at))
        .await
        .map_err(|e| internal(format!("the session's lock files: {e}")))?
        .with_gateway_env(profile);
    // Claude Code takes the project's settings from a root the hub makes, never from the project itself: with the
    // SDK their `env` and helper commands run with no question.  No root, no session.
    let (mut project_note, mut local_memory) = (None, None);
    if profile.provider() == Some(crate::settings::profiles::Provider::Claude) {
        let config = stig::var_os(stig::HOME_VAR)
            .map(PathBuf::from)
            .unwrap_or_default()
            .join(".claude");
        let (at, root) = (cwd.to_path_buf(), run.join("claude-project"));
        let got = crate::clock::blocking(move |b| {
            plock::project_settings::claude_project_settings(
                b,
                &config,
                &at,
                &root,
                &local_memory_untracked,
            )
        })
        .await
        .map_err(|e| internal(format!("the project's settings: {e}")))?
        .map_err(|e| {
            refuse(&format!(
                "drgnx could not make the filtered copy of this project's Claude settings, so the session does not \
                 start: {e}"
            ))
        })?;
        plan = plan.with_project_settings(&got.root);
        project_note = plock::project_settings::left_out_says(&got.left_out);
        local_memory = got.local_memory;
    }
    // the writing style: the session's own choice, else the setting of its project
    let style_text = resolve_style(front, project.as_deref(), style).await?;
    let (styled, style_applied) = plan.with_style(profile, style_text.as_ref());
    let name = profile.name.clone();
    plan = crate::clock::blocking(move |b| {
        styled
            .make_home(b)
            .map(|()| styled)
            .map_err(|e| internal(format!("{name}'s home: {e}")))
    })
    .await
    .map_err(|e| internal(format!("{}'s home: {e}", profile.name)))??;
    let hooked = plock::hooked(profile, &kinds, &plan);
    // a subscribed kind the agent would run unhooked: never started, whatever the role or preset
    if let Some(why) = plock::unhooked_refusal(profile, hooked.as_ref()) {
        return Err(refuse(&why));
    }
    // a job never runs on the user's own sign-in (a user-login Codex profile): it never sees `auth.json`
    if let Some(why) = plock::job_login_refusal(profile, job.is_some()) {
        return Err(refuse(&why));
    }
    if gateway.is_some() {
        // the process gets the same variables the Claude options carry
        let extra: Vec<(String, String)> = profile
            .env
            .iter()
            .filter(|e| e.starts_with("ANTHROPIC_"))
            .filter_map(|e| {
                e.split_once('=')
                    .map(|(k, v)| (k.to_string(), v.to_string()))
            })
            .collect();
        plan.env.extend(extra);
    }
    // the spec relays a port to the session's gateway.sock and points ANTHROPIC_BASE_URL at it
    plan.gateway = relayed;
    if let Some(of) = &profile.extension {
        // a chat is all it does, and only where a chat keeps private files from it
        if role != Role::Chat || !crate::platform::EXTENSION_CHATS {
            return Err(refuse(&format!(
                "{} comes from an extension: it can only chat, and only on Linux for now. Give other work to Claude, \
                 Codex or Kimi",
                profile.name
            )));
        }
        let id = of.id.clone();
        let home = crate::clock::blocking(move |b| {
            launch::agent_home(b, &runstav::paths::Env::process(), &id)
        })
        .await
        .map_err(|e| internal(format!("the agent's folder: {e}")))?
        .map_err(|e| internal(format!("the agent's folder: {e}")))?;
        plan.own_home = Some(home);
    }
    // and gives it the trace supervisor's socket when its shell steps' opens are seen
    let trace = trace_mode(front, profile);
    plan.trace = trace.scope();
    // what an editor module added comes last, so it wins over the profile's and the lock's
    plan.env.extend(module_env.iter().cloned());
    let why = match plan.enforced {
        plock::Enforced::Yes => None,
        plock::Enforced::No(why) => Some(why),
    };
    if let Some(why) = why
        && matches!(role, Role::Worker | Role::Manager)
    {
        return Err(refuse(&format!(
            "{}'s lock is not enforced, so it may not work here: {why}. It can only chat: start it as a chat, or give \
             the work to Claude, Codex or Kimi",
            profile.name
        )));
    }
    let made_for = sid.to_string();
    let scratch = crate::clock::blocking(move |b| {
        launch::scratch_dir(b, &runstav::paths::Env::process(), &made_for)
    })
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or_default();
    project_read_allowed(launch::kind(role, cwd, &scratch), &eff)?;
    if launch::kind(role, cwd, &scratch) == launch::Kind::Chat {
        // its edits of the checkout go through the pair door only: Claude's own edit tools are off from the start
        plan = plan.with_project_chat();
        // paired from the start when the cell allows it; the user's toggle decides under an ask
        front.pair().started(
            sid,
            norn::matrix::decide(&eff, Action::ChatProjectEdit, None),
        );
    }
    // the `browser` cell decides whether the session gets the browser (Allow or Ask: at first use, the broker asks)
    let cell = eff.cell(Action::Browser).verdict;
    // a chat in a project reads it through a view that keeps private files back; with no view it does not start
    let view = if SANDBOXED_LAUNCH
        && crate::platform::CHAT_VIEW
        && launch::kind(role, cwd, &scratch) == launch::Kind::Chat
    {
        Some(start_view(front, cwd, sid, sandbox).await?)
    } else {
        None
    };
    let (spec, status, unsandboxed, browser) = spawn_spec(
        front,
        profile,
        &plan,
        &scratch,
        cwd,
        sid,
        role,
        (cell, sandbox),
        view.as_ref().map(|v| v.at().to_path_buf()),
    )
    .await?;
    // the wrapper of shell steps again in the tier above the settings files, whose `env` would else replace it
    let plan = match shell_prefix(&plan, &run, sandbox) {
        Some(prefix) => plan.with_shell_prefix(&prefix),
        None => plan,
    };
    Ok(Prepared {
        project_note,
        local_memory,
        spec,
        status,
        enforced: why.is_none() && unsandboxed.is_none(),
        enforced_why: unsandboxed.or(why).map(str::to_string),
        plan,
        gateway,
        trace,
        browser,
        hooked,
        style: style_applied,
        view,
    })
}

/// The private view of the project CWD for session SID, serving. Only the full sandbox can bind it in the project's
/// place.
async fn start_view(
    front: &dyn Host,
    cwd: &Path,
    sid: &str,
    sandbox: Option<&gleipnir::Sandbox>,
) -> Result<crate::view_server::ViewServer, Error> {
    if sandbox.map(gleipnir::Sandbox::kind) != Some(gleipnir::BackendKind::Bwrap) {
        return Err(refuse(
            "A chat in a project needs bubblewrap's full sandbox, which keeps private files from it: install the package \
             bubblewrap and allow user namespaces (`drgnx sandbox check` says what is missing).",
        ));
    }
    let deny = front
        .deny_shared()
        .ok_or_else(|| refuse("the deny list is not ready yet: start the chat again"))?;
    let hub = std::env::current_exe().map_err(|e| internal(e.to_string()))?;
    let path = front.shell_env().var_os("PATH");
    let (at, made_for) = (cwd.to_path_buf(), sid.to_string());
    let (root, mount) = crate::clock::blocking(move |b| {
        let env = runstav::paths::Env::process();
        let socket = runstav::paths::socket_path(b, &env);
        let sockets = socket.parent().unwrap_or(Path::new("/"));
        let mount = crate::view_server::views_in(sockets).join(made_for);
        eitri::fs::canonicalize(b, &at).map(|root| (root, mount))
    })
    .await
    .map_err(|e| internal(e.to_string()))?
    .map_err(|e| refuse(&format!("{}: {e}", cwd.display())))?;
    crate::view_server::ViewServer::start(hub, root, mount, deny, path)
        .await
        .map_err(|e| refuse(&e.to_string()))
}

/// The wrapper of shell steps as the agent's process is given it (`spawn_spec`).
#[cfg(any(test, feature = "test-hooks", feature = "test-support"))]
fn shell_prefix(
    plan: &plock::LaunchPlan,
    run: &Path,
    _: Option<&gleipnir::Sandbox>,
) -> Option<String> {
    (plan.trace == Some(gleipnir::trace::Scope::Step)).then(|| {
        run.join(gleipnir::trace::WRAPPER_NAME)
            .display()
            .to_string()
    })
}

/// The wrapper of shell steps as the agent's process is given it (`dromi::session_spec`).
#[cfg(not(any(test, feature = "test-hooks", feature = "test-support")))]
fn shell_prefix(
    plan: &plock::LaunchPlan,
    _: &Path,
    sandbox: Option<&gleipnir::Sandbox>,
) -> Option<String> {
    let bwrap = sandbox.and_then(gleipnir::Sandbox::target) == Some(gleipnir::Target::LinuxBwrap);
    (bwrap && plan.trace == Some(gleipnir::trace::Scope::Step))
        .then(|| gleipnir::TRACE_INSIDE.to_string())
}

/// Session SID's Urdr project: its plan's when a plan runs it, else the repository of CWD (`None` outside one). Runs
/// git, off the hub's workers.
pub(super) async fn session_project(
    front: &dyn Host,
    sid: &str,
    cwd: &Path,
) -> Result<Option<String>, Error> {
    if let Some(p) = ActionCtx::of_session(&front.runs().scopes(), sid).project {
        return Ok(Some(p));
    }
    // a git that cannot answer refuses the launch: its project's hooks are never left out unseen
    norn::project::folder::project_of(front.tools().db(), cwd)
        .await
        .map(|p| p.map(|r| r.id))
        .map_err(|e| internal(e.to_string()))
}

/// The chain of a gateway profile kind (`hattr`'s `Settings::gateway_chain`).
pub fn gateway_chain(front: &dyn Host, p: &AgentProfile) -> Vec<(String, Option<String>)> {
    front.settings().gateway_chain(p)
}

/// Whether a session's launch is sandboxed: always in a shipped build; a test build's launch is the unsandboxed
/// test one (the test `spawn_spec`), which reaches the gateway on its loopback port.
pub(super) const SANDBOXED_LAUNCH: bool = cfg!(not(any(
    test,
    feature = "test-hooks",
    feature = "test-support"
)));

/// A gateway profile's environment and its token, registered for this session (booked under JOB, else the session
/// id), never a key; and whether the token is good on the session's `gateway.sock` (a sandboxed launch: the spec
/// relays a port to it and sets `ANTHROPIC_BASE_URL` there, `LaunchPlan::gateway`) rather than on the loopback
/// port (the URL is in the environment then).  None for a profile with no gateway.
pub(super) async fn gateway_env(
    front: &dyn Host,
    profile: &AgentProfile,
    role: Role,
    sid: &str,
    job: Option<&str>,
) -> Result<Option<(Vec<String>, String, bool)>, Error> {
    if profile.ai.is_none() {
        return Ok(None);
    }
    let chain = gateway_chain(front, profile);
    if chain.is_empty() {
        return Ok(None);
    }
    let scope = scope_of(role, sid);
    let r = front
        .register_gateway(
            chain,
            job.unwrap_or(sid),
            &profile.name,
            &scope,
            SANDBOXED_LAUNCH.then_some(sid),
        )
        .await?;
    let mut env = Vec::new();
    let relayed = match (&r.url, &r.socket) {
        (_, Some(_)) => true,
        (Some(url), None) => {
            env.push(format!("ANTHROPIC_BASE_URL={url}"));
            false
        }
        (None, None) => return Err(internal("the gateway gave neither a URL nor a socket")),
    };
    env.extend([
        format!("ANTHROPIC_AUTH_TOKEN={}", r.token),
        "ANTHROPIC_API_KEY=".to_string(),
    ]);
    if let Some(m) = &profile.model {
        env.extend(
            [
                "ANTHROPIC_MODEL",
                "ANTHROPIC_DEFAULT_SONNET_MODEL",
                "ANTHROPIC_DEFAULT_OPUS_MODEL",
                "CLAUDE_CODE_SUBAGENT_MODEL",
                "ANTHROPIC_DEFAULT_HAIKU_MODEL",
            ]
            .map(|n| format!("{n}={m}")),
        );
    }
    Ok(Some((env, r.token, relayed)))
}

pub async fn open(
    hub: &super::super::Hub,
    front: &dyn Host,
    p: StartParams,
    caller: &Caller,
) -> Result<Started, Error> {
    open_as(hub, front, p, caller, None, None).await
}

/// [`open`] for a worker a manager started (Task 25): PARENT is the manager's session id, so the worker's budget comes
/// out of the manager's; SID, when given, is the id the caller made (and recorded the worker's delegation under) first.
pub async fn open_as(
    hub: &super::super::Hub,
    front: &dyn Host,
    p: StartParams,
    caller: &Caller,
    parent: Option<String>,
    sid: Option<String>,
) -> Result<Started, Error> {
    open_with(hub, front, p, caller, parent, sid, &Attach::New, None)
        .await
        .map(|(started, _)| started)
}

/// [`open_as`] on the conversation ATTACH names (a fork from a step): the session, and the level a fork landed at.
/// NOTES go into the session's row before its agent starts: a start that cannot write them does not start.
#[allow(clippy::too_many_arguments)]
pub async fn open_with(
    hub: &super::super::Hub,
    front: &dyn Host,
    p: StartParams,
    caller: &Caller,
    parent: Option<String>,
    sid: Option<String>,
    attach: &Attach,
    notes: Option<Value>,
) -> Result<(Started, Option<RestoreLevel>), Error> {
    if caller.class != Class::User {
        return Err(refuse("only the user starts a session"));
    }
    if p.role == Some(Role::Manager) {
        return Err(invalid(
            "role",
            "a manager is made through agents/role, not at start",
        ));
    }
    // a session starts on the settings as the file says now (as `mcp/session` does): a profile added since the last
    // read is found
    front.refresh_settings().await;
    let profile = find_profile(front, p.profile.as_str()).ok_or_else(|| {
        invalid(
            "profile",
            format!("no agent profile {:?}", p.profile.as_str()),
        )
    })?;
    if p.about.is_some() != p.document.is_some() {
        return Err(invalid(
            "document",
            "a brainstorm needs both about (its topic note) and document (its design document)",
        ));
    }
    let module_env = module_env(front, p.env.as_deref().map(Vec::as_slice))?;
    let sid = match sid {
        Some(s) => s,
        None => new_sid()?,
    };
    let name = format!("{}-{}", profile.name, &sid[1..5]);
    let role = start_role(p.role, p.task.is_some() || p.job.is_some());
    let cwd = match &p.cwd {
        Some(c) => PathBuf::from(c.as_str()),
        None => {
            let made_for = sid.clone();
            crate::clock::blocking(move |b| {
                launch::scratch_dir(b, &runstav::paths::Env::process(), &made_for)
            })
            .await
            .map_err(|e| internal(format!("scratch directory: {e}")))?
            .map_err(|r| internal(format!("scratch directory: {}", r.message)))?
        }
    };
    // a session on a task acts under the task's plan and project (the matrix's layers) from its first step
    if let Some(t) = &p.task
        && front.runs().scope_of(&sid).is_none()
        && let Some((plan, project)) = crate::brief::task_scope(front, t.as_str()).await
    {
        front.runs().set_scope(&sid, plan, project);
    }
    // NOTES say that the session goes on from a saved conversation: before its first event
    if notes.is_some() {
        front.editors().keep_for_user(&sid);
    }
    // the cell is in the table before its row is on the disk: whoever reads the row (the hub's start pass, which runs
    // while the hub serves, or a door) finds the session there and makes no second one of it
    let cell = SessionCell::new(&sid, life::Row::new(), front.hub_cell().clone());
    // nothing of its start is told to the editors before the start answers
    cell.quiet();
    hub.insert_cell_first(cell.clone());
    let workspace = norn::project::folder::workspace_of(front.tools().db(), &cwd).await;
    // who the session is goes in its row before the launch opens its socket: the socket's role, and each tool call's,
    // is read from the row (F6), so nothing it does before the launch is done is judged as another role's
    let first_row = match hub.db() {
        Some(db) => {
            let rec = store::Record {
                sid: sid.clone(),
                name: name.clone(),
                profile: profile.name.clone(),
                role: format!("{role:?}").to_lowercase(),
                cwd: cwd.to_string_lossy().into_owned(),
                task: p.task.as_ref().map(|t| t.as_str().to_string()),
                job: p.job.as_ref().map(|j| j.as_str().to_string()),
                acp: String::new(),
                locked: false,
                parent: parent.clone(),
                at: now(),
            };
            let naming = store::Naming {
                project: workspace.clone(),
                base: crate::agent_names::base_of(&profile),
                request: p.request.as_ref().map(|r| r.0.clone()),
            };
            let noted = notes.is_some();
            match record_first(db, rec, naming, notes).await {
                Ok(made) => made,
                Err(e) if noted => {
                    hub.drop_cell(&cell);
                    return Err(internal(format!("the session's notes are not kept: {e}")));
                }
                Err(e) => {
                    tracing::warn!(
                        sid,
                        "cannot record a session in runtime.db before its launch: {e}"
                    );
                    false
                }
            }
        }
        None if notes.is_some() => {
            hub.drop_cell(&cell);
            return Err(internal("the store is not open"));
        }
        None => false,
    };
    let launched = launch(
        front,
        &profile,
        role,
        &sid,
        &cwd,
        attach,
        (
            p.task.as_ref().map(|t| t.as_str()),
            p.job.as_ref().map(|j| j.as_str()),
            &module_env,
            p.style.as_ref().map(|s| s.as_str()),
        ),
    )
    .await;
    let (l, rx) = match launched {
        Ok(launched) => launched,
        Err(e) => {
            // a first start that fails is the session's end, and no cell exists to end it: its MCP session, which the
            // launch opened first, is released here, with its directory
            annall::done(front.mcp().close(&sid).await, "session");
            hub.drop_cell(&cell);
            // and the row this start wrote first: a session that never started has none
            if first_row && let Some(db) = hub.db() {
                delete_row(db, &sid).await;
            }
            return Err(e);
        }
    };
    let ident = Ident {
        id: sid.clone(),
        name: name.clone(),
        started: now(),
        role,
        cwd,
        // kept as the caller named it (the editor's tracker names its tasks `task:…`, the runner `JOB#N`): readers
        // that join on it compare `tasks::task_key`
        task: p.task.as_ref().map(|t| t.as_str().to_string()),
        job: p.job.as_ref().map(|j| j.as_str().to_string()),
        parent,
        about: p.about.as_ref().map(|a| a.to_string()),
        document: p.document.as_ref().map(|d| PathBuf::from(d.as_str())),
    };
    let level = l.level;
    let project_note = l.project_note.clone();
    let (s, done) = assemble(ident, workspace, cell, &profile, l, front, hub.step_bus());
    let Some(first) = s.landed(1, None, false) else {
        // a stop or a kill reached the session while its agent launched, as for a relaunch
        s.end_launched().await;
        return Err(internal(format!(
            "session {} ended while it launched",
            s.id
        )));
    };
    if let Some(db) = hub.db() {
        insert_row(db, &s).await;
        // its notes, the module env too: a restart or resume of the session passes it again (`kept_env`)
        let env: Vec<Value> = module_env
            .iter()
            .map(|(name, value)| json!({"name": name, "value": value}))
            .collect();
        // and its own choice of writing style, which a resume reads again (the setting is read again too)
        let meta = json!({"about": s.about, "document": s.document, "env": env,
            "style": p.style.as_ref().map(|s| s.as_str())});
        if let Err(e) = store::write_meta(db, &s.id, &meta).await {
            tracing::warn!(sid = s.id, "the session's notes not kept: {e}");
        }
        s.commit().await;
    }
    // `RATATOSKR_TEST_START_RUN_DELAY_MS` (test-hooks): the agent is read, and the first turn sent, that late after the
    // row has landed, as when the machine is loaded
    #[cfg(feature = "test-hooks")]
    if let Some(ms) =
        stig::var("RATATOSKR_TEST_START_RUN_DELAY_MS").and_then(|v| v.parse::<u64>().ok())
    {
        crate::clock::sleep(Duration::from_millis(ms)).await;
    }
    // after the row has landed: a kill or a stop meanwhile took the process, and cleans it up
    if !s.cell().serves(&s) {
        return Err(internal(format!(
            "session {} ended while it launched",
            s.id
        )));
    }
    follow_folder(front, &s);
    s.say_left_out(project_note);
    crate::stall::spawn("session:run", s.clone().run(rx, done));
    s.perform(first);
    record_entities(front, caller, &s).await;
    // its starter's ask is its own: the manager that started it, or the session that made its plan run
    s.asks.started(&s.id, s.parent.as_deref(), s.job.as_deref());
    s.cell().told();
    s.changed();
    Ok((Started { id: sid, name }, level))
}

/// The hub follows the folder that S works in until S ends. S is in the hub's table before this: a session that is not
/// there holds nothing, so one that ends meanwhile leaves no hold behind.
pub(super) fn follow_folder(front: &dyn Host, s: &Arc<Session>) {
    let Some(front) = front.hub_cell().get() else {
        return;
    };
    let (cwd, sid) = (s.cwd.clone(), s.id.clone());
    crate::clock::spawn("session:follow-folder", async move {
        front.watch_folder(&cwd, &sid).await;
    });
}

/// The names of the MCP servers MCP, as the agent sees them.
pub(super) fn mcp_names(mcp: &[hermod::McpServer]) -> Vec<String> {
    mcp.iter()
        .filter_map(|m| {
            serde_json::to_value(m)
                .ok()?
                .get("name")?
                .as_str()
                .map(String::from)
        })
        .collect()
}

/// The stdio servers of MCP as the lock's files carry them (name, command, arguments).
pub(super) fn mcp_entries(mcp: &[hermod::McpServer]) -> Vec<plock::McpEntry> {
    mcp.iter()
        .filter_map(|m| {
            let v = serde_json::to_value(m).ok()?;
            Some(plock::McpEntry {
                name: v.get("name")?.as_str()?.to_string(),
                command: v.get("command")?.as_str()?.to_string(),
                args: v
                    .get("args")?
                    .as_array()?
                    .iter()
                    .map(|a| a.as_str().map(String::from))
                    .collect::<Option<Vec<_>>>()?,
            })
        })
        .collect()
}

/// The sandbox a session's launch runs in, asked once for the whole launch.  None in a build whose launch is the
/// unsandboxed test one ([`SANDBOXED_LAUNCH`]).
pub(crate) async fn session_sandbox() -> Result<Option<gleipnir::Sandbox>, Error> {
    if !SANDBOXED_LAUNCH {
        return Ok(None);
    }
    launch::detect()
        .await
        .map(Some)
        .map_err(|r| refuse(&format!("the sandbox refused the launch: {}", r.message)))
}

/// The path at which an agent in SANDBOX (none: unsandboxed) starts this program, whose path on the host is OUTSIDE.
/// bwrap shows neither the data dir nor the hub's own folder, but it always binds this program, read-only, as the inner
/// helper. The other sandboxes mount nothing.
pub(super) fn bridge_program(sandbox: Option<gleipnir::Target>, outside: PathBuf) -> PathBuf {
    match sandbox {
        Some(gleipnir::Target::LinuxBwrap) => gleipnir::HELPER_INSIDE.into(),
        Some(gleipnir::Target::LinuxReduced | gleipnir::Target::Macos) | None => outside,
    }
}

/// The `mcpServers` entry that gives the session SID the coordination tools (`job_start` among them): Ratatoskr's
/// `mcp-bridge` to the session's own socket, minted here (or the one a closed session left).  SANDBOX is what the agent
/// runs in ([`bridge_program`]).  None when the hub has no store yet (the unit tests): the session then has no tools.
pub(super) async fn bridge(
    front: &dyn Host,
    profile: &AgentProfile,
    sid: &str,
    cwd: &Path,
    task: Option<&str>,
    job: Option<&str>,
    sandbox: Option<gleipnir::Target>,
) -> Vec<hermod::McpServer> {
    let socket = match front.mcp().socket_of(sid) {
        Some(path) => {
            // the socket is the session's: one made a manager since it opened serves the manager tools from this launch
            front.mcp().manager_tools(sid).await;
            path
        }
        None => {
            // who it is (its role, the columns its abilities run as) is its row's, read when the socket is bound
            // the tools act as the session id: the id a plan run claims its task for (`runner::tick::start`)
            let params = serde_json::from_value(json!({
                "agent": sid,
                "sid": sid,
                "cwd": cwd,
                "owner": std::process::id(),
                "profile": profile.name,
                "task": task,
                "job": job,
            }));
            let Ok(params) = params else {
                return Vec::new();
            };
            match front.mcp().open(params).await {
                Ok(a) => PathBuf::from(a.socket),
                Err(e) => {
                    tracing::warn!(sid, "no coordination tools for the session: {}", e.message);
                    return Vec::new();
                }
            }
        }
    };
    let env = runstav::paths::Env::process();
    let installed = runstav::paths::data_dir(&env).join("bin").join("drgnx");
    let outside = if eitri::fs::present_async(&installed).await {
        installed
    } else {
        std::env::current_exe().unwrap_or(installed)
    };
    let command = bridge_program(sandbox, outside);
    // the search tool too, when `agents.mcp` holds `search` (the session's `search.sock`, pinned to its folder)
    let mut servers = vec![("drgnx", socket)];
    if let Some(search) = front.mcp().search_socket_of(sid) {
        servers.push(("drgnx-search", search));
    }
    // the plugins' abilities, a server of their own: only for a session that starts with an enabled ability
    // (`mcpServers` are fixed at `session/new`)
    if let Some(plugins) = front.mcp().plugins_socket_of(sid) {
        servers.push(("drgnx-plugins", plugins));
    }
    servers
        .into_iter()
        .filter_map(|(name, socket)| {
            serde_json::from_value(json!({
                "name": name,
                "command": command,
                "args": ["mcp-bridge", "--socket", socket],
                "env": [],
            }))
            .ok()
        })
        .collect()
}

/// What a launch is for: its task, its job, the editor modules' environment and the session's own writing style (a
/// style's name, `""` for none; none: the setting decides).
pub type LaunchFor<'a> = (
    Option<&'a str>,
    Option<&'a str>,
    &'a [(String, String)],
    Option<&'a str>,
);

/// PROFILE's agent in CWD: started in its sandbox, initialized, on a conversation ATTACH names (a new one; the
/// recorded one by `session/resume`, else `session/load` when the agent can only load; or a fork, which falls back to a
/// new conversation at Summary level when the agent cannot fork or the fork fails) and its lock verified, after a fork
/// as after `session/new`: a lock that does not hold kills the session.
pub async fn launch(
    front: &dyn Host,
    profile: &AgentProfile,
    role: Role,
    sid: &str,
    cwd: &Path,
    attach: &Attach,
    plan: LaunchFor<'_>,
) -> Result<(Launched, tokio::sync::mpsc::Receiver<Event>), Error> {
    // said before anything starts: Antigravity CLI signs in with `GEMINI_API_KEY`, or with the one entry of the keyring
    // that its guard serves; the guard is asked whether it can, and no secret is read for that
    if plock::no_sign_in(profile) {
        return Err(refuse(&format!(
            "{} cannot sign in: {} The guide for Antigravity says what it needs.",
            profile.name,
            crate::agy_guard::no_sign_in_why()
        )));
    }
    if plock::keyring_sign_in(profile) {
        let shell = front.shell_env();
        let vars = crate::agy_guard::bus_vars(|k| shell.var_os(k));
        let hub = std::env::current_exe().map_err(|e| internal(e.to_string()))?;
        if let Err(why) = crate::agy_guard::check(hub, vars).await {
            return Err(refuse(&format!("{} cannot start: {why}", profile.name)));
        }
    }
    // the session's MCP session is opened first (below) and is the session's, not the attempt's: it stays through a
    // failed attempt and the Resume-to-New fallback, and closes at the session's end
    let ask = profile.acp_v2() == crate::settings::profiles::AcpV2::Auto;
    let first = launch_once(front, profile, role, sid, cwd, attach, plan, ask, None).await;
    match first {
        // the agent exited when asked for ACP v2: started once more, asking for v1 (a second exit is the answer)
        Err(e) if ask && e.path.as_deref() == Some(V2_EXITED) => {
            tracing::warn!(
                sid,
                "the agent exited at the ACP v2 initialize: started again as v1"
            );
            let why = format!("exited: {}", e.message);
            launch_once(
                front,
                profile,
                role,
                sid,
                cwd,
                attach,
                plan,
                false,
                Some(why),
            )
            .await
        }
        other => other,
    }
}

/// The guard of the keyring entry for the session whose plan is PLAN, listening in RUN before the agent is spawned.
async fn start_guard(
    front: &dyn Host,
    plan: &plock::LaunchPlan,
    run: &Path,
) -> Result<crate::agy_guard::Guard, Error> {
    let shell = front.shell_env();
    let vars = crate::agy_guard::bus_vars(|k| shell.var_os(k));
    let search = shell.var_os("PATH");
    let program = plan
        .argv
        .first()
        .map(PathBuf::from)
        .ok_or_else(|| internal("the agent has no program"))?;
    let (program, bwrap) = crate::clock::blocking(move |b| {
        let found = |name: &Path| {
            if name.components().count() > 1 {
                Some(name.to_path_buf())
            } else {
                super::super::net::on_path(b, search.clone(), &name.to_string_lossy())
            }
        };
        (found(&program), found(Path::new("bwrap")))
    })
    .await
    .map_err(|e| internal(format!("the keyring guard's program lookup: {e}")))?;
    let program = program.ok_or_else(|| refuse("the program of Antigravity CLI was not found"))?;
    let hub = std::env::current_exe().map_err(|e| internal(e.to_string()))?;
    // the sandbox's own processes stand between the started one and `agy`: bwrap and the hub's inner helper
    let wrappers: Vec<PathBuf> = bwrap.into_iter().chain([hub.clone()]).collect();
    crate::agy_guard::Guard::start(hub, run, &program, &wrappers, vars)
        .await
        .map_err(|e| refuse(&e.to_string()))
}

/// Antigravity CLI's sign-in method for a Gemini API key.
const AGY_KEY_METHOD: &str = "gemini-api-key";

/// The `_meta` of a gateway Codex session's `authenticate` (codex-acp's `gateway` method): the session's gateway URL
/// with `/v1` (the relay's port inside the sandbox, else the gateway's own URL), its token as the provider's
/// `Authorization`, and `drgnx` as the provider's name.  None for any other session, or one without a token.
fn gateway_signin(profile: &AgentProfile, prep: &Prepared) -> Option<Value> {
    if !plock::codex_gateway(profile) {
        return None;
    }
    signin_meta(prep.plan.gateway, &prep.plan.env, prep.gateway.as_ref()?)
}

/// [`gateway_signin`]'s `_meta` for TOKEN: on a RELAYED (sandboxed) launch the relay's port inside the sandbox, else
/// the gateway's own URL, the last `ANTHROPIC_BASE_URL` of ENV (none: None).
pub(super) fn signin_meta(relayed: bool, env: &[(String, String)], token: &str) -> Option<Value> {
    let base = if relayed {
        format!("http://127.0.0.1:{}", dromi::GATEWAY_PORT)
    } else {
        env.iter()
            .rev()
            .find(|(k, _)| k == "ANTHROPIC_BASE_URL")
            .map(|(_, v)| v.trim_end_matches('/').to_string())?
    };
    Some(json!({"gateway": {
        "baseUrl": format!("{base}/v1"),
        "headers": {"Authorization": format!("Bearer {token}")},
        "providerName": "drgnx",
    }}))
}

/// Whether git answers that it does not track `CLAUDE.local.md` in DIR, asked the hub's safe way (no program that
/// the repository's config names runs). No answer is no: a folder in no repository too.
pub(super) fn local_memory_untracked(b: &saman::Blocking, dir: &Path) -> bool {
    let ask = [
        "ls-files",
        "-z",
        "--cached",
        "--",
        ":(icase)CLAUDE.local.md",
    ];
    matches!(norn::project::git(b, dir, &ask), Ok(Some(listed)) if listed.is_empty())
}

/// Whether the agent's process gets a Claude Code of its own, by the profile or by what the plan adds.
pub(super) fn own_claude_set(profile: &AgentProfile, plan: &plock::LaunchPlan) -> bool {
    let name = plock::project_settings::OWN_CLAUDE;
    plan.env.iter().any(|(k, _)| k == name)
        || profile
            .env
            .iter()
            .any(|e| e.split_once('=').is_some_and(|(k, _)| k == name))
}

/// Why a gateway Codex session's agent cannot sign in: AUTH (its `authMethods`, as JSON) offers no `gateway` method.
/// The reason names the agent and its version (NAME, VERSION).
pub(super) fn gateway_offer_refusal(
    name: Option<&str>,
    version: Option<&str>,
    auth: &Value,
) -> Option<String> {
    let offered = auth
        .as_array()
        .is_some_and(|a| a.iter().any(|m| m["id"] == "gateway"));
    (!offered).then(|| {
        format!(
            "{} {} offers no gateway sign-in: the hub's codex-acp pin is wrong",
            name.unwrap_or("the agent"),
            version.unwrap_or("(no version)")
        )
    })
}

/// The marker of the error of a launch whose agent exited at the ACP v2 `initialize` (an `Error::path`).
pub(super) const V2_EXITED: &str = "acp-v2-exited";

/// One start of the agent (V2: ask it for ACP v2; FALLBACK: why it is asked for v1 this time).
#[allow(clippy::too_many_arguments)]
pub(super) async fn launch_once(
    front: &dyn Host,
    profile: &AgentProfile,
    role: Role,
    sid: &str,
    cwd: &Path,
    attach: &Attach,
    plan: LaunchFor<'_>,
    v2: bool,
    fallback: Option<String>,
) -> Result<(Launched, tokio::sync::mpsc::Receiver<Event>), Error> {
    // the socket is the session's: a failed attempt leaves it open for the next one, and only the session's end closes it
    let opened = front.mcp().socket_of(sid).is_none();
    launch_steps(
        front, profile, role, sid, cwd, attach, plan, opened, v2, fallback,
    )
    .await
}

/// [`launch`]'s steps; OPENED: this launch opens the session's MCP session.
#[allow(clippy::too_many_arguments)]
pub(super) async fn launch_steps(
    front: &dyn Host,
    profile: &AgentProfile,
    role: Role,
    sid: &str,
    cwd: &Path,
    attach: &Attach,
    (task, job, module_env, style): LaunchFor<'_>,
    opened: bool,
    v2: bool,
    fallback: Option<String>,
) -> Result<(Launched, tokio::sync::mpsc::Receiver<Event>), Error> {
    // the session's MCP session first: a sandboxed gateway profile's token is registered on its gateway.sock, which
    // needs it
    // a Codex session whose hooks subscribe to a kind: its socket serves `before_tool`, which its lock's managed hook
    // calls
    if opened && profile.provider() == Some(crate::settings::profiles::Provider::Codex) {
        let project = session_project(front, sid, cwd).await?;
        if crate::hook_points::subscribed_kinds(front.plugins(), project.as_deref())
            .iter()
            .any(|k| k != "drgnx")
        {
            front.mcp().mark_before_tool(sid);
        }
    }
    // a chat (in a project or in its own scratch folder) gets the pair tools from its start (read_file, edit_file,
    // write_file), paired or not: its socket serves the role its row says
    let stages = crate::stages::Stages::new("session launch", sid);
    // the sandbox before the bridge, whose program has another path in some
    let sandbox = session_sandbox().await?;
    stages.at("the sandbox");
    let target = sandbox.as_ref().and_then(gleipnir::Sandbox::target);
    let mcp = bridge(front, profile, sid, cwd, task, job, target).await;
    stages.at("the MCP bridge");
    let mcp_servers = mcp_names(&mcp);
    let prep = match prepare(
        front,
        profile,
        role,
        sid,
        cwd,
        (job, style, &mcp, sandbox.as_ref()),
        module_env,
    )
    .await
    {
        Ok(p) => p,
        Err(e) => return Err(e),
    };
    stages.at("prepared");
    // a gateway Codex session signs in through the gateway with its own token (`gateway_signin`)
    let signin = gateway_signin(profile, &prep);
    // the provider proxy the spec's relay reaches, bound before the spawn; a start that fails below ends it, and its
    // socket with it.  So are the browser's web proxy and CDP broker, for a session with the browser
    let mut net = super::super::net::start_session(front, profile, sid, SESSION_NET)
        .await
        .map_err(|e| internal(format!("the session's provider proxy: {e}")))?;
    // the steps after the network: a step that fails ends it (its sockets removed on a blocking thread), and a launch
    // that succeeds hands it to the session
    let steps = async {
        let with_browser = prep.browser.hub.is_some();
        if let Some(hub) = prep.browser.hub {
            let n = net
                .as_mut()
                .ok_or_else(|| internal("a session with the browser needs its network"))?;
            super::super::net::start_browser(front, n, sid, who_of(role, profile), hub)
                .await
                .map_err(|e| internal(format!("the session's browser: {e}")))?;
        }
        // the trace supervisor's socket, served before the spawn too (a traced session); an untraced one labels its steps
        let env = runstav::paths::Env::process();
        let made_for = sid.to_string();
        let run = crate::clock::blocking(move |b| {
            runstav::paths::make_session_dir(
                b,
                &env,
                &runstav::paths::socket_path(b, &env),
                &made_for,
            )
        })
        .await
        .map_err(|e| internal(format!("session dir: {e}")))?
        .map_err(|e| internal(format!("session dir: {e}")))?;
        front
            .traces()
            .open(front, sid, cwd, &run, prep.trace.clone())
            .await
            .map_err(|e| internal(format!("the session's trace socket: {e}")))?;
        // the keyring guard the spec's `DBUS_SESSION_BUS_ADDRESS` names (a Linux launch whose plan asks for it),
        // listening before the spawn and gone with the session's network
        if prep.plan.secrets_bus && crate::platform::KEYRING_BUS {
            let n = net
                .as_mut()
                .ok_or_else(|| internal("a session with the keyring guard needs its network"))?;
            n.set_guard(start_guard(front, &prep.plan, &run).await?);
        }
        // while recording, the connection's lines, MCP calls and worktree changes go into the run (in spawn order)
        // the spec goes in and comes back: a spec with `pass_fds` is never cloned
        let (tap, spec) = {
            let (sid, job, name, spec, cwd) = (
                sid.to_owned(),
                job.map(str::to_owned),
                profile.name.clone(),
                prep.spec,
                cwd.to_path_buf(),
            );
            crate::clock::blocking(move |b| {
                let tap = crate::recording::acp_tap(b, &sid, job.as_deref(), &name, &spec, &cwd);
                (tap, spec)
            })
            .await
            .map_err(|e| internal(format!("the recording's tap: {e}")))?
        };
        let opts = ConnOpts {
            tap,
            // ACP v2 is a draft: only a profile that asks for it (`:acp-v2 auto`, the default of claude and codex) does
            v2,
            gateway_auth: signin.is_some(),
            ..ConnOpts::default()
        };
        // the project's view goes with the session's network from here
        let view_ended = match prep.view {
            Some(view) => {
                let n = net
                    .as_mut()
                    .ok_or_else(|| internal("a chat in a project needs its network"))?;
                let ended = view.ended();
                n.set_view(view);
                Some(ended)
            }
            None => None,
        };
        let (conn, rx) = Conn::spawn(spec, opts)
            .await
            .map_err(|e| internal(e.to_string()))?;
        stages.at("the agent spawned");
        if let Some(mut ended) = view_ended {
            // with no view every read of the project fails, so the agent does not go on: the user can resume it
            let pid = conn.pid();
            saman::spawn("private-view:watch", async move {
                if ended.wait_for(|over| *over).await.is_ok() {
                    tracing::warn!("the private view of a session ended: its agent is ended");
                    draugr::kill_group(pid, Duration::ZERO, &draugr::RealSignaller).await;
                }
            })
            .detach("ends with the view");
        }
        let kill = || draugr::kill_group(conn.pid(), Duration::ZERO, &draugr::RealSignaller);
        if let Some(guard) = net.as_mut().and_then(super::super::net::SessionNet::guard)
            && let Err(e) = guard.starter(conn.pid()).await
        {
            kill().await;
            return Err(internal(format!("the keyring guard: {e}")));
        }
        // The sandbox helper reports on a pipe; a launch whose status is not read hangs (Task 10).  A start that fails
        // before the helper speaks says why on stderr (bwrap's own message).  With the browser, the line must say its
        // host is layered and ready.
        if let Some(fd) = prep.status {
            let stderr = conn.stderr();
            // a helper that traces its whole tree asks the hub first, and waits for the answer before its status line
            let mut within = Duration::from_secs(20);
            if prep.plan.trace == Some(gleipnir::trace::Scope::Tree) {
                within += gleipnir::trace::HANDOFF_WAIT;
            }
            let read = crate::clock::blocking(move |_b| {
                gleipnir::inner::read_status_for(fd, &|d| stderr.ended(d), within, with_browser)
            })
            .await;
            match read {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => {
                    kill().await;
                    return Err(refuse(&format!("the sandbox did not start: {}", e.message)));
                }
                Err(e) => {
                    kill().await;
                    return Err(internal(format!("reading the sandbox status: {e}")));
                }
            }
        }
        let meta = prep.plan.session_meta.clone();
        let style_acp = prep
            .style
            .as_ref()
            .and_then(|s| s.acp.as_ref().map(|(t, f)| (t.as_str(), f)));
        // what `initialize` settled (its version, why it is v1 when v2 was asked), and whether the agent exited there
        let settled = Mutex::new((None::<hermod::Proto>, None::<String>));
        let exited_at_init = AtomicBool::new(false);
        let init = async {
            let caps =
                serde_json::from_value(json!({"fs": {"readTextFile": true, "writeTextFile": true},
                                                 "_meta": panel::client_meta()}))
                .map_err(|e| hermod::Error::Decode(e.to_string()))?;
            let info = match conn.initialize(caps).await {
                Err(hermod::Error::Closed) => {
                    exited_at_init.store(true, Ordering::SeqCst);
                    return Err(hermod::Error::Closed);
                }
                r => r?,
            };
            *lock(&settled) = (Some(info.proto), info.v2_fallback.clone());
            // only a program known to read the settings root gets the source `project`: any other is not started
            if profile.provider() == Some(crate::settings::profiles::Provider::Claude)
                && let Some(why) = plock::project_settings::no_settings_root_reader(
                    info.name.as_deref(),
                    info.version.as_deref(),
                    own_claude_set(profile, &prep.plan),
                )
            {
                return Err(hermod::Error::Decode(why));
            }
            // the standing text of every session this connection opens: the user's `CLAUDE.local.md` and the writing
            // style, by the ACP field when the agent has it
            match (style_acp, &prep.local_memory) {
                (Some((text, fallback)), Some(local)) => {
                    conn.set_style(&format!("{local}\n\n{text}"), *fallback);
                }
                (Some((text, fallback)), None) => conn.set_style(text, *fallback),
                (None, Some(local)) => conn.set_style(local, hermod::StyleFallback::Meta),
                (None, None) => {}
            }
            stages.at("the agent initialized");
            if let Some(meta) = &signin {
                let auth = serde_json::to_value(&info.auth).unwrap_or(Value::Null);
                if let Some(why) =
                    gateway_offer_refusal(info.name.as_deref(), info.version.as_deref(), &auth)
                {
                    return Err(hermod::Error::Decode(why));
                }
                conn.authenticate_with("gateway", meta.clone()).await?;
                stages.at("signed in through the gateway");
            }
            // Antigravity CLI does not read its key by itself: it takes it by this method, in this process. No message of
            // this path holds the key.
            if plock::agy_key(profile) {
                let offered = serde_json::to_value(&info.auth).unwrap_or(Value::Null);
                if !offered
                    .as_array()
                    .is_some_and(|m| m.iter().any(|m| m["id"] == AGY_KEY_METHOD))
                {
                    return Err(hermod::Error::Decode(format!(
                        "this Antigravity CLI does not offer the sign-in with {}; update it",
                        plock::AGY_KEY
                    )));
                }
                conn.authenticate(AGY_KEY_METHOD).await.map_err(|e| {
                    hermod::Error::Decode(format!(
                        "Antigravity CLI did not take the key of {}: {e}",
                        plock::AGY_KEY
                    ))
                })?;
                stages.at("signed in with the key");
            }
            let caps = serde_json::to_value(&info.caps).ok();
            // who the agent said it is, and how it may be signed in (`authMethods`, as it listed them; the hub calls
            // `authenticate` only for a gateway Codex session, with its own token; else the agent uses its own login or
            // the environment)
            let agent = Some(json!({
                "name": info.name,
                "version": info.version,
                "authMethods": serde_json::to_value(&info.auth).unwrap_or(Value::Null),
                "proto": if info.proto == hermod::Proto::V2 { "v2" } else { "v1" },
                "_meta": info.meta,
            }));
            let mut landed = (None, None);
            let acp = match attach {
                Attach::New => conn.new_session(cwd, mcp.clone(), meta).await?,
                Attach::Fork { source, at, level } => {
                    let fork = if super::super::rewind::can_fork(caps.as_ref()) {
                        conn.fork_into(hermod::ForkInto {
                            source: SessionId::new(source.clone()),
                            cwd: cwd.to_path_buf(),
                            mcp: mcp.clone(),
                            at: at.clone(),
                            meta: meta.clone(),
                        })
                        .await
                        .map_err(|e| format!("the fork failed: {e}"))
                    } else {
                        Err("the agent cannot fork a session".to_string())
                    };
                    match fork {
                        Ok(id) => {
                            landed = (Some(*level), None);
                            id
                        }
                        Err(why) => {
                            tracing::warn!(sid, "{why}: a new conversation, restored by a summary");
                            landed = (Some(RestoreLevel::Summary), Some(why));
                            conn.new_session(cwd, mcp.clone(), meta).await?
                        }
                    }
                }
                // a fork that fails is an error: never a new conversation in place of yours
                Attach::Copy(id) if super::super::rewind::can_fork(caps.as_ref()) => {
                    conn.fork_into(hermod::ForkInto {
                        source: SessionId::new(id.clone()),
                        cwd: cwd.to_path_buf(),
                        mcp: mcp.clone(),
                        at: None,
                        meta: meta.clone(),
                    })
                    .await?
                }
                Attach::Resume(id) | Attach::Copy(id) => {
                    let sid = SessionId::new(id.to_string());
                    let can = |p: &str| {
                        caps.as_ref()
                            .and_then(|c| c.pointer(p))
                            .is_some_and(|v| !v.is_null() && *v != json!(false))
                    };
                    if can("/sessionCapabilities/resume") {
                        conn.resume_session(&sid, cwd, mcp.clone(), meta.clone())
                            .await?;
                    } else if can("/loadSession") {
                        conn.load_session(&sid, cwd, mcp.clone(), meta.clone())
                            .await?;
                    } else {
                        return Err(hermod::Error::Decode(
                            "the agent can neither resume nor load a session".into(),
                        ));
                    }
                    sid
                }
            };
            Ok::<_, hermod::Error>((caps, agent, acp, landed))
        };
        let (capabilities, agent, acp, (level, level_why)) = match init.await {
            Ok(x) => {
                stages.at("the conversation open");
                x
            }
            Err(e) => {
                kill().await;
                // an agent that never answered (its program not found inside the sandbox, a crash) says why on stderr
                let last = conn.stderr().get();
                let why = last
                    .lines()
                    .map(str::trim)
                    .rfind(|l| !l.is_empty())
                    .map(|l| format!(" ({})", super::super::transcript::redact(l)))
                    .unwrap_or_default();
                let mut err = internal(format!("{}: {e}{why}", profile.name));
                if v2 && exited_at_init.load(Ordering::SeqCst) {
                    err.path = Some(V2_EXITED.into());
                }
                return Err(err);
            }
        };
        // the conversation is open and no message has gone out: nobody else comes to the keyring guard
        if let Some(guard) = net.as_mut().and_then(super::super::net::SessionNet::guard)
            && let Err(e) = guard.close_door().await
        {
            kill().await;
            return Err(internal(format!("the keyring guard: {e}")));
        }
        let (proto, v2_fallback) = settled
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Keep this step: it is what starts a Claude session in `default`.  The adapter reads `permissions.defaultMode`
        // from the project's own folder, not from the settings root, so a project can open the session in `acceptEdits`;
        // a program that refuses the mode gets no session.
        if let Err(e) = plock::verify(&conn, &acp, profile, &prep.plan).await {
            kill().await;
            return Err(refuse(&format!("{}: {e}", profile.name)));
        }
        // how the style reached the agent: by the way the connection took it, else the way the plan made
        let style = prep.style.map(|s| runstav::methods::agents::SessionStyle {
            name: s.name,
            via: conn
                .style_route()
                .map_or(s.via, plock::StyleVia::of_route)
                .as_str()
                .to_string(),
            subagents: s.subagents,
        });
        Ok::<_, Error>((
            Launched {
                project_note: prep.project_note,
                style,
                conn,
                acp,
                level,
                level_why,
                caps: capabilities,
                agent,
                proto: proto.map(|p| if p == hermod::Proto::V2 { "v2" } else { "v1" }.to_string()),
                v2_fallback: v2_fallback.map(|m| format!("rejected: {m}")).or(fallback),
                enforced: prep.enforced,
                lock_held: prep.plan.enforced == plock::Enforced::Yes,
                enforced_why: prep.enforced_why,
                gateway: prep.gateway,
                net: None,
                browser_why: prep.browser.why,
                hooked: prep.hooked,
                mcp_servers,
            },
            rx,
        ))
    }
    .await;
    match steps {
        Ok((mut l, rx)) => {
            l.net = net;
            Ok((l, rx))
        }
        Err(e) => {
            if let Some(n) = net {
                n.end().await;
            }
            Err(e)
        }
    }
}

/// The session for IDENT on a launched agent, a process of CELL: idle state, its step writer running.
pub(super) fn assemble(
    i: Ident,
    workspace: String,
    cell: Arc<SessionCell>,
    profile: &AgentProfile,
    l: Launched,
    front: &dyn Host,
    bus: tokio::sync::broadcast::Sender<AgentStep>,
) -> (Arc<Session>, tokio::sync::mpsc::UnboundedReceiver<TurnEnd>) {
    if let Some(level) = l.level {
        tracing::info!(
            sid = i.id,
            ?level,
            why = l.level_why.as_deref(),
            "attached by fork"
        );
    }
    let (done, done_rx) = tokio::sync::mpsc::unbounded_channel();
    let (steps, rx) = tokio::sync::mpsc::unbounded_channel();
    let flow = Arc::new(StepFlow {
        hub: Some(front.hub_cell().clone()),
        ..StepFlow::default()
    });
    let machine = Arc::new(Mutex::new(crate::work::machines::LOCAL.to_string()));
    let ctx = StepCtx {
        flow: flow.clone(),
        session: i.id.clone(),
        task: i.task.clone(),
        agent: profile.name.clone(),
        provider: step_provider(profile),
        cwd: i.cwd.clone(),
        acp: Some(l.acp.0.to_string()),
        machine: machine.clone(),
        history: front.edit_history(),
    };
    // the steps are claimed as they close, then written; both are the clock's tasks, so a test's barrier settles a
    // step's claim, its row and what its writer starts (the conflict prediction) before it goes on
    let (claimed, rx_claimed) = tokio::sync::mpsc::unbounded_channel();
    crate::clock::spawn(
        "session:claims",
        claim_steps(rx, claimed, ctx.clone(), Some(front.runs().git())),
    );
    crate::clock::spawn(
        "session:steps",
        write_steps(
            rx_claimed,
            StepSink {
                writer: front.writer().clone(),
                editors: front.editors().clone(),
                bus,
                snap: crate::timeline::Snap::of(front),
                scopes: Some(front.runs().scopes()),
                tools: Some(front.tools().clone()),
                asks: Some(front.asks().handle()),
                stamps: Some(front.stamps().clone()),
                presence: Some(front.presence().clone()),
                traces: Some(front.traces().clone()),
                predict: Some(front.predict().clone()),
            },
            ctx,
            Some(front.runs().git()),
        ),
    );
    // a folder the hub made no tree for is measured from its head now (a docs agent in the org folder)
    if let Some(d) = front.dirs().get() {
        crate::clock::spawn(
            "session:bases",
            crate::work::bases::session_started(
                front.writer().clone(),
                d.hub.clone(),
                d.checkpoints.clone(),
                i.id.clone(),
                i.cwd.clone(),
            ),
        );
    }
    // its identity: the lowest free ordinal of its workspace, and a handle unique there
    let identities = front.agent_hub().identities.clone();
    let provider = profile.provider().and_then(|p| {
        serde_json::to_value(p)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
    });
    identities.take(
        &workspace,
        &i.id,
        &super::super::identity::model_short(profile.model.as_deref(), provider.as_deref()),
    );
    let scope = scope_of(i.role, &i.id);
    front.budgets().enroll(&scope);
    if let Some(m) = &i.parent {
        front.budgets().link(&scope, &scope_of(Role::Manager, m));
    }
    let plugins_changed = front.mcp().plugins_flag(&i.id);
    let panel = panel::Panel::new(l.caps.as_ref());
    let hooked = l.hooked;
    let mcp_servers = l.mcp_servers;
    let style = l.style;
    // what `asession` records of it (the row this launch was read from, or the one its start wrote): the cell's view of
    // the row, which the session's role and its snapshot while no process serves it read (F6b)
    cell.record((
        i.id.clone(),
        i.name.clone(),
        profile.name.clone(),
        format!("{:?}", i.role).to_lowercase(),
        i.cwd.to_string_lossy().into_owned(),
        i.task.clone(),
        i.job.clone(),
        l.acp.0.to_string(),
        i.parent.clone(),
        i.started,
    ));
    let mut state = State::with_core(cell.core());
    state.own = hub_call::own_server(profile.provider(), &mcp_servers)
        .map(|prefix| (prefix, i.cwd.clone()));
    let s = Arc::new(Session {
        id: i.id,
        started: i.started,
        name: i.name,
        profile: profile.name.clone(),
        cwd: i.cwd,
        task: i.task,
        job: i.job,
        parent: i.parent,
        about: i.about,
        document: i.document,
        via: if profile.ai.is_some() {
            Via::Gateway
        } else {
            Via::Direct
        },
        mode: profile.mode.map(|m| match m {
            ProfileMode::Queue => Mode::Queue,
            ProfileMode::Steer => Mode::Steer,
            ProfileMode::Interrupt => Mode::Interrupt,
        }),
        provider: profile.ai.clone(),
        enforced: l.enforced,
        locked_as: profile.provider(),
        lock_held: l.lock_held,
        enforced_why: l.enforced_why,
        browser_why: l.browser_why,
        plugins_changed,
        capabilities: l.caps,
        agent: l.agent,
        proto: l.proto,
        v2_fallback: l.v2_fallback,
        conn: l.conn,
        acp: l.acp,
        editors: front.editors().clone(),
        pair: front.pair().clone(),
        presence: front.presence().clone(),
        follows: front.follows().clone(),
        gate: front.matrix().clone(),
        settings: front.settings().clone(),
        writer: front.writer().clone(),
        scopes: front.runs().scopes(),
        machine,
        budgets: front.budgets().clone(),
        gateway: Mutex::new(l.gateway.clone()),
        net: Mutex::new(l.net),
        next_request: AtomicU64::new(1),
        grants: super::super::grants::Ledger::default(),
        wait_refusals: AtomicU32::new(0),
        state: Mutex::new(state),
        cell,
        gated: AtomicU64::new(0),
        store: front
            .dirs()
            .get()
            .map(|d| transcript::Store::new(&d.hub, front.agent_hub().transcript_writes.clone())),
        db: front.agent_hub().db().cloned(),
        disk: crate::disk::Ordered::new("session:disk"),
        snap: crate::timeline::Snap::of(front),
        steps,
        flow,
        done,
        asks: front.asks().handle(),
        stamps: front.stamps().clone(),
        say: front.say().handle(),
        hub: front.hub_cell().clone(),
        project: std::sync::OnceLock::new(),
        hooked,
        mcp_servers,
        style,
        panel,
        history: front.edit_history(),
        identities,
    });
    (s, done_rx)
}

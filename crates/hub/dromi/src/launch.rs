//! Sandboxed launch (Task 10; `docs/develop/gleipnir.md`, "Ratatoskr's side"): `launch::spawn(sb, env, plan, req,
//! browser) -> Launch` for every worker and manager (its worktree writable, the lock's protected paths read-only, the
//! network the matrix's `network` cell grants), `launch::spawn_plain(sb, env, plan, sid, browser)` for a chat with no
//! project (still in Gleipnir: a scratch cwd, provider network only) and `launch::spawn_chat(sb, env, plan, sid,
//! project, browser)` for a chat in a project (the project read-only, its scratch dir writable, provider network only);
//! each with the session's browser when it has one.  [`kind`] picks one.  SB is the sandbox [`detect`] found: the caller
//! asks once for a launch, since what it tells the agent (its MCP bridge's path) holds in that sandbox only.  No code
//! path starts a session unsandboxed: `Unsandboxed` is never granted here, and a host with no sandbox refuses the launch.

//!
//! It lives here, beside the sandbox it launches in, so the jobs (`leidangr`) and the sessions reach it from below;
//! the hub reaches it as `agents::launch`.

use crate as sandbox;
use crate::SessionShape;
use gleipnir::{Refusal, Sandbox};
use las::LaunchPlan;
use runstav::methods::matrix::Role;
use runstav::paths::{self, Env};
use std::path::{Path, PathBuf};

// the sandbox's tier check, the Network cell, and the scratch dir are the crate's own
pub use crate::{NetCell, detect, pick, scratch_dir, scratch_path};
use crate::{refusal, setup_at as setup};

/// What a worker's or manager's launch asks of the sandbox.
#[derive(Debug, Clone)]
pub struct SandboxReq {
    pub sid: String,
    pub worktree: PathBuf,
    pub read: Vec<PathBuf>,
    pub net: NetCell,
    pub role: Role,
}

/// A launch ready to spawn: the `draugr::Spec`, and the helper's status pipe (read end) and known layers.  The caller
/// reads the status line (`gleipnir::inner::read_status_for`, with `browser`) after spawning: a launch whose status is
/// not read is not known to have started inside the sandbox, so the session must be killed when it fails.  A launch
/// with the browser holds the hub's end of the browser host's socketpair (the host's end is in the spec's fds).
#[derive(Debug)]
pub struct Launch {
    pub spec: draugr::Spec,
    pub status: Option<std::os::fd::OwnedFd>,
    pub layers: Option<gleipnir::LayersReport>,
    /// The hub's end of the browser host's socketpair: a launch with the browser only.
    pub browser: Option<std::os::unix::net::UnixStream>,
}

/// A worker or manager session's launch: its worktree is the only project path it can write.  A `Role::Chat` is
/// refused (a chat has no worktree: [`spawn_plain`] or [`spawn_chat`]).
/// SB is the sandbox it runs in ([`detect`]).  ENV is the hub's environment with the login shell's variables applied
/// (`ShellEnv::paths_env`).  BROWSER is the session's browser, when it has one.
pub async fn spawn(
    sb: &Sandbox,
    env: &Env,
    plan: &LaunchPlan,
    req: &SandboxReq,
    browser: Option<sandbox::BrowserShape>,
    resume: Option<crate::Grant>,
) -> Result<Launch, Refusal> {
    if req.role == Role::Chat {
        return Err(refusal(
            "a chat has no worktree: use spawn_plain or spawn_chat",
        ));
    }
    let (plan, req) = (plan.clone(), req.clone());
    let (plan, mut shape) = on_fs(move |b| Ok(worktree_launch(b, &plan, &req))).await?;
    shape.browser = browser;
    shape.resume = resume;
    launch_with(sb, env, &plan, &shape).await.map(with_stdin)
}

/// F, the part of a launch that reads and writes files (the git folders, the session dir, the spec), on the blocking
/// `FS` class: never on the caller's runtime thread.
async fn on_fs<T: Send + 'static>(
    f: impl FnOnce(&saman::Blocking) -> Result<T, Refusal> + Send + 'static,
) -> Result<T, Refusal> {
    saman::blocking::FS
        .run("dromi-launch", f)
        .await
        .unwrap_or_else(|e| Err(refusal(&format!("the launch's file step did not run: {e}"))))
}

/// An agent session's launch: the hub speaks ACP on the agent's stdin and stdout, so its stdin is a pipe, not the
/// `/dev/null` a job gets (`sandbox::to_draugr`).
pub fn with_stdin(mut launch: Launch) -> Launch {
    launch.spec.stdin_null = false;
    launch
}

/// The plan and shape of a worker's or manager's launch: its worktree writable, and the hooks and config of the git
/// folder inside it pinned read-only next to the lock's protected paths ([`sandbox::git_access`]).  The user's
/// repository is never writable: a plan run's or a manager worker's tree is a snapshot with a `.git` of its own.
pub fn worktree_launch(
    b: &saman::Blocking,
    plan: &LaunchPlan,
    req: &SandboxReq,
) -> (LaunchPlan, SessionShape) {
    let mut plan = plan.clone();
    plan.protected_ro
        .extend(sandbox::git_access(b, &req.worktree));
    let write = vec![req.worktree.clone()];
    let shape = SessionShape {
        sid: req.sid.clone(),
        cwd: req.worktree.clone(),
        write,
        read: req.read.clone(),
        net: req.net,
        sockets: vec![],
        browser: None,
        resume: None,
        view: None,
    };
    (plan, shape)
}

/// A chat with no project, still in Gleipnir: its cwd is a scratch dir of its own (`scratch_dir`), nothing of the
/// project or the home is bound beyond the CLI's own login dir, and only the provider's network is reachable.
pub async fn spawn_plain(
    sb: &Sandbox,
    env: &Env,
    plan: &LaunchPlan,
    sid: &str,
    browser: Option<sandbox::BrowserShape>,
    resume: Option<crate::Grant>,
) -> Result<Launch, Refusal> {
    // the scratch dir is made on the FS class, never this task's thread
    let (made_in, made_for) = (env.clone(), sid.to_string());
    let scratch = saman::blocking::FS
        .run("dromi-scratch", move |b| {
            scratch_dir(b, &made_in, &made_for)
        })
        .await
        .map_err(|e| refusal(&format!("the scratch dir: {e}")))??;
    let shape = SessionShape {
        sid: sid.to_string(),
        cwd: scratch.clone(),
        write: vec![scratch],
        read: vec![],
        net: NetCell::ProviderOnly,
        sockets: vec![],
        browser,
        resume,
        view: None,
    };
    launch_with(sb, env, plan, &shape).await.map(with_stdin)
}

/// A chat in a project (design §4.2: project-scoped, read access per the matrix): [`chat_launch`]'s shape.
pub async fn spawn_chat(
    sb: &Sandbox,
    env: &Env,
    plan: &LaunchPlan,
    sid: &str,
    (project, view): (&Path, Option<PathBuf>),
    browser: Option<sandbox::BrowserShape>,
    resume: Option<crate::Grant>,
) -> Result<Launch, Refusal> {
    let (env2, plan, sid, project) = (
        env.clone(),
        plan.clone(),
        sid.to_owned(),
        project.to_path_buf(),
    );
    let (plan, mut shape) = on_fs(move |b| chat_launch(b, &env2, &plan, &sid, &project)).await?;
    shape.view = view;
    shape.browser = browser;
    shape.resume = resume;
    launch_with(sb, env, &plan, &shape).await.map(with_stdin)
}

/// The plan and shape of a chat in PROJECT: the project (as its true name: the editor's `default-directory` ends in a
/// slash, and a link would be refused) is its cwd and read-only, its scratch dir (`scratch_dir`) the only writable
/// path beside the CLI's login dir, and only the provider's network is reachable.  Nothing in the project can be
/// written, so its git folder's hooks and config are out of reach as well; the lock's protected paths are not pinned
/// (they are read-only with the rest), so nothing is made in the user's project and a linked `.envrc` is no refusal.
/// A linked worktree's (or a submodule's) git folders outside the project are read-only too ([`outside_git_dirs`]), so
/// `git log` and `git diff` work in it; they are never writable.
pub fn chat_launch(
    b: &saman::Blocking,
    env: &Env,
    plan: &LaunchPlan,
    sid: &str,
    project: &Path,
) -> Result<(LaunchPlan, SessionShape), Refusal> {
    let dir = sandbox::true_name(b, project)
        .filter(|p| eitri::fs::is_dir(b, p))
        .ok_or_else(|| setup(project, "the chat's project is not a folder"))?;
    let scratch = scratch_dir(b, env, sid)?;
    let mut plan = plan.clone();
    plan.protected_ro.clear();
    let mut read = vec![dir.clone()];
    read.extend(outside_git_dirs(b, &dir)?);
    let shape = SessionShape {
        sid: sid.to_string(),
        cwd: dir,
        write: vec![scratch],
        read,
        net: NetCell::ProviderOnly,
        sockets: vec![],
        browser: None,
        resume: None,
        view: None,
    };
    Ok((plan, shape))
}

/// The home of the agent program of the extension ID, a shelf id, made private: `<data>/agent-homes/ID`. The one place
/// that a session of it may write besides its scratch folder.
pub fn agent_home(b: &saman::Blocking, env: &Env, id: &str) -> std::io::Result<PathBuf> {
    let homes = paths::data_dir(env).join(las::AGENT_HOMES);
    let home = homes.join(id);
    paths::private_dir(b, &homes)?;
    paths::private_dir(b, &home)?;
    Ok(home)
}

/// The git folders PROJECT's git needs that lie outside it, as true names (`sandbox::git_dirs`): a linked worktree's
/// or a submodule's `.git` is a file naming its own folder, and that folder's `commondir` the common one (the objects,
/// refs and config).  The common folder is given, and the own one when it is not inside it.  A plain checkout (`.git`
/// a folder) or no `.git` needs none.  A `.git` file whose folders do not resolve is refused: the chat's git would read
/// nothing, and a path that is not its true name is never bound.
pub fn outside_git_dirs(b: &saman::Blocking, project: &Path) -> Result<Vec<PathBuf>, Refusal> {
    let dot = project.join(".git");
    if !eitri::fs::symlink_metadata(b, &dot).is_ok_and(|m| m.is_file()) {
        return Ok(vec![]);
    }
    let g = sandbox::git_dirs(b, project)
        .ok_or_else(|| setup(&dot, "names a git folder that does not resolve"))?;
    let mut out: Vec<PathBuf> = Vec::new();
    for d in [g.common, g.gitdir] {
        if !d.starts_with(project) && !out.iter().any(|o| d.starts_with(o)) {
            out.push(d);
        }
    }
    Ok(out)
}

/// Which launch a session gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// [`spawn_plain`]: a chat in its own scratch dir.
    Plain,
    /// [`spawn_chat`]: a chat in a project.
    Chat,
    /// [`spawn`]: a worker or manager in its worktree.
    Worktree,
}

/// The launch of a session in ROLE working in CWD, whose scratch dir is SCRATCH.
pub fn kind(role: Role, cwd: &Path, scratch: &Path) -> Kind {
    if cwd == scratch {
        Kind::Plain
    } else if role == Role::Chat {
        Kind::Chat
    } else {
        Kind::Worktree
    }
}

/// Validate and prepare `shape` for `plan` on this host, in the sandbox [`detect`] finds.  Nothing is spawned.
pub async fn launch(env: &Env, plan: &LaunchPlan, shape: &SessionShape) -> Result<Launch, Refusal> {
    launch_with(&detect().await?, env, plan, shape).await
}

/// [`launch`] in SB, the sandbox [`detect`] found for it.
async fn launch_with(
    sb: &Sandbox,
    env: &Env,
    plan: &LaunchPlan,
    shape: &SessionShape,
) -> Result<Launch, Refusal> {
    let shape = with_replay_dirs(shape, spegill::replay_dirs().as_ref());
    let (sb, env, plan) = (sb.clone(), env.clone(), plan.clone());
    on_fs(move |b| launch_on(b, &env, &sb, &plan, &shape)).await
}

/// SHAPE with a replay's directories added (the recording and the replayer's directory readable, its scratch directory
/// writable): the replayed agent runs in the same sandbox as the live one did.  No replay: SHAPE as it is.
pub fn with_replay_dirs(shape: &SessionShape, dirs: Option<&spegill::ReplayDirs>) -> SessionShape {
    let mut s = shape.clone();
    if let Some(d) = dirs {
        s.read.extend(d.read.iter().cloned());
        s.write.extend(d.write.iter().cloned());
    }
    s
}

/// [`launch`] on a chosen sandbox.  The spec makes the session dir (`sandbox::session_spec`): a launch that is refused
/// removes it again when it was not there before.  A shape with the browser makes the browser host's socketpair: the
/// host's end goes to the sandbox (`Sandbox::prepare`), the hub's end into the [`Launch`]; a refusal closes both.
pub fn launch_on(
    b: &saman::Blocking,
    env: &Env,
    sb: &Sandbox,
    plan: &LaunchPlan,
    shape: &SessionShape,
) -> Result<Launch, Refusal> {
    let target = sb
        .target()
        .ok_or_else(|| refusal("no sandbox backend here"))?;
    let new_dir = paths::session_dir(env, &paths::socket_path(b, env), &shape.sid)
        .ok()
        .filter(|d| eitri::fs::symlink_metadata(b, d).is_err());
    let launched = launch_in(b, env, sb, target, plan, shape);
    if launched.is_err()
        && let Some(d) = new_dir
    {
        // empty, as it was just made; one that something filled since is left
        annall::done(eitri::fs::remove_dir(b, d), "std::fs::remove_dir");
    }
    launched
}

/// What of the hub's closed folders this one session is given.
pub(crate) fn open_for(
    b: &saman::Blocking,
    ctx: &mut sandbox::Context,
    env: &Env,
    shape: &SessionShape,
) {
    // the view's folder lies beside the sessions' folders, which the sandbox otherwise never gets
    if let Some(views) = shape.view.as_deref().and_then(Path::parent) {
        ctx.open_inside_closed.push(views.to_path_buf());
    }
    // the session's own kept folder lies in the hub's
    let kept = sandbox::kept_dir(&runstav::paths::state_dir(env).join("hub"), &shape.sid);
    if let Some(kept) = sandbox::true_name(b, &kept) {
        ctx.open_inside_closed.push(kept);
    }
}

fn launch_in(
    b: &saman::Blocking,
    env: &Env,
    sb: &Sandbox,
    target: gleipnir::Target,
    plan: &LaunchPlan,
    shape: &SessionShape,
) -> Result<Launch, Refusal> {
    let mut ctx = sandbox::context(b, env);
    open_for(b, &mut ctx, env, shape);
    let scratch = scratch_dir(b, env, &shape.sid)?;
    let on = sandbox::On {
        b,
        tier: sb.tier(),
        target,
    };
    let built = sandbox::session_spec(b, on, env, &ctx, plan, shape, &scratch)?;
    let valid = gleipnir::validate(b, built.spec, &ctx, target)?;
    // the program by the path the spec showed it at; its arguments as the plan has them
    let command = std::iter::once(built.program.as_os_str())
        .chain(plan.argv.iter().skip(1).map(|a| a.as_os_str()))
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let (hub, host) = match &shape.browser {
        Some(_) => {
            let (hub, host) = std::os::unix::net::UnixStream::pair()
                .map_err(|e| refusal(&format!("the browser's socketpair: {e}")))?;
            (Some(hub), Some(std::os::fd::OwnedFd::from(host)))
        }
        None => (None, None),
    };
    let prepared = sb.prepare(b, valid, command, host)?;
    Ok(Launch {
        spec: sandbox::to_draugr(prepared.invocation),
        status: prepared.status,
        layers: prepared.layers,
        browser: hub,
    })
}

#[cfg(test)]
mod tests;

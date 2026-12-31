//! What the debugger's method handlers ask of the hub ([`Host`]).  The hub implements it on its front; the debugger
//! never names the front, the sessions or the permissions matrix.
//!
//! **A refusal is never a start.**  [`Host::gate`] is the hub's decision: an `Err` of it, or an answer that never comes,
//! leaves the call undone.  [`Host::sealed_start`] is the one call here that starts a program for a bisect, and it
//! starts it sealed or not at all.

use crate::Terminals;
use crate::marks::Lines;
use crate::wire;
use hattr::host::Boxed;
use runstav::methods::matrix::Action;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A sealed job to start: an agent's sandbox, `tree` its only writable folder.
pub struct SealedSpec {
    /// Keys the sandbox's own folders: letters, digits, `-` and `_`.
    pub label: String,
    pub tree: PathBuf,
    pub argv: Vec<String>,
    pub timebox_s: u64,
    /// The job's name in the job list.
    pub name: String,
}

/// A sealed job that started.
pub struct SealedJob {
    pub id: String,
    /// The job's exit code at its end; an error when the end was missed or the hub stops.
    pub end: Boxed<'static, villa::Result<Option<i32>>>,
}

/// One agent step of a branch's trunk: a state of a bisect.
pub struct AgentStep {
    /// The take's place in the edit history.
    pub index: usize,
    /// When, in seconds since the epoch.
    pub at: f64,
    pub session: String,
    pub step: Option<String>,
    pub decision: Option<String>,
    /// Each file of the trunk after the step, with its text.
    pub texts: Vec<(String, String)>,
}

/// The folder's branch and the edit history's agent steps on it (it blocks).
pub trait History: Send + Sync {
    /// The branch ROOT's `HEAD` names; none for a detached head.
    fn branch(&self, b: &saman::Blocking, root: &Path) -> Option<String>;
    /// The agent steps of BRANCH's trunk in ROOT's repository after the take AFTER and after SINCE (seconds); none without an edit history.
    fn steps(
        &self,
        b: &saman::Blocking,
        root: &Path,
        branch: &str,
        after: Option<usize>,
        since: f64,
    ) -> villa::Result<Vec<AgentStep>>;
}

/// A debug job's start ([`Host::debug_job`]).
#[derive(Clone, Debug)]
pub struct DebugJobAsk {
    /// The worktree.
    pub root: String,
    /// The stage of its project file that builds what is debugged.
    pub stage: String,
    /// The adapter's command line inside the job.
    pub adapter: Vec<String>,
    /// The socket of the session, on which the hub listens.
    pub socket: std::path::PathBuf,
}

/// What the debugger's handlers ask of the hub.
pub trait Host: hattr::host::Base + 'static {
    /// The debug state of this hub.
    fn debug(&self) -> &wire::Hub;
    /// The permissions matrix's answer to session SID's debugger tool OP, ACTION with ARGS: `Ok` only when it is
    /// allowed now.
    fn gate<'a>(
        &'a self,
        sid: &'a str,
        op: &'static str,
        action: Action,
        args: &'a Value,
    ) -> Boxed<'a, villa::Result<()>>;
    /// The editors, as the debugger's events go to them.
    fn sink(&self) -> Arc<dyn kall::Sink>;
    /// The environment of the user's shell.
    fn shell_env(&self) -> &stofn::shell_env::ShellEnv;
    /// The hub's stop tree.
    fn tree(&self) -> &saman::tree::Tree;
    /// Hrafn's parsers.
    fn parsers(&self) -> Arc<hrafn::chunk::Parsers>;
    /// The writer of the coordination store: the runs' records.
    fn writer(&self) -> vitni::coord::Writer;
    /// Whether the store is open.
    fn store_open(&self) -> bool;
    /// The task an agent works on in the folder ROOT.
    fn task_of(&self, root: &str) -> Option<String>;
    /// The hub's checkpoints, with the rule of what their trees must not hold; none before the store is open.
    fn checkpoints(&self) -> Option<eykt::snapshot::Checkpoints>;
    /// The hub's terminals, as `runInTerminal` and a task in a tab use them.
    fn terminals(&self) -> Arc<dyn Terminals>;
    /// Start JOB sealed.  An error starts nothing.
    fn sealed_start<'a>(&'a self, job: SealedSpec) -> Boxed<'a, villa::Result<SealedJob>>;
    /// Stop the job ID.
    fn job_stop<'a>(&'a self, id: &'a str) -> Boxed<'a, ()>;
    /// Start the debug job of ASK for CALLER's session; answers the job. The job's stream comes to ASK's socket, on which
    /// the caller listens already. A hub with no runners refuses.
    fn debug_job<'a>(
        &'a self,
        _caller: &'a stofn::caller::Caller,
        _ask: DebugJobAsk,
    ) -> Boxed<'a, villa::Result<String>> {
        Box::pin(async { Err(villa::Error::unavailable("this hub has no runners")) })
    }
    /// The folder's branch and its agent steps.
    fn history(&self) -> Arc<dyn History>;
    /// The user's deny list, for what an agent reads; none while the hub has none to ask.
    fn deny(&self) -> Option<norn::deny::SharedDeny>;
    /// Whether the folder ROOT is of the project that session SID works in.
    fn same_project<'a>(&'a self, sid: &'a str, root: &'a str) -> Boxed<'a, bool>;
    /// The buffer positions of the lines of the file at PATH.
    fn mirror_lines<'a>(&'a self, path: &'a str) -> Boxed<'a, Option<Lines>>;
    /// The projects ROOTS debug: their sessions get the debugger's tools.
    fn debug_seen<'a>(&'a self, roots: Vec<String>) -> Boxed<'a, ()>;
    /// Whether the folder ROOT is one the user trusted (`drgnx trust`): only there the debugger starts a program. A
    /// list that cannot be read trusts nothing.
    fn trusted<'a>(&'a self, root: &'a Path) -> Boxed<'a, bool>;
}

impl<H: Host + ?Sized> Host for Arc<H> {
    fn debug(&self) -> &wire::Hub {
        (**self).debug()
    }
    fn deny(&self) -> Option<norn::deny::SharedDeny> {
        (**self).deny()
    }
    fn same_project<'a>(&'a self, sid: &'a str, root: &'a str) -> Boxed<'a, bool> {
        (**self).same_project(sid, root)
    }
    fn debug_job<'a>(
        &'a self,
        caller: &'a stofn::caller::Caller,
        ask: DebugJobAsk,
    ) -> Boxed<'a, villa::Result<String>> {
        (**self).debug_job(caller, ask)
    }
    fn gate<'a>(
        &'a self,
        sid: &'a str,
        op: &'static str,
        action: Action,
        args: &'a Value,
    ) -> Boxed<'a, villa::Result<()>> {
        (**self).gate(sid, op, action, args)
    }
    fn sink(&self) -> Arc<dyn kall::Sink> {
        (**self).sink()
    }
    fn shell_env(&self) -> &stofn::shell_env::ShellEnv {
        (**self).shell_env()
    }
    fn tree(&self) -> &saman::tree::Tree {
        (**self).tree()
    }
    fn parsers(&self) -> Arc<hrafn::chunk::Parsers> {
        (**self).parsers()
    }
    fn writer(&self) -> vitni::coord::Writer {
        (**self).writer()
    }
    fn store_open(&self) -> bool {
        (**self).store_open()
    }
    fn checkpoints(&self) -> Option<eykt::snapshot::Checkpoints> {
        (**self).checkpoints()
    }
    fn task_of(&self, root: &str) -> Option<String> {
        (**self).task_of(root)
    }
    fn terminals(&self) -> Arc<dyn Terminals> {
        (**self).terminals()
    }
    fn sealed_start<'a>(&'a self, job: SealedSpec) -> Boxed<'a, villa::Result<SealedJob>> {
        (**self).sealed_start(job)
    }
    fn job_stop<'a>(&'a self, id: &'a str) -> Boxed<'a, ()> {
        (**self).job_stop(id)
    }
    fn history(&self) -> Arc<dyn History> {
        (**self).history()
    }
    fn mirror_lines<'a>(&'a self, path: &'a str) -> Boxed<'a, Option<Lines>> {
        (**self).mirror_lines(path)
    }
    fn trusted<'a>(&'a self, root: &'a Path) -> Boxed<'a, bool> {
        (**self).trusted(root)
    }
    fn debug_seen<'a>(&'a self, roots: Vec<String>) -> Boxed<'a, ()> {
        (**self).debug_seen(roots)
    }
}

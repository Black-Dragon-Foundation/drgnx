//! A session as stjorn's port ([`stjorn::host::AgentSession`]): what the moved crates call on a session.

use crate::session::Session;
use hattr::host::Boxed;
use runstav::methods::agents::{DoParams, SessionStatus, Slice, Snapshot};
use runstav::methods::matrix::Role;
use runstav::wire::Error;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use stjorn::cleared::Out;
use stjorn::host::{AgentSession, NumberedEntry};
use stofn::origin::{HoldSource, Origin};

/// A session the hub holds, as stjorn's port.
struct Held(Arc<Session>);

/// Session S as stjorn's port.
pub fn held(s: Arc<Session>) -> Arc<dyn AgentSession> {
    Arc::new(Held(s))
}

impl Session {
    /// This session as stjorn's port.
    pub fn port(self: &Arc<Self>) -> Arc<dyn AgentSession> {
        held(self.clone())
    }
}

impl AgentSession for Held {
    fn id(&self) -> &str {
        &self.0.id
    }
    fn cwd(&self) -> &Path {
        self.0.cwd()
    }
    fn parent(&self) -> Option<&str> {
        self.0.parent()
    }
    fn status(&self) -> SessionStatus {
        self.0.status()
    }
    fn role(&self) -> Role {
        self.0.role()
    }
    fn who(&self) -> norn::matrix::Who {
        self.0.who()
    }
    fn job_id(&self) -> Option<&str> {
        self.0.job_id()
    }
    fn worktree(&self) -> PathBuf {
        self.0.worktree()
    }
    fn project(&self) -> Option<String> {
        self.0.project()
    }
    fn current_step(&self) -> Option<i64> {
        self.0.current_step()
    }
    fn observe(&self) -> stjorn::supervisor::Obs {
        self.0.observe()
    }
    fn snapshot(&self) -> Snapshot {
        self.0.snapshot()
    }
    fn entries_for(&self, mids: &HashSet<String>, cap: usize) -> Vec<NumberedEntry> {
        let entries = self.0.entries_for(mids, cap);
        entries
            .into_iter()
            .map(|(number, entry)| NumberedEntry { number, entry })
            .collect()
    }
    fn for_an_agent(&self, slice: Slice) -> Boxed<'_, Slice> {
        Box::pin(self.0.for_an_agent(slice))
    }
    fn prompt(&self, text: Out, origin: Origin) -> Result<(), Error> {
        self.0.prompt(text, origin)
    }
    fn prompt_keyed(&self, text: Out, origin: Origin, key: Option<String>) -> Result<(), Error> {
        self.0.prompt_keyed(text, origin, key)
    }
    fn steer_in(&self, text: Out) {
        self.0.steer_in(text);
    }
    fn do_op(&self, p: DoParams) -> Result<bool, Error> {
        self.0.do_op(p)
    }
    fn refuse_wait(&self) -> u32 {
        self.0.refuse_wait()
    }
    fn lift_budget(&self, resume: bool) -> bool {
        self.0.lift_budget(resume)
    }
    fn mark_stalled(&self) {
        self.0.mark_stalled();
    }
    fn drop_pending(&self, source: HoldSource) {
        self.0.drop_pending(source);
    }
    fn hooks_unread(&self, step: &str, why: &str) -> String {
        self.0.hooks_unread(step, why)
    }
    fn hook_note(&self, step: Option<i64>, source: Option<String>, text: String) {
        self.0.hook_note(step, source, text);
    }
    fn hook_site(
        &self,
        at: stjorn::hook_points::At,
    ) -> Boxed<'_, Result<stjorn::hook_points::Site, String>> {
        Box::pin(self.0.hook_site(at))
    }
    fn pair_read(&self, path: String) -> Boxed<'_, Result<String, String>> {
        Box::pin(self.0.pair_read(path))
    }
    fn pair_write(&self, w: verk::pair::PairWrite) -> Boxed<'_, Result<String, String>> {
        Box::pin(self.0.pair_write(w))
    }
    fn conclusion_recorded(&self, conclusion: &str) {
        self.0.conclusion_recorded(conclusion);
    }
    fn is_free(&self) -> bool {
        self.0.is_free()
    }
    fn steps_written(&self) -> Boxed<'_, ()> {
        Box::pin(self.0.steps_written())
    }
    fn open_shell_command(&self) -> Option<String> {
        self.0.open_shell_command()
    }
}

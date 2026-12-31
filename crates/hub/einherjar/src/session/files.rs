//! The session's files: the fence (`fs/read_text_file`, `fs/write_text_file` inside its directory only), pair
//! mode's reads and writes, and the hooks on its own edits.

use super::*;
use stjorn::cleared::Out;

/// Where a path may be read or written: inside the session's directory; a brainstorm writes its document only, and a
/// chat in a project writes nothing (the hub serves `fs/write_text_file` outside the sandbox, which binds the project
/// read-only).  While the user holds the session's wheel it writes nothing at all.
pub struct Fence {
    pub cwd: PathBuf,
    pub document: Option<PathBuf>,
    pub read_only: bool,
    /// The user holds the wheel ([`Fence::held`]).
    pub held: bool,
}

pub(super) fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// P with its longest existing part resolved (symlinks included), the rest as written.
pub(super) fn resolve(b: &saman::Blocking, p: &Path) -> PathBuf {
    let mut cur = normalize(p);
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(mut c) = eitri::fs::canonicalize(b, &cur) {
            for r in rest.iter().rev() {
                c.push(r);
            }
            return c;
        }
        match cur.file_name().map(std::ffi::OsStr::to_owned) {
            Some(n) => {
                rest.push(n);
                cur.pop();
            }
            None => return normalize(p),
        }
    }
}

/// [`resolve`] for an async caller.
pub(super) async fn resolve_async(p: &Path) -> PathBuf {
    let mut cur = normalize(p);
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(mut c) = eitri::fs::canonicalize_async(&cur).await {
            for r in rest.iter().rev() {
                c.push(r);
            }
            return c;
        }
        match cur.file_name().map(std::ffi::OsStr::to_owned) {
            Some(n) => {
                rest.push(n);
                cur.pop();
            }
            None => return normalize(p),
        }
    }
}

impl Fence {
    /// Whether the user holds SESSION's wheel (the turn the take stopped has ended): every write of it is refused,
    /// by this fence and by the pair door alike.
    pub fn held(session: &Session) -> bool {
        matches!(
            lock(&session.state).core().wheel(),
            Some(WheelHold::Held { .. })
        )
    }

    pub(super) fn check(
        &self,
        b: &saman::Blocking,
        path: &str,
        write: bool,
    ) -> Result<PathBuf, String> {
        let p = Path::new(path);
        if !p.is_absolute() {
            return Err(format!("{path}: not an absolute path"));
        }
        if write && self.held {
            return Err(format!("{path}: {}", wheel::HELD));
        }
        let real = resolve(b, p);
        if write && let Some(doc) = &self.document {
            return if real == resolve(b, doc) {
                Ok(real)
            } else {
                Err(format!(
                    "{path}: a brainstorm writes only its design document"
                ))
            };
        }
        if write && self.read_only {
            return Err(format!(
                "{path}: a chat reads its project and writes nothing in it"
            ));
        }
        if real.starts_with(resolve(b, &self.cwd))
            || (!write
                && self
                    .document
                    .as_ref()
                    .is_some_and(|d| real == resolve(b, d)))
        {
            Ok(real)
        } else {
            Err(format!("{path}: outside the session's directory"))
        }
    }
}

/// Whether a session in ROLE (a BRAINSTORM, working in its SCRATCH folder) is a chat in a project, whose `fs/*` calls
/// in the project go to the pair door: every other session keeps the fence and the inline write.
pub(super) fn is_project_chat(role: Role, brainstorm: bool, scratch: bool) -> bool {
    role == Role::Chat && !brainstorm && !scratch
}

/// An ACP `fs/*` request's `path`.
pub(super) fn path_of(req: &Value) -> String {
    req.get("path")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// TEXT from the request's `line` (1-based), at most `limit` lines.
pub(super) fn slice_lines(text: String, req: &Value) -> String {
    let line = req.get("line").and_then(Value::as_u64).unwrap_or(1).max(1) as usize;
    let limit = req.get("limit").and_then(Value::as_u64);
    if line == 1 && limit.is_none() {
        return text;
    }
    let it = text.split_inclusive('\n').skip(line - 1);
    match limit {
        Some(n) => it.take(n as usize).collect(),
        None => it.collect(),
    }
}

/// The answer to an `fs/read_text_file`: GOT's text, or its error.
pub(super) fn answer_read(
    resp: hermod::Responder<ReadTextFileResponse>,
    got: Result<String, String>,
) {
    match got {
        Ok(content) => {
            if let Ok(r) =
                serde_json::from_value::<ReadTextFileResponse>(json!({"content": content}))
            {
                annall::done(resp.respond(r), "session");
            }
        }
        Err(m) => {
            annall::done(resp.fail(-32602, &m), "session");
        }
    }
}

impl Session {
    /// [`Fence::check`] of PATH for an async caller: on the blocking pool.
    pub(super) async fn fenced(&self, path: &str, write: bool) -> Result<PathBuf, String> {
        let fence = self.fence();
        let owned = path.to_string();
        crate::clock::blocking(move |b| fence.check(b, &owned, write))
            .await
            .map_err(|e| format!("{path}: {e}"))?
    }

    /// Whether PATH (from the session's folder) is a file that an agent may read: the user's rules of private files, asked
    /// at each read. While they cannot be asked, nothing is read.
    async fn not_private(&self, path: &str) -> Result<(), String> {
        self.not_private_at(path, self.cwd.join(path)).await
    }

    /// [`Session::not_private`] of the file AT, which the agent named PATH.
    async fn not_private_at(&self, path: &str, at: PathBuf) -> Result<(), String> {
        let Some(hub) = self.hub.get() else {
            return Err(format!("{path}: not read: the deny list cannot be asked"));
        };
        match hub.why_private(at).await {
            Ok(None) => Ok(()),
            Ok(Some(why)) => Err(format!("{path}: {why}, hidden from agents")),
            Err(e) => Err(format!("{path}: not read: {e}")),
        }
    }

    pub(super) async fn read_file(&self, req: &Value) -> Result<String, String> {
        let path = req.get("path").and_then(Value::as_str).unwrap_or("");
        let real = self.fenced(path, false).await?;
        self.not_private(path).await?;
        // and the path that is opened: `fenced` removes `..` by its text, so with a link before it that is another file
        self.not_private_at(path, real.clone()).await?;
        let text = tokio::fs::read_to_string(&real)
            .await
            .map_err(|e| format!("{path}: {e}"))?;
        Ok(slice_lines(text, req))
    }

    /// A chat in a project (not its scratch folder, not a brainstorm): its edits of the checkout go through the pair
    /// door, its own tools see the checkout read-only.
    pub fn project_chat(&self) -> bool {
        is_project_chat(
            self.role(),
            self.document.is_some(),
            self.cwd == launch::scratch_path(&runstav::paths::Env::process(), &self.id),
        )
    }

    /// Whether PATH (absolute) is inside the session's project: a chat's `fs/*` call there goes to the pair door.
    pub(super) async fn in_project(&self, path: &str) -> bool {
        let p = Path::new(path);
        p.is_absolute()
            && resolve_async(p)
                .await
                .starts_with(resolve_async(&self.cwd).await)
    }

    /// The session's matrix cells now.
    pub(super) async fn cells_now(&self) -> Result<norn::matrix::Effective, String> {
        let who = Who {
            role: Some(self.role()),
            agent: Some(self.profile.clone()),
            provider: self.provider.clone(),
        };
        self.gate
            .effective_now(
                &self.settings,
                &self.writer,
                who,
                ActionCtx::of_session(&self.scopes, &self.id),
            )
            .await
            .map_err(|e| format!("the matrix: {e:?}"))
    }

    /// The chat's read of PATH through the pair door (`read_file`, `fs/read_text_file` in the project).
    pub(crate) async fn pair_read(&self, path: String) -> Result<String, String> {
        if !self.project_chat() {
            return Err(
                "read_file is a chat's in a project; read the file with your own tools".into(),
            );
        }
        let eff = self.cells_now().await?;
        self.not_private(&path).await?;
        self.pair
            .read(&self.id, &self.cwd, &eff, &path)
            .await
            .map(|s| s.text)
            .map_err(|r| r.0)
    }

    /// The chat's write W through the pair door (`edit_file`, `write_file`, `fs/write_text_file` in the project).
    pub(crate) async fn pair_write(
        self: &Arc<Self>,
        w: verk::pair::PairWrite,
    ) -> Result<String, String> {
        use crate::pair::door::WriteKind;
        use verk::pair::PairWrite;
        if !self.project_chat() {
            return Err("only a chat in your project edits your checkout through drgnx".into());
        }
        // a write that stops before the door has its own line: the door writes one for each write that reaches it
        let stopped = |way: &'static str| {
            tracing::info!(way, ok = false, "an agent's write before the pair door");
        };
        let eff = self
            .cells_now()
            .await
            .inspect_err(|_| stopped("refused: the matrix cells"))?;
        // an agent with no lock is told so: the door's own words are of the user's matrix, which is not why here
        if self.gate.capped(&self.id) {
            stopped("refused: the agent can only chat");
            return Err(super::permission::CHAT_ONLY.into());
        }
        // the step the write is made in: the editor's change, and the disk's record, carry it into the history
        let step = self.current_step().unwrap_or(0);
        // an open buffer's editor applies the write and names only this session and step: the history keeps the
        // rest of the cause (the task, this turn's conclusion) for its batch
        if let Some(hubs) = self.history.clone() {
            let (cwd, cause) = (self.cwd.clone(), self.write_cause(Some(step)));
            annall::done(
                crate::clock::blocking(move |b| {
                    if let Some(hub) = hubs.of_tree(b, &cwd) {
                        hub.note_cause(cause);
                    }
                })
                .await,
                "the pair write's cause noted",
            );
        }
        let (path, mut kind) = match w {
            PairWrite::Edit { path, old, new } => (path, WriteKind::Edit { old, new }),
            PairWrite::Whole { path, content } => (path, WriteKind::Whole { content }),
        };
        if let Some(front) = self.front() {
            let full = resolve_async(&self.cwd).await.join(&path);
            if let Some((_, why)) = self.write_refusal(&*front, &full).await {
                stopped("refused: a file that no agent writes");
                return Err(why);
            }
        }
        self.pair_after_edit(&path, &mut kind)
            .await
            .inspect_err(|_| stopped("refused: an after-edit hook"))?;
        self.pair
            .write_with(
                &self.id,
                step,
                &self.cwd,
                &eff,
                &path,
                kind,
                self.disk_record(Some(step)),
            )
            .await
            .map_err(|r| r.0)
    }

    /// The after-edit point on a pair write of KIND to PATH, before the door: as for `fs/write_text_file`
    /// ([`Self::write_file`]), a deny refuses the write, a note goes under the step, and a whole write's content may be
    /// changed (the agent is told). An edit's hunk is shown as its diff; its result is the editor's text, so a change
    /// there is a failure of that hook. A path the session may not read is left to the door's own refusal.
    pub(super) async fn pair_after_edit(
        self: &Arc<Self>,
        path: &str,
        kind: &mut crate::pair::door::WriteKind,
    ) -> Result<(), String> {
        use crate::pair::door::WriteKind;
        // the read gate (a chat's fence is read-only, and the door decides the write itself), on the path as the door
        // reads it: relative to the checkout
        let abs = self.cwd.join(path);
        let checked = match abs.to_str() {
            Some(a) => Some(self.fenced(a, false).await),
            None => None,
        };
        let (Some(front), Some(Ok(real))) = (self.front(), checked) else {
            return Ok(());
        };
        let (diff, content) = match &*kind {
            WriteKind::Edit { old, new } => (spor::diff::unified(old, new, 3, None), None),
            WriteKind::Whole { content } => {
                let old = tokio::fs::read_to_string(&real).await.unwrap_or_default();
                let diff = spor::diff::unified(&old, content, 3, None);
                (diff, Some(content.clone()))
            }
        };
        let edit = crate::hook_points::EditInfo {
            path: real,
            diff: Some(diff),
            content,
            step: self.current_step(),
        };
        let out = crate::hook_points::after_edit(&front, &*self.port(), &edit).await;
        self.note_all(&out.annotations);
        if let Some((_, reason)) = crate::hook_points::refusal_of(&out) {
            return Err(crate::hook_points::refusal_message(&reason));
        }
        if let (WriteKind::Whole { content }, Some((new, hook))) =
            (kind, crate::hook_points::changed_content(&out))
        {
            *content = new;
            self.told_of_change(&hook, path).await;
        }
        Ok(())
    }

    /// The record of the agent's write to a file on disk (its `fs/write_text_file`, or a pair write to a file open
    /// nowhere): the agent's operations in its project's history, on its worktree's branch, one record of this session
    /// caused by STEP, made in one step with the rename that puts the bytes in place
    /// ([`crate::history::TreeHistory::on_agent_write`]).  Best effort: a folder that is no git worktree, a path outside
    /// it (a brainstorm's document) or a history that fails leave the write as it is.
    pub(super) fn disk_record(&self, step: Option<i64>) -> Option<crate::pair::disk::Record> {
        let hubs = self.history.clone()?;
        let (cwd, sid) = (self.cwd.clone(), self.id.clone());
        // the cause as it stands at the write's step: a conclusion recorded after it is not its reason
        let cause = self.write_cause(step);
        Some(Box::new(
            move |b: &saman::Blocking,
                  real: &Path,
                  bytes: &[u8],
                  landing: &Arc<crate::history::Landing>| {
                let Some(rel) = real
                    .strip_prefix(resolve(b, &cwd))
                    .ok()
                    .and_then(|r| r.to_str())
                    .filter(|r| !r.is_empty())
                else {
                    return;
                };
                let Some(hub) = hubs.of_tree(b, &cwd) else {
                    return;
                };
                if let Err(e) = hub.on_agent_write(b, rel, bytes, &sid, cause, landing) {
                    tracing::info!(sid, "the agent's write is not in the history: {e}");
                }
            },
        ))
    }

    /// The user's pair toggle ON for this chat: on needs `chat.project-edit` not never; off closes the door at once
    /// and queues a note to the agent, cancelling nothing.
    /// Whether a request for TOOL, which the matrix never allows as ACTION, gets a pairing card instead of a refusal:
    /// a file change (an edit, delete or move; not a shell command, which the pair door cannot make) by a chat in a
    /// project that is not paired yet and whose `chat.project-edit` lets the user pair it.
    pub(super) async fn pair_offered(&self, tool: Option<&Value>, action: Action) -> bool {
        let kind = tool.and_then(|t| t.get("kind")).and_then(Value::as_str);
        if !self.project_chat()
            || action != Action::CodeEdit
            || !matches!(kind, Some("edit" | "delete" | "move"))
        {
            return false;
        }
        let Ok(eff) = self.cells_now().await else {
            return false;
        };
        !self.pair.paired(&self.id, &eff)
            && norn::matrix::decide(&eff, Action::ChatProjectEdit, None)
                != norn::matrix::Verdict::Never
    }

    /// A request for TOOL was refused for WHY with no card: the chat says so, so nothing is refused unseen.
    pub(super) fn refused(self: &Arc<Self>, tool: Option<&Value>, why: &str) {
        // never a tool's name: a program's own name for a tool says nothing to the user
        let what = tool
            .and_then(|t| t.get("title"))
            .and_then(Value::as_str)
            .filter(|t| !t.starts_with("mcp__"))
            .unwrap_or("a step");
        let text = format!("Not allowed: {what}. {}.", why.trim_end_matches('.'));
        {
            let mut st = lock(&self.state);
            let mut rest = Map::new();
            rest.insert("text".into(), json!(text));
            rest.insert("by".into(), json!(super::permission::BY_HUB));
            st.push(EntryType::Error, rest);
        }
        self.changed();
    }

    /// The user said yes on a pairing card: pair mode goes on and the agent is told to make its change again through
    /// the pair door; a pairing the matrix no longer allows is refused where the user sees it.
    pub(super) async fn pair_from_card(self: &Arc<Self>) {
        match self.pair_toggle(true).await {
            Ok(()) => {
                if let Err(e) =
                    self.prompt(Out::fixed(crate::pair::door::ON_NOTE, &[]), Origin::Hub)
                {
                    tracing::warn!(session = %self.id, "pair note not queued: {e:?}");
                }
            }
            Err(e) => self.refused(None, &e.message),
        }
    }

    pub async fn pair_toggle(self: &Arc<Self>, on: bool) -> Result<(), Error> {
        if !self.project_chat() {
            return Err(refuse("pair mode is a chat's in a project"));
        }
        let eff = self.cells_now().await.map_err(|e| refuse(&e))?;
        self.pair
            .toggle(&self.id, on, &eff)
            .map_err(|r| refuse(&r.0))?;
        if !on {
            self.prompt(Out::fixed(crate::pair::door::OFF_NOTE, &[]), Origin::Hub)?;
        }
        self.changed();
        Ok(())
    }

    /// The matrix may have changed: this chat's `chat.project-edit` decided again; one that became never closes its
    /// pair door now ([`crate::pair::door::Door::recheck`]), cancelling nothing.
    pub async fn pair_recheck(self: &Arc<Self>) {
        if !self.project_chat() {
            return;
        }
        let Ok(eff) = self.cells_now().await else {
            return;
        };
        if self.pair.recheck(&self.id, &eff) {
            self.changed();
        }
    }

    /// The agent's `fs/write_text_file`: the after-edit hooks see the content first. A deny refuses the write (-32000),
    /// a change is what gets written (and the agent is told), a note goes under the step. What is written goes to the
    /// project's edit history in one step with the file ([`Self::disk_record`]).
    pub(super) async fn write_file(self: &Arc<Self>, req: &Value) -> Result<(), (i64, String)> {
        let path = req.get("path").and_then(Value::as_str).unwrap_or("");
        let mut content = req
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let real = self.fenced(path, true).await.map_err(|m| (-32602, m))?;
        if let Some(front) = self.front() {
            if let Some((_, why)) = self.write_refusal(&*front, &real).await {
                return Err((-32000, why));
            }
            let old = tokio::fs::read_to_string(&real).await.unwrap_or_default();
            let diff = spor::diff::unified(&old, &content, 3, None);
            let edit = crate::hook_points::EditInfo {
                path: real.clone(),
                diff: Some(diff),
                content: Some(content.clone()),
                step: None,
            };
            let out = crate::hook_points::after_edit(&front, &*self.port(), &edit).await;
            self.note_all(&out.annotations);
            if let Some((_, reason)) = crate::hook_points::refusal_of(&out) {
                return Err((-32000, crate::hook_points::refusal_message(&reason)));
            }
            if let Some((new, hook)) = crate::hook_points::changed_content(&out) {
                content = new;
                self.told_of_change(&hook, path).await;
            }
        }
        // a write past the pair door goes to the disk also behind a file that an editor has open (the editor takes the
        // new text), but never under text that is not saved there: whatever the session is, wherever the file lies
        let open = self.pair.route(&real) != crate::pair::open_set::Route::Disk;
        if open {
            let unsaved = match self.front() {
                Some(front) => front.unsaved_in_editor(real.clone()).await,
                None => true,
            };
            let way = if unsaved {
                "refused: open with text that is not saved, past the pair door"
            } else {
                "to the disk, open in an editor with nothing unsaved"
            };
            tracing::info!(
                way,
                ok = !unsaved,
                "an agent's write to a file that an editor has open"
            );
            if unsaved {
                return Err((
                    -32000,
                    format!(
                        "{path}: the user has text in this file that is not saved: nothing is written under it. Ask \
                         the user to save or to undo it, then write again"
                    ),
                ));
            }
        }
        // the edit steps closed since the last write hold the tree as it is now, before this one (after the hooks:
        // a refused write leaves them for the next)
        let cells = std::mem::take(&mut lock(&self.state).edits);
        if let Some(s) = &self.snap
            && !cells.is_empty()
        {
            s.before_write(&self.id, &self.cwd, cells).await;
        }
        // the edit history records what is written: the content after the hooks' change, never a refused write
        let kept = write_whole(real, content, self.disk_record(self.current_step()))
            .await
            .map_err(|e| (-32602, format!("{path}: {e}")))?;
        if let Some(note) = kept {
            self.told_of_kept(path, &note).await;
        }
        Ok(())
    }

    /// TEXT, which names the file PATH of the session's tree, when the deny list lets it go.
    async fn judged_of_file(&self, front: &dyn Host, path: &str, text: String) -> Option<Out> {
        let roots = stjorn::cleared::roots(front, &self.cwd).await?;
        let facts = stjorn::cleared::Facts {
            files: vec![path.to_owned()],
            roots,
            ..Default::default()
        };
        stjorn::cleared::judged(front, facts, text).await
    }

    /// The agent is told that hook HOOK changed its write of PATH, without the path when the list keeps it.
    async fn told_of_change(self: &Arc<Self>, hook: &str, path: &str) {
        let Some(front) = self.front() else {
            return;
        };
        let text = crate::hook_points::change_notice(hook, path);
        let out = match self.judged_of_file(front.as_ref(), path, text).await {
            Some(out) => out,
            None => Out::fixed(
                "drgnx's hook changed your write; read the file before editing it again",
                &[],
            ),
        };
        self.steer_in(out);
    }

    /// The user and the agent are told that the agent's write of PATH set a text aside: NOTE says where it is.
    async fn told_of_kept(self: &Arc<Self>, path: &str, note: &str) {
        let text = format!("drgnx wrote {path}, and {note}.");
        self.note_all(std::slice::from_ref(&text));
        let Some(front) = self.front() else {
            return;
        };
        let out = match self.judged_of_file(front.as_ref(), path, text).await {
            Some(out) => out,
            None => Out::fixed(
                "drgnx wrote your file, and kept a text that was not in it in another file",
                &[],
            ),
        };
        self.steer_in(out);
    }
    /// The agent is told TEXT, its edit of PATH refused; without the path and the reason when the list keeps them.
    async fn told_of_refusal(self: &Arc<Self>, front: &dyn Host, path: &str, text: String) {
        let out = match self.judged_of_file(front, path, text).await {
            Some(out) => out,
            None => Out::fixed(
                "drgnx refused your last edit: read the state of the file before you go on",
                &[],
            ),
        };
        self.steer_in(out);
    }

    /// NOTE, on what was left out of the project's Claude settings, as a row of the chat: not said when the chat's
    /// last such row says the same.
    pub(super) fn say_left_out(self: &Arc<Self>, note: Option<String>) {
        let Some(note) = note else { return };
        let said = lock(&self.state).say_left_out(&note);
        if said {
            self.changed();
        }
    }

    /// Notes from the hooks, shown in the transcript under the step.
    pub(super) fn note_all(self: &Arc<Self>, notes: &[String]) {
        if notes.is_empty() {
            return;
        }
        {
            let mut st = lock(&self.state);
            for n in notes {
                let mut rest = Map::new();
                rest.insert("text".into(), json!(n));
                st.push(EntryType::Notice, rest);
            }
        }
        self.changed();
    }

    /// An edit the agent made itself just completed: the hooks may only note or deny it. Off the turn, in a task of
    /// its own. A deny is steered to the agent and marks the step refused; the file stays.
    pub(super) fn hook_own_edits(self: &Arc<Self>, update: &Value) {
        if self.front().is_none() {
            return;
        }
        let id = update
            .get("toolCallId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let edits = own_edits_of(update);
        if edits.is_empty() {
            return;
        }
        let me = self.clone();
        crate::clock::spawn("session:after-edit", async move {
            let Some(front) = me.front() else {
                return;
            };
            for (path, diff) in edits {
                let shown = path.display().to_string();
                // the agent's own edit tool wrote the file already, so the step is refused after the fact and the agent
                // is told which tool to use
                let real = resolve_async(&me.cwd.join(&path)).await;
                if let Some((rule, why)) = me.write_refusal(&*front, &real).await {
                    me.mark_refused(&id, rule, &why);
                    let text = format!("drgnx refused your edit of {shown}; {why}");
                    me.told_of_refusal(&*front, &shown, text).await;
                    continue;
                }
                let edit = crate::hook_points::EditInfo {
                    path,
                    diff: Some(diff),
                    content: None,
                    step: None,
                };
                let out = crate::hook_points::after_edit(&front, &*me.port(), &edit).await;
                me.note_all(&out.annotations);
                if let Some((hook, reason)) = crate::hook_points::refusal_of(&out) {
                    me.mark_refused(&id, &hook, &reason);
                    let text = format!(
                        "drgnx refused your edit of {shown}; the hook {hook} said: «{reason}»"
                    );
                    me.told_of_refusal(&*front, &shown, text).await;
                }
            }
        });
    }

    /// The step of TOOL_ID is marked refused by hook HOOK (the timeline and the edits ledger read it).
    /// Why the agent's write of the file at REAL is refused, and by which rule, when it is refused: a mirror is written
    /// from its records only (work tracking §5.0), and a file in this session's overlay by `tx commit` only.
    async fn write_refusal(&self, front: &dyn Host, real: &Path) -> Option<(&'static str, String)> {
        match stjorn::records::adopt::mirror_refusal(front.tools().db(), real).await {
            Ok(Some(why)) => return Some(("mirror", why)),
            Ok(None) => {}
            Err(e) => tracing::info!(sid = self.id, "the mirror check failed: {e}"),
        }
        // a private file is never written by drgnx's own tools either; while the deny list cannot be asked, none is
        match front.why_private(real.to_path_buf()).await {
            Ok(None) => {}
            Ok(Some(why)) => {
                let said = format!("{}: {why}, hidden from agents", real.display());
                return Some(("private", said));
            }
            Err(e) => return Some(("private", format!("{}: not written: {e}", real.display()))),
        }
        let actors = [self.id.clone()];
        match stjorn::records::only::refusal(front, real, &actors).await {
            Ok(Some(why)) => return Some(("records", why)),
            Ok(None) => {}
            Err(e) => tracing::info!(sid = self.id, "the records-folder check failed: {e}"),
        }
        let key = format!("session:{}", self.id);
        front.overlay_holds(&key, real).await.then(|| {
            (
                "overlay",
                format!(
                    "{} is in your overlay: tx op=commit or tx op=discard first, with `paths` of this file only (`tx \
                     op=check` with those `paths` gives the token). A discard drops each unwritten change of the file, \
                     also another agent's: when a change is not yours, wait or ask",
                    real.display()
                ),
            )
        })
    }

    pub(super) fn mark_refused(self: &Arc<Self>, tool_id: &str, hook: &str, reason: &str) {
        {
            let mut st = lock(&self.state);
            if let Some(i) = st.tools.get(tool_id).copied() {
                st.entries[i].rest.insert(
                    "refused_by_hook".into(),
                    json!({"hook": hook, "reason": reason}),
                );
                st.touch(i);
            }
        }
        self.changed();
    }
}

/// The edits of an agent's own edit tool that UPDATE reports done: a `tool_call_update` with status `completed` and a
/// `diff` content item per hunk, as `(the path as reported, the hunk as a unified diff)`.  Any other update has none.
pub(super) fn own_edits_of(update: &Value) -> Vec<(PathBuf, String)> {
    if update.get("sessionUpdate") != Some(&json!("tool_call_update"))
        || update.get("status") != Some(&json!("completed"))
    {
        return Vec::new();
    }
    update
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|c| c.get("type") == Some(&json!("diff")))
        .filter_map(|c| {
            let path = c.get("path")?.as_str()?;
            let new = c.get("newText").and_then(Value::as_str).unwrap_or("");
            let old = c.get("oldText").and_then(Value::as_str).unwrap_or("");
            let diff = spor::diff::unified(old, new, 3, None);
            Some((PathBuf::from(path), diff))
        })
        .collect()
}

/// CONTENT as the whole of the file REAL: written and synced beside it, then renamed over it (its mode and attributes
/// kept), so the file is never seen empty or half written; RECORD gets the rename and makes it one step with the
/// history's record ([`crate::pair::disk::replace`]).  Two faults this shape keeps out: an in-place truncating write,
/// which a claim read as an emptied file, and a record made before the file changed, which a late claim of an earlier
/// step took back (it read the old file), so the lines lost the write that made them and its reason.
/// The answer is what to tell of a text that the write set aside.
pub(super) async fn write_whole(
    real: PathBuf,
    content: String,
    record: Option<crate::pair::disk::Record>,
) -> villa::Result<Option<String>> {
    crate::clock::blocking(move |b| {
        let (Some(parent), Some(name)) = (real.parent(), real.file_name()) else {
            return Err(villa::Error::invalid("the path names no file"));
        };
        let parent = eitri::fs::canonicalize(b, parent)?;
        let make = |_: Option<&[u8]>| Ok(content.into_bytes());
        let done = crate::pair::disk::replace(b, &parent, &parent.join(name), make, record, None)
            .map_err(|r| villa::Error::io(r.0))?;
        let (lost, kept) = done.into_parts();
        if !lost.is_empty() {
            tracing::info!(file = %real.display(), "a write did not keep: {}", lost.join(", "));
        }
        // the rename survives a crash; after the record's step, which no sync holds up
        let note = eitri::safe::kept_note(&kept);
        if let Err(e) = eitri::sync::dir(b, &parent) {
            // the failure is the answer, so it tells of the text set aside too
            return Err(match &note {
                Some(note) => villa::Error::io(format!("{e}; {note}")),
                None => e.into(),
            });
        }
        Ok(note)
    })
    .await?
}

#[cfg(test)]
mod write_tests {
    use super::*;
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;

    /// A reader that has the file open while the agent's write lands sees the whole old file, never a truncated or
    /// half-written one, and the name holds the whole new one; the mode stays and no temporary file is left.
    // test-pattern: D
    #[test]
    fn a_write_replaces_the_file_whole_and_never_truncates_it_in_place() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = dir.path().join("b.txt");
            eitri::fs::write_async(&f, "one\n").await.unwrap();
            eitri::fs::set_permissions_async(&f, std::fs::Permissions::from_mode(0o640))
                .await
                .unwrap();
            let mut reader = eitri::fs::open_async(&f).await.unwrap();
            write_whole(f.clone(), "one\ntwo\n".to_owned(), None)
                .await
                .unwrap();
            let mut old = String::new();
            reader.read_to_string(&mut old).unwrap();
            assert_eq!(
                old, "one\n",
                "the open reader still sees the whole old file"
            );
            assert_eq!(
                eitri::fs::read_to_string_async(&f).await.unwrap(),
                "one\ntwo\n"
            );
            assert_eq!(
                eitri::fs::metadata_async(&f)
                    .await
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o640
            );
            assert_eq!(
                eitri::fs::read_dir_async(dir.path()).await.unwrap().count(),
                1
            );
        })
    }

    /// A file that is not there yet is made, readable by its folder's users as a new file is.
    // test-pattern: D
    #[test]
    fn a_write_makes_a_new_file() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = dir.path().join("new.txt");
            write_whole(f.clone(), "x\n".to_owned(), None)
                .await
                .unwrap();
            assert_eq!(eitri::fs::read_to_string_async(&f).await.unwrap(), "x\n");
        })
    }

    /// What a record sees: the file before the landing it was given, whether that landed, the file after it.
    type Seen = Arc<Mutex<Vec<(Option<String>, bool, Option<String>)>>>;

    /// A record that runs FIRST, lands the write and notes what it sees.
    fn landing_record(
        seen: &Seen,
        first: impl FnOnce(&saman::Blocking, &Path) + Send + 'static,
    ) -> crate::pair::disk::Record {
        let seen = seen.clone();
        Box::new(
            move |b: &saman::Blocking,
                  real: &Path,
                  _: &[u8],
                  landing: &Arc<crate::history::Landing>| {
                let before = eitri::fs::read_to_string(b, real).ok();
                first(b, real);
                let landed = landing.land(b);
                let after = eitri::fs::read_to_string(b, real).ok();
                saman::lock(&seen).push((before, landed, after));
            },
        )
    }

    /// The record is given the rename itself: the file is the old one until the record lands it, and the new one at
    /// once after. The writer does not land it a second time.
    // test-pattern: D
    #[test]
    fn a_writes_record_lands_the_file() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = dir.path().join("b.txt");
            eitri::fs::write_async(&f, "one\n").await.unwrap();
            let seen = Seen::default();
            write_whole(
                f.clone(),
                "two\n".to_owned(),
                Some(landing_record(&seen, |_, _| {})),
            )
            .await
            .unwrap();
            assert_eq!(
                *saman::lock(&seen),
                [(Some("one\n".to_owned()), true, Some("two\n".to_owned()))]
            );
        })
    }

    /// A text that another program wrote after the file was read is not written over, preview or not.
    // test-pattern: D
    #[test]
    fn a_write_is_refused_when_another_program_wrote_after_the_read() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = dir.path().join("b.txt");
            eitri::fs::write_async(&f, "one\n").await.unwrap();
            let seen = Seen::default();
            let record = landing_record(&seen, |b, real| {
                eitri::fs::write(b, real, "theirs\n").unwrap();
            });
            let refused = write_whole(f.clone(), "two\n".to_owned(), Some(record))
                .await
                .expect_err("another text is there");
            assert!(refused.to_string().contains("b.txt"), "{refused}");
            assert_eq!(
                eitri::fs::read_to_string_async(&f).await.unwrap(),
                "theirs\n"
            );
        })
    }

    /// A rename that fails is told to the record and to the writer, and no temporary file is left: a folder takes the
    /// name just before the landing.
    // test-pattern: D
    #[test]
    fn a_write_that_does_not_land_is_told_to_its_record() {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let f = dir.path().join("b.txt");
            let seen = Seen::default();
            let record = landing_record(&seen, |b, real| eitri::fs::create_dir(b, real).unwrap());
            write_whole(f.clone(), "x\n".to_owned(), Some(record))
                .await
                .unwrap_err();
            assert_eq!(*saman::lock(&seen), [(None, false, None)]);
            assert_eq!(
                eitri::fs::read_dir_async(dir.path()).await.unwrap().count(),
                1,
                "only the folder"
            );
        })
    }
}

#[cfg(test)]
mod own_edit_tests {
    use super::*;

    /// Hypothesis 1 of the own-edit mirror row: `hook_own_edits` takes the frame the mock Claude sends when an `Edit`
    /// completes (`completed_diffs`): the path as reported and the hunk, and nothing from any other update.
    // test-pattern: D
    #[test]
    fn the_frame_of_a_completed_own_edit_gives_its_path_and_hunk() {
        let done = json!({"sessionUpdate": "tool_call_update", "toolCallId": "tc-1-0", "status": "completed",
            "content": [{"type": "diff", "path": "/r/org/docs/plans/drgnx/p.md", "oldText": "review", "newText": "done"}]});
        let got = own_edits_of(&done);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].0, PathBuf::from("/r/org/docs/plans/drgnx/p.md"));
        assert!(
            got[0].1.contains("-review") && got[0].1.contains("+done"),
            "{}",
            got[0].1
        );
        // the streamed updates before it carry raw input only, and a pending call has no end
        let step = json!({"sessionUpdate": "tool_call_update", "toolCallId": "tc-1-0",
            "rawInput": {"file_path": "/r/org/p.md", "old_string": "review"}, "_meta": {"claudeCode": {"toolName": "Edit"}}});
        assert!(own_edits_of(&step).is_empty());
        let pending = json!({"sessionUpdate": "tool_call", "toolCallId": "tc-1-0", "status": "pending",
            "content": done["content"]});
        assert!(own_edits_of(&pending).is_empty());
    }
}

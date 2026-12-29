//! The MCP search tools (runtime design §5.8): a session's `search.sock` serves them, outside the sandbox and pinned to
//! the job's root, and the `code` tool of the outside bridge runs them for an agent outside drgnx ([`code_op`]; the hub
//! runs the tools in both cases). Each tool is a
//! front method with the root fixed: the agent names no root, so it cannot ask about another project, and the paths it
//! names are relative and stay inside it. `search` is `search/query`; `symbols`, `outline`, `repo_map` and
//! `find_usages` are `search/symbols`, `search/outline`, `search/map` and `search/usages`, which answer from the index
//! alone. `commits` and `commit` (and `search` with `scope: history`) are `search/commits` and `search/commit`, the
//! project's history (§11B). The tools and their guards live here (`kvedja`); the hub's own backend, `HubBackend`, is in
//! `ratatoskr::search_mcp`.
//!
//! - **Arguments:** `query` (a question or a name), `scope` (`code` by default, `tests`, `docs`, `all`), `limit` (1 to 50,
//!   10 by default; a `limit` over an op's maximum gives the maximum, and the answer says so).
//! - **`worktree`** (every question tool): the absolute path of a worktree `git worktree list` names for the pinned
//!   root. The question then goes to that worktree, whose view the hub answers from. The `code` tool of an outside agent
//!   also takes the main checkout or a worktree of a project the hub indexes (`search/list`) whose main checkout lies
//!   inside the agent's folder ([`SearchCtx::home`]); `path` and every other op then resolve against it. Any other path is
//!   refused, so the agent still cannot ask about another project or read outside its folder.
//!
//! - **The text answer** lists each hit as `path:first-last  symbol  [routes]` with a few lines of the chunk. A footer
//!   about the view ("worktree w at 9f863b6: 3 files differ from the base at a96363f (…); lags: …") or about the vectors
//!   ("vectors: pending: 40 chunks in 12 files (…); …") is there only when the view lags or the vectors are not current
//!   ([`short`]). A row ends with its handle only where the call asks (`handles: true`).

use hefill::handle::Checkout;
use mimir::Fail;
use mimir::{ArgsError, BoxFuture, Tool, ToolResult};
use muninn::search::checkout::{in_repository, place};
use runstav::methods::search as w;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

mod short;
pub use short::{
    OutlineView, Wanted, fresh_line, render_outline, render_outline_view, render_words,
};

/// The hub methods an MCP tool may call: reading the index, `search/list` and `search/status`, and `search/files` (file
/// names ranked, answered with no view). Pausing, resuming, stopping and deleting an index are the user's (Hrafn
/// redesign §11A): no tool names them, and the backend refuses any method not listed here.
pub const MCP_METHODS: &[&str] = &[
    "search/query",
    "search/files",
    "search/symbols",
    "search/outline",
    "search/read",
    "search/map",
    "search/usages",
    "search/commits",
    "search/commit",
    "search/list",
    "search/status",
    "search/why",
    "search/symbol-at",
    "search/scope-bases",
    "search/recent",
    "search/saved/list",
];

/// Whether an MCP tool may call METHOD.
pub fn mcp_may_call(method: &str) -> bool {
    MCP_METHODS.contains(&method)
}

/// What a backend answers a method no MCP tool may call.
pub fn not_for_mcp(method: &str) -> String {
    format!(
        "{method} is not for an MCP tool: it is the user's (Search: pause, resume, stop, delete, bypass-deny)"
    )
}

/// Where a question goes: the hub itself.
pub trait Backend: Send + Sync {
    /// `search/query` with P, whose root is the pinned root or a worktree of it.
    fn query<'a>(&'a self, p: w::QueryParams) -> BoxFuture<'a, Result<w::QueryAnswer, Fail>>;

    /// A structural question: the hub method METHOD (`search/symbols`, `search/outline`, `search/map`,
    /// `search/usages`) with PARAMS, which name the
    /// pinned root; its answer as data.
    fn call<'a>(
        &'a self,
        method: &'static str,
        params: Value,
    ) -> BoxFuture<'a, Result<Value, Fail>>;

    /// Whether the hub indexes the project whose main checkout is MAIN, for a backend that can say it without reading
    /// the stores; None: the question is `search/list`'s.
    fn indexed<'a>(&'a self, _main: &'a Path) -> BoxFuture<'a, Option<bool>> {
        Box::pin(async { None })
    }

    /// The hash of the text of each of RANGES (a path relative to ROOT, its first and last line) as the files are now:
    /// a range of a file that cannot be read has none. A backend that does not read files answers none. SESSION is the
    /// asking agent: a file that its overlay changed is read as the overlay has it, so that the handle names the text the
    /// agent sees.
    fn hashes<'a>(
        &'a self,
        _root: &'a Path,
        _session: Option<&'a str>,
        _ranges: Vec<(String, u32, u32)>,
    ) -> BoxFuture<'a, Hashes> {
        Box::pin(async { Hashes::new() })
    }
}

/// The hash of the text of each range of a file, by path, first line and last line (`hefill::handle::hash_of`).
pub type Hashes = std::collections::BTreeMap<(String, u32, u32), String>;

/// Roots, one a line: the state (and why it waits), the counts, the root.
pub fn render_roots(roots: &[w::RootInfo]) -> String {
    if roots.is_empty() {
        return "no index on this machine\n".into();
    }
    let mut out = String::new();
    for r in roots {
        let why = r
            .state
            .text()
            .map_or_else(String::new, |t| format!(" ({t})"));
        out.push_str(&format!(
            "{:<8} {:>7} files {:>8} chunks {:>6} MiB  {}{why}\n",
            r.state.name(),
            r.files,
            r.chunks,
            r.bytes >> 20,
            r.root
        ));
    }
    out
}

/// `search/status`'s text answer: the state and why, the counts, tier 2, a pass that failed, what is wrong with the
/// coverage or that it is not known, the models and the sources.
pub fn render_status(s: &w::StatusAnswer) -> String {
    let why = s
        .state
        .text()
        .map_or_else(String::new, |t| format!(": {t}"));
    let mut out = format!(
        "{}{why}\n{} files, {} chunks; tier 2 {}, {} vectors written since the hub opened it\n",
        s.state.name(),
        s.files,
        s.chunks,
        s.tier2,
        s.embedded
    );
    match &s.history {
        Some(h) if h.error.is_some() => {
            let why = h.error.as_deref().unwrap_or_default();
            out.push_str(&format!("history: cannot be read: {why}\n"));
        }
        Some(h) if !h.on => {
            out.push_str("history: words only (search.history-vectors is off)\n");
        }
        Some(h) => {
            let refused = match h.refused {
                0 => String::new(),
                n => format!(", {n} refused"),
            };
            out.push_str(&format!(
                "history: {} of {} message vectors{refused}\n",
                h.done, h.needed
            ));
        }
        None => {}
    }
    if let Some(f) = &s.failed_pass {
        out.push_str(&format!(
            "the last pass over the files failed ({} in a row): {} (the hub's log has the error); the next try is in {} s at \
             the latest\n",
            f.failures,
            f.why.text(),
            f.retry_in_s
        ));
    }
    if let [first, rest @ ..] = s.coverage_errors.as_slice() {
        let more = match rest.len() {
            0 => String::new(),
            n => format!(" (+{n} more)"),
        };
        out.push_str(&format!("the coverage is not complete: {first}{more}\n"));
    }
    for m in &s.models {
        out.push_str(&format!(
            "model {} ({}): {} vectors\n",
            m.label.as_deref().unwrap_or("?"),
            &m.model[..16.min(m.model.len())],
            m.vectors
        ));
    }
    for c in &s.sources {
        for e in &c.entries {
            let why = e
                .why
                .as_ref()
                .map_or_else(String::new, |w| format!(": {w}"));
            out.push_str(&format!("source {} ({}): {}{why}\n", e.id, e.kind, e.state));
        }
    }
    out
}

/// What the tool runs with: the root it is pinned to, and where its questions go.
pub struct SearchCtx {
    pub root: PathBuf,
    /// The folder an outside agent works in (the `code` tool): a `worktree` may also name the main checkout or a
    /// worktree of a registered project whose main checkout lies inside it ([`view_root`]). None for a session's own
    /// socket, which serves its root and that root's worktrees only.
    pub home: Option<PathBuf>,
    pub backend: Arc<dyn Backend>,
    /// The checkout that each hit's handle is for: the `code` tool's answers end each hit with one; none for a search
    /// socket's, which have no handles.
    pub handles: Option<Checkout>,
    /// The agent the questions are asked for (its ledger of what it was sent); none: no agent, no ledger.
    pub session: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    #[serde(default)]
    query: Option<String>,
    /// Several words at once, each answered under its own (instead of `query`).
    #[serde(default)]
    any: Option<Vec<String>>,
    #[serde(default)]
    answer: Option<short::Wanted>,
    #[serde(default)]
    handles: Option<bool>,
    #[serde(default)]
    scope: Option<ToolScope>,
    #[serde(default)]
    #[serde(rename = "limit")]
    k: Option<u32>,
    #[serde(default)]
    worktree: Option<String>,
    #[serde(default)]
    mode: Option<w::QueryMode>,
    #[serde(default)]
    case: Option<w::QueryCase>,
    #[serde(default)]
    word: Option<bool>,
    #[serde(default)]
    include_ignored: Option<bool>,
    #[serde(default)]
    lang: Option<String>,
    #[serde(default)]
    base: Option<bool>,
    #[serde(default)]
    include: Option<Vec<String>>,
    #[serde(default)]
    exclude: Option<Vec<String>>,
    /// A file, a folder (everything below it) or a glob: the one `include` glob list of one name.
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    git_scope: Option<w::GitScopeKind>,
    #[serde(default)]
    git_base: Option<String>,
}

/// The globs a `path` argument stands for: a glob, or a name with a trailing `/`, as it is; any other name is the file or
/// the folder of that name (the folder is a second glob, with the trailing `/` that means everything below it).
fn path_globs(p: &str) -> Vec<String> {
    if p.ends_with('/') || p.contains(['*', '?', '[', '{']) {
        vec![p.to_owned()]
    } else {
        vec![p.to_owned(), format!("{p}/")]
    }
}

/// The shape of a glob list (`include`, `exclude`): at most 20 relative globs of 1 to 200 characters. What a glob
/// matches is the hub's question.
fn globs_ok(key: &str, v: &Option<Vec<String>>) -> Result<(), ArgsError> {
    let bad = |g: &String| {
        g.trim().is_empty()
            || g.chars().count() > 200
            || g.contains('\0')
            || g.trim_start().starts_with('/')
            || g.split(['/', ',']).any(|c| c.trim() == "..")
    };
    match v {
        Some(l) if l.len() > 20 || l.iter().any(bad) => Err(arg_err(
            key,
            "at most 20 globs of 1 to 200 characters, relative to the project",
        )),
        _ => Ok(()),
    }
}

/// `git_base` goes with `git_scope: branch` only.
fn git_base_ok(scope: Option<w::GitScopeKind>, base: &Option<String>) -> Result<(), ArgsError> {
    match base {
        Some(_) if scope != Some(w::GitScopeKind::Branch) => {
            Err(arg_err("git_base", "goes with git_scope: branch"))
        }
        Some(b) if b.is_empty() || b.len() > 200 || b.starts_with('-') || b.contains('\0') => Err(
            arg_err("git_base", "a branch or tag name, 1 to 200 characters"),
        ),
        _ => Ok(()),
    }
}

fn globs_schema(what: &str) -> Value {
    json!({"type": "array", "items": {"type": "string", "minLength": 1, "maxLength": 200}, "maxItems": 20, "description": what})
}

fn base_schema() -> Value {
    json!({"type": "boolean", "description": "answer from the base (the main checkout's files), not your worktree's"})
}

/// The `search` tool's scopes: the index's, and `history` (the project's commits, `search/commits`).
#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum ToolScope {
    Code,
    Tests,
    Docs,
    All,
    History,
}

impl ToolScope {
    fn files(self) -> Option<w::Scope> {
        match self {
            ToolScope::Code => Some(w::Scope::Code),
            ToolScope::Tests => Some(w::Scope::Tests),
            ToolScope::Docs => Some(w::Scope::Docs),
            ToolScope::All => Some(w::Scope::All),
            ToolScope::History => None,
        }
    }
}

/// The `worktree` argument every tool takes, for its schema.
fn worktree_schema() -> Value {
    json!({"type": "string", "maxLength": 500, "description": "pass your worktree when you work in one: the absolute path of a worktree `git worktree list` names for this project, or (in `code`) of the main checkout or a worktree of a registered project nested in your folder; the answer is that worktree's, its uncommitted and branch changes over the base"})
}

/// The `handles` argument of the tools whose rows can carry handles.
fn handles_schema() -> Value {
    json!({"type": "boolean", "description": "end each row with its handle, for change"})
}
/// The shape of a `worktree` argument: an absolute path with no `..` part, 1 to 500 characters. Whether this project
/// has such a worktree is [`view_root`]'s question.
fn worktree_ok(w: &Option<String>) -> Result<(), ArgsError> {
    match w {
        Some(p)
            if p.is_empty()
                || p.len() > 500
                || !p.starts_with('/')
                || p.contains('\0')
                || p.split('/').any(|c| c == "..") =>
        {
            Err(arg_err("worktree", WORKTREE_RULE))
        }
        _ => Ok(()),
    }
}

const WORKTREE_RULE: &str = "an absolute path (no ..) of a worktree that `git worktree list` names for this project, or (for the `code` tool) of the main checkout or a worktree of a registered project inside your folder (the hub indexes it: `code op=index`)";

/// The worktree of PINNED's repository that GIVEN is, by its real name; None when GIVEN is none (another repository, a
/// plain folder, a subfolder, a folder that is gone). Read from git's files ([`place`]), so a question runs no git;
/// git's own list is asked only where the files of a repository do not say.
fn listed_worktree(b: &saman::Blocking, pinned: &Path, given: &Path) -> Option<PathBuf> {
    let want = eitri::fs::canonicalize(b, given).ok()?;
    let pinned = eitri::fs::canonicalize(b, pinned).ok()?;
    if want == pinned {
        return Some(want);
    }
    let found = match (place(b, &want), place(b, &pinned)) {
        (Some(it), Some(ours)) => {
            // a main checkout is the pinned repository's own, never another folder that names its git folder
            it.top == want && it.common == ours.common && (it.main != want || it.main == ours.main)
        }
        // a bare repository has no `.git` of its own: its worktrees name it, wherever they are
        (Some(it), None) if it.common == pinned => it.top == want,
        (it, ours) => {
            let unsure = |found: bool, at: &Path| !found && in_repository(b, at);
            (unsure(it.is_some(), &want) || unsure(ours.is_some(), &pinned))
                && git_worktrees(b, &pinned).contains(&want)
        }
    };
    found.then_some(want)
}

/// The main checkout and the worktrees of the repository of AT, as `git worktree list` names them, the main one first;
/// none when git says nothing of AT.
fn git_worktrees(b: &saman::Blocking, at: &Path) -> Vec<PathBuf> {
    let out = stofn::proc::Command::new("git")
        .arg("-C")
        .arg(at)
        .args(["worktree", "list", "--porcelain"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output(b);
    let Ok(out) = out else { return Vec::new() };
    if !out.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.strip_prefix("worktree "))
        .filter_map(|p| eitri::fs::canonicalize(b, p).ok())
        .collect()
}

/// The main checkout of the repository that GIVEN is a worktree of, and GIVEN by its real name; None when GIVEN is no
/// worktree of a repository or its main checkout is not inside HOME.
fn nested_worktree(b: &saman::Blocking, home: &Path, given: &Path) -> Option<(PathBuf, PathBuf)> {
    let want = eitri::fs::canonicalize(b, given).ok()?;
    let home = eitri::fs::canonicalize(b, home).ok()?;
    let main = match place(b, &want) {
        Some(found) => (found.top == want).then_some(found.main)?,
        // the files do not say: the folder's `.git` entry claims a repository, and git is asked in that one only, and
        // only when it lies inside HOME; never in the folder that is judged
        None => {
            let (_, common) = stofn::gitdirs::git_dirs(b, &want)?;
            let main = match common.parent() {
                Some(main) if common.ends_with(".git") => main.to_path_buf(),
                _ => common,
            };
            let main = eitri::fs::canonicalize(b, main).ok()?;
            (main.starts_with(&home) && git_worktrees(b, &main).contains(&want)).then_some(main)?
        }
    };
    main.starts_with(home).then_some((main, want))
}

/// Whether the hub indexes the project whose main checkout is MAIN (`search/list` names it): asked at each call, never
/// kept.
async fn indexed(ctx: &SearchCtx, main: PathBuf) -> Result<bool, Fail> {
    if let Some(known) = ctx.backend.indexed(&main).await {
        return Ok(known);
    }
    let list = ctx.backend.call("search/list", json!({})).await?;
    let roots: Vec<PathBuf> = list["roots"]
        .as_array()
        .map(|r| {
            r.iter()
                .filter_map(|r| r["root"].as_str().map(PathBuf::from))
                .collect()
        })
        .unwrap_or_default();
    eykt::clock::blocking(move |b| {
        let Ok(want) = eitri::fs::canonicalize(b, &main) else {
            return false;
        };
        roots
            .iter()
            .any(|r| eitri::fs::canonicalize(b, r).is_ok_and(|c| c == want))
    })
    .await
    .map_err(|e| Fail::failed(e.to_string()))
}

/// The root a tool answers for: the pinned root, or WORKTREE when `git worktree list` of the pinned root names it, or
/// (the `code` tool: [`SearchCtx::home`]) when it is the main checkout or a worktree of a project the hub indexes whose
/// main checkout lies inside the agent's folder. This is the one place that says which roots a session may read: an
/// agent still cannot ask about another project or a folder outside its own. The hub gives a linked worktree's
/// questions its overlay's view.
async fn view_root(ctx: &SearchCtx, worktree: Option<&str>) -> Result<PathBuf, Fail> {
    let Some(w) = worktree else {
        return Ok(ctx.root.clone());
    };
    let (pinned, given) = (ctx.root.clone(), PathBuf::from(w));
    let own = given.clone();
    let listed = eykt::clock::blocking(move |b| listed_worktree(b, &pinned, &own))
        .await
        .map_err(|e| Fail::failed(e.to_string()))?;
    if let Some(listed) = listed {
        return Ok(listed);
    }
    if let Some(home) = ctx.home.clone() {
        let found = eykt::clock::blocking(move |b| nested_worktree(b, &home, &given))
            .await
            .map_err(|e| Fail::failed(e.to_string()))?;
        if let Some((main, worktree)) = found
            && indexed(ctx, main).await?
        {
            return Ok(worktree);
        }
    }
    Err(arg_err("worktree", WORKTREE_RULE).into())
}

/// The checkout that the `worktree` argument W names for CTX, judged and refused as every `code` question judges it.
pub async fn checkout_of_worktree(ctx: &SearchCtx, w: &str) -> villa::Result<PathBuf> {
    worktree_ok(&Some(w.to_owned())).map_err(|e| villa::Error::invalid(e.to_string()))?;
    view_root(ctx, Some(w))
        .await
        .map_err(|e| villa::Error::invalid(e.to_string()))
}

fn decode(args: &Value) -> Result<Args, ArgsError> {
    let a: Args = serde_path_to_error::deserialize(args).map_err(|e| {
        let path = e.path().to_string();
        ArgsError {
            path: if path == "." {
                "arguments".to_string()
            } else {
                path
            },
            message: e.into_inner().to_string(),
        }
    })?;
    let text_of_one = |q: &str| !q.trim().is_empty() && q.len() <= 2000;
    match (&a.query, &a.any) {
        (Some(q), None) if text_of_one(q) => {}
        (None, Some(l))
            if (1..=20).contains(&l.len())
                && l.iter().all(|w| text_of_one(w) && w.len() <= 200) => {}
        (Some(_), Some(_)) => return Err(arg_err("any", "query or any, not both")),
        (None, Some(_)) => return Err(arg_err("any", "1 to 20 words of 1 to 200 characters")),
        _ => return Err(arg_err("query", "a question of 1 to 2000 characters")),
    }
    if a.any.is_some() || a.answer.is_some() {
        if !matches!(
            a.mode,
            None | Some(w::QueryMode::Text | w::QueryMode::Regex)
        ) {
            return Err(arg_err("mode", "any and answer go with mode text or regex"));
        }
        if a.scope == Some(ToolScope::History) {
            return Err(arg_err(
                "scope",
                "any and answer search files, not the history",
            ));
        }
    }
    if a.k.is_some_and(|k| !(1..=50).contains(&k)) {
        return Err(ArgsError {
            path: "limit".into(),
            message: "1 to 50".into(),
        });
    }
    worktree_ok(&a.worktree)?;
    globs_ok("include", &a.include)?;
    globs_ok("exclude", &a.exclude)?;
    if let Some(p) = &a.path {
        if !rel_ok(p) {
            return Err(arg_err(
                "path",
                "a file, a folder or a glob of this project, relative to its root (no leading /, no ..)",
            ));
        }
        if a.include.is_some() {
            return Err(arg_err(
                "path",
                "path or include, not both: path is one include glob",
            ));
        }
    }
    git_base_ok(a.git_scope, &a.git_base)?;
    Ok(a)
}

/// V without its null fields (an argument not given is a field not sent).
fn strip_nulls(mut v: Value) -> Value {
    if let Some(o) = v.as_object_mut() {
        o.retain(|_, x| !x.is_null());
    }
    v
}

/// The hashes of RANGES under ROOT when the tool's answers carry handles and the call asked for them; none (and no
/// question asked) otherwise. None either when VIEW is the main checkout in place of the worktree ROOT: a handle would have
/// the hash of the worktree's lines, which the answer does not show, and a change through it would write over text that
/// nobody read.
async fn hashes_for(
    ctx: &SearchCtx,
    wanted: bool,
    view: &w::QueryView,
    root: &Path,
    mut ranges: Vec<(String, u32, u32)>,
) -> Hashes {
    if !wanted || ctx.handles.is_none() || view.in_place_of().is_some() {
        return Hashes::new();
    }
    ranges.sort();
    ranges.dedup();
    if ranges.is_empty() {
        return Hashes::new();
    }
    ctx.backend
        .hashes(root, ctx.session.as_deref(), ranges)
        .await
}

/// The exact lines a text answer shows at most; the rest are counted.
const EXACT_SHOWN: usize = 200;

/// The tool's text answer of the user's CLI: the exact group first, as `path:line: text` in path and line order, then
/// the ranked hits.
pub fn render(a: &w::QueryAnswer) -> String {
    render_marked(a, None, None, true)
}

/// What a renderer ends a hit with: the handle of each range that has a hash, for the checkout of the call.
pub type Marks<'a> = Option<(&'a Checkout, &'a Hashes)>;

/// `  H:…`, the handle of the range START to END of PATH (a definition when SYMBOL is its name), when MARKS has the hash of
/// its lines; else nothing.
fn handle_tail(marks: Marks<'_>, path: &str, symbol: Option<&str>, start: u32, end: u32) -> String {
    marks
        .and_then(|(at, hashes)| Some((at, hashes.get(&(path.to_owned(), start, end))?)))
        .map_or_else(String::new, |(at, hash)| {
            let h = hefill::handle::Handle {
                path: path.to_owned(),
                symbol: symbol.map(str::to_owned),
                start,
                end,
                hash: hash.clone(),
            };
            format!("  {}", h.text(at))
        })
}

/// What a line of an answer says when its text is not the disk's.
fn source_mark(source: Option<w::TextSource>) -> &'static str {
    match source {
        Some(w::TextSource::Overlay) => "  [overlay]",
        Some(w::TextSource::Unsaved) => "  [not saved]",
        None => "",
    }
}

/// The last line of an answer that has a NOTICE for the user (a bypass of the deny-list); nothing without one.
pub fn notice_line(notice: Option<&str>) -> String {
    notice.map_or_else(String::new, |n| format!("notice for the user: {n}\n"))
}

/// [`render`] as an agent gets it: short, with each ranked hit ending in its handle, where HASHES has the hash of its
/// lines.
pub fn render_at(a: &w::QueryAnswer, marks: Marks<'_>) -> String {
    render_marked(a, marks, None, false)
}

/// The text of [`render_at`]; with LINE_HASHES, each exact line carries the hash of its text, and the window of its
/// place where HASHES has the line (`path:line@hash: text`), which `change replace` takes as the proof that the line is
/// the one shown. FULL is the user's answer ([`render`]).
fn render_marked(
    a: &w::QueryAnswer,
    marks: Marks<'_>,
    lines_for: Option<&Checkout>,
    full: bool,
) -> String {
    let mut out = if a.hits.is_empty() && a.exact.is_empty() {
        nothing(&a.view, "no results")
    } else {
        caution(&a.view)
    };
    for e in a.exact.iter().take(EXACT_SHOWN) {
        let place = exact_place(e, marks, lines_for);
        out.push_str(&format!("{place}: {}{}\n", e.text, source_mark(e.source)));
    }
    if a.exact.len() > EXACT_SHOWN {
        out.push_str(&format!(
            "… {} more exact matches\n",
            a.exact.len() - EXACT_SHOWN
        ));
    }
    if !a.moved.is_empty() {
        out.push_str(&format!(
            "changed since the index read them, past the read budget, not searched: {}\n",
            a.moved.join(", ")
        ));
    }
    if !a.exact.is_empty() && !a.hits.is_empty() {
        out.push('\n');
    }
    let mut in_docs = false;
    for h in &a.hits {
        if h.docs && !in_docs {
            out.push_str("docs:\n");
            in_docs = true;
        }
        out.push_str(&format!(
            "{}:{}-{}{}  [{}]{}{}{}{}\n",
            h.path,
            h.line_start,
            h.line_end,
            h.symbol
                .as_ref()
                .map_or(String::new(), |s| format!("  {s}")),
            h.routes.join(", "),
            if h.reanchored { "  (moved)" } else { "" },
            source_mark(h.source),
            if h.docs { "  [docs]" } else { "" },
            handle_tail(
                marks,
                &h.path,
                h.symbol.as_deref(),
                h.line_start,
                h.line_end
            )
        ));
        let shown = if h.docs { 2 } else { 4 };
        for line in h.preview.lines().take(shown) {
            out.push_str("    ");
            out.push_str(line);
            out.push('\n');
        }
    }
    // the footers: the user's answer has the view's line and the vectors'; an agent's has the view's when it lags, the
    // vectors' when they are not current (a question that asked for no vectors has no line of them)
    if full {
        out.push('\n');
        out.push_str(&a.view.line());
        out.push('\n');
        if !a.lag_line.is_empty() {
            out.push_str(&a.lag_line);
            out.push('\n');
        }
    } else {
        let footers = [
            short::view_footer(&a.view),
            short::vectors_footer(&a.lag_line).to_owned(),
        ];
        if footers.iter().any(|f| !f.is_empty()) {
            out.push('\n');
            for f in footers.iter().filter(|f| !f.is_empty()) {
                out.push_str(f);
                out.push('\n');
            }
        }
    }
    // the other notices are about the vectors, which the line above says
    for n in a.notices.iter().filter(|n| n.kind == "deny-list") {
        out.push_str(&notice_line(Some(&n.detail)));
    }
    out
}

/// The place of an exact line: `path:line`; with LINES_FOR, `path:line@hash`, so that `change replace` can tell a line
/// that moved, with the window of the place where MARKS has the line.
fn exact_place(e: &w::ExactHit, marks: Marks<'_>, lines_for: Option<&Checkout>) -> String {
    match lines_for {
        Some(at) => {
            let window = marks
                .and_then(|(_, hashes)| hashes.get(&(e.path.clone(), e.line, e.line)))
                .and_then(|proof| proof.split_once('.'))
                .map_or_else(String::new, |(_, window)| format!(".{window}"));
            let proof = format!("{}{window}", hefill::handle::line_hash(&e.text));
            at.place(&e.path, e.line, &proof)
        }
        None => format!("{}:{}", e.path, e.line),
    }
}

/// The `search/query` of TEXT with the arguments A of a call, in the root ROOT.
fn query_params(
    ctx: &SearchCtx,
    a: &Args,
    root: &Path,
    text: &str,
    scope: Option<w::Scope>,
    mode: Option<w::QueryMode>,
) -> Result<w::QueryParams, Fail> {
    let include = match &a.path {
        Some(p) => Some(path_globs(p)),
        None => a.include.clone(),
    };
    let params = json!({
        "root": root,
        "text": text,
        "scope": scope,
        "k": a.k,
        "mode": mode,
        "case": a.case,
        "word": a.word,
        "include_ignored": a.include_ignored,
        "lang": a.lang,
        "base": a.base,
        "include": include,
        "exclude": a.exclude,
        "git_scope": a.git_scope,
        "git_base": a.git_base,
        "session": ctx.session,
    });
    serde_json::from_value(strip_nulls(params)).map_err(|e| Fail::args(e.to_string()))
}

/// A search for words (`any`, `answer`): each word is its own exact question (text, or regex), and the answers are
/// written together.
async fn words_call(ctx: &SearchCtx, a: &Args, root: &Path) -> ToolResult {
    let words = a
        .any
        .clone()
        .unwrap_or_else(|| a.query.iter().cloned().collect());
    let mode = a.mode.unwrap_or(w::QueryMode::Text);
    // every file: a count that leaves the tests out would read as "none there"
    let scope = a.scope.map_or(Some(w::Scope::All), ToolScope::files);
    let mut answers = Vec::with_capacity(words.len());
    for word in words {
        let params = match query_params(ctx, a, root, &word, scope, Some(mode)) {
            Ok(p) => p,
            Err(e) => return ToolResult::Err(e),
        };
        match ctx.backend.query(params).await {
            Ok(answer) => answers.push((word, answer)),
            Err(e) => return ToolResult::Err(e),
        }
    }
    let wanted = a.answer.unwrap_or(Wanted::Lines);
    let lines_for = ctx
        .handles
        .as_ref()
        .filter(|_| a.handles.unwrap_or(false) && wanted == Wanted::Lines);
    let mut hashes = Hashes::new();
    for (_, answer) in &answers {
        let ranges = answer
            .exact
            .iter()
            .take(EXACT_SHOWN)
            .map(|e| (e.path.clone(), e.line, e.line))
            .collect();
        hashes.extend(hashes_for(ctx, lines_for.is_some(), &answer.view, root, ranges).await);
    }
    let marks = lines_for.map(|at| (at, &hashes));
    ToolResult::Ok {
        text: render_words(&answers, wanted, |e| exact_place(e, marks, lines_for)),
        structured: None,
    }
}

struct Search;

impl Tool<SearchCtx> for Search {
    fn name(&self) -> &'static str {
        "search"
    }

    fn description(&self) -> &'static str {
        "Search this project's code with a question or a name: keyword, symbol, path and vector results, ranked together. \
         With no `scope` the answer is the code, then up to 3 docs marked [docs]. A footer says so when the view lags or \
         the vectors are not current. `mode: text` (or regex) with `any: [..]` searches several words at once, and \
         `answer: \"files\"` or `\"count\"` gives names and counts only. \
         `scope: history` asks the project's commits instead (as the `commits` tool). Pass your worktree when you work \
         in one."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "a question, or the name of a function, macro or variable"},
                "any": {"type": "array", "items": {"type": "string", "minLength": 1, "maxLength": 200}, "minItems": 1, "maxItems": 20, "description": "instead of query: several words, each with its own exact matches (mode text, or regex)"},
                "answer": {"type": "string", "enum": ["lines", "files", "count"], "description": "of the exact matches: the lines (default with any), file:count, or counts alone"},
                "handles": {"type": "boolean", "description": "end each hit with its handle, and each exact line with the hash that change replace takes"},
                "scope": {"type": "string", "enum": ["code", "tests", "docs", "all", "history"], "description": "which files; by default code (tests rank below it), then up to 3 docs marked [docs]; history: the commits"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 50, "description": "how many ranked results; 10 by default (exact hits are all listed)"},
                "mode": {"type": "string", "enum": ["auto", "text", "regex", "name", "pattern", "meaning"], "description": "auto (default): every exact hit first, then ranked results; text or regex: every match, complete; name: definitions then the name's exact hits; pattern: a structural pattern ($A metavariables) in `lang`; meaning: ranked only"},
                "case": {"type": "string", "enum": ["smart", "sensitive", "insensitive"], "description": "exact modes: smart by default (any case unless the query has an upper-case letter)"},
                "word": {"type": "boolean", "description": "exact modes: whole words only"},
                "include_ignored": {"type": "boolean", "description": "also gitignored files and dot paths (secret-looking files never)"},
                "lang": {"type": "string", "maxLength": 40, "description": "pattern mode's language: rust, python, typescript, …"},
                "path": {"type": "string", "minLength": 1, "maxLength": 500, "description": "only this file, folder (everything below it) or glob, relative to the project: `crates/hub`, `src/main.rs`, `**/*.toml`; instead of include"},
                "include": globs_schema("only files that match one of these globs (`*.rs` at any depth, `src/` everything below)"),
                "exclude": globs_schema("never files that match one of these globs"),
                "git_scope": {"type": "string", "enum": ["changed", "staged", "branch"], "description": "only the files git sees as changed, staged, or changed on this branch"},
                "git_base": {"type": "string", "maxLength": 200, "description": "with git_scope branch: the base branch (the upstream, else main)"},
                "base": base_schema(),
                "worktree": worktree_schema()
            },
            "additionalProperties": false
        })
    }

    fn check(&self, args: &Value) -> Result<(), ArgsError> {
        decode(args).map(drop)
    }

    fn call<'a>(&'a self, ctx: &'a SearchCtx, args: Value) -> BoxFuture<'a, ToolResult> {
        Box::pin(async move {
            let a = match decode(&args) {
                Ok(a) => a,
                Err(e) => return ToolResult::Err(e.into()),
            };
            let root = match view_root(ctx, a.worktree.as_deref()).await {
                Ok(r) => r,
                Err(e) => return ToolResult::Err(e),
            };
            if a.scope == Some(ToolScope::History) {
                let params = json!({"root": root, "query": a.query, "k": a.k});
                return commits_call(ctx, params).await;
            }
            if a.any.is_some() || a.answer.is_some() {
                return words_call(ctx, &a, &root).await;
            }
            // no scope: code, then a few docs (`history` is answered above)
            let scope = a.scope.map_or(Some(w::Scope::Auto), ToolScope::files);
            let text = a.query.as_deref().unwrap_or_default();
            let params = match query_params(ctx, &a, &root, text, scope, a.mode) {
                Ok(p) => p,
                Err(e) => return ToolResult::Err(e),
            };
            match ctx.backend.query(params).await {
                Ok(answer) => {
                    let ranges = answer
                        .hits
                        .iter()
                        .map(|h| (h.path.clone(), h.line_start, h.line_end))
                        .chain(
                            answer
                                .exact
                                .iter()
                                .take(EXACT_SHOWN)
                                .map(|e| (e.path.clone(), e.line, e.line)),
                        )
                        .collect();
                    let handles = a.handles.unwrap_or(false);
                    let at = ctx.handles.as_ref().filter(|_| handles);
                    let hashes = hashes_for(ctx, handles, &answer.view, &root, ranges).await;
                    ToolResult::Ok {
                        text: render_marked(&answer, at.map(|at| (at, &hashes)), at, false),
                        structured: serde_json::to_value(&answer).ok(),
                    }
                }
                Err(e) => ToolResult::Err(e),
            }
        })
    }
}

/// The line of an answer that found nothing: PLAIN, or that it is not known and why (a language with no grammar here, an
/// index that is not complete). A reader takes the first line of an empty answer as its result, so the reason stands there
/// too.
fn nothing(view: &w::QueryView, plain: &str) -> String {
    match w::not_known(&view.lags) {
        None => format!("{plain}\n"),
        Some(why) => format!("not known: {why}\n"),
    }
}

/// The first line of an answer that shows the main checkout's text in place of a worktree's: an agent that changes a file by
/// it would go by lines that its worktree may not have. Nothing for any other answer.
fn caution(view: &w::QueryView) -> String {
    view.in_place_of().map_or_else(String::new, |key| {
        format!(
            "CAUTION: this is the main checkout's text, not your worktree's ({key}): text and line numbers can differ. \
             The worktree is being indexed now. Read the lines in your worktree before you change them.\n"
        )
    })
}

/// `search/symbols`' text answer: a head line when the match was not exact, then each definition's place, kind,
/// name, the definition around it and its doc line, with its signature below. With `names`, a group per name: `NAME:`
/// and its definitions, or `NAME: not found`. With none found and a grammar that is not built, it is not known.
pub fn render_symbols(a: &w::SymbolsAnswer) -> String {
    symbols_text(a, None, true)
}

/// [`render_symbols`] as an agent gets it: short, with each definition's first line ending in its handle.
pub fn render_symbols_at(a: &w::SymbolsAnswer, marks: Marks<'_>) -> String {
    symbols_text(a, marks, false)
}

fn symbols_text(a: &w::SymbolsAnswer, marks: Marks<'_>, full: bool) -> String {
    let mut found = a.by_name.iter().flatten().flat_map(|g| &g.symbols);
    let mut out = if a.symbols.is_empty() && found.next().is_none() {
        String::new()
    } else {
        caution(&a.fresh.view)
    };
    if a.matched != w::NameMatch::Exact {
        let m = serde_json::to_value(a.matched)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default();
        out.push_str(&format!("matched: {m}\n"));
    }
    match &a.by_name {
        Some(groups) => {
            for g in groups {
                if g.symbols.is_empty() {
                    out.push_str(&format!(
                        "{}: {}",
                        g.name,
                        nothing(&a.fresh.view, "not found")
                    ));
                } else {
                    out.push_str(&format!("{}:\n", g.name));
                    symbol_lines(&mut out, &g.symbols, marks, full);
                }
            }
        }
        None => {
            if a.symbols.is_empty() {
                out.push_str(&nothing(&a.fresh.view, "no definitions"));
            }
            symbol_lines(&mut out, &a.symbols, marks, full);
        }
    }
    short::end_structural(&mut out, &a.fresh, a.notice.as_deref(), full);
    out
}

/// A line per definition, its signature below; its doc line is cut unless FULL.
fn symbol_lines(out: &mut String, symbols: &[w::SymbolHit], marks: Marks<'_>, full: bool) {
    let most = if full { usize::MAX } else { short::DOC_SHOWN };
    for s in symbols {
        out.push_str(&format!(
            "{}:{}-{}  {}  {}{}{}{}{}\n",
            s.path,
            s.line_start,
            s.line_end,
            s.kind,
            s.name,
            s.container
                .as_ref()
                .map_or(String::new(), |c| format!("  in {c}")),
            s.doc1
                .as_ref()
                .map_or(String::new(), |d| format!("  — {}", short::cut_to(d, most))),
            source_mark(s.source),
            handle_tail(marks, &s.path, Some(&s.name), s.line_start, s.line_end)
        ));
        if !s.sig.is_empty() {
            out.push_str(&format!("    {}\n", s.sig));
        }
    }
}

/// The outline as an agent gets it ([`render_outline_view`]), each definition's line ending in its handle.
pub fn render_outline_at(a: &w::OutlineAnswer, marks: Marks<'_>) -> String {
    render_outline_view(a, marks, OutlineView::default())
}

fn arg_err(path: &str, message: &str) -> ArgsError {
    ArgsError {
        path: path.into(),
        message: message.into(),
    }
}

fn decode_as<T: serde::de::DeserializeOwned>(args: &Value) -> Result<T, ArgsError> {
    serde_path_to_error::deserialize(args).map_err(|e| {
        let path = e.path().to_string();
        ArgsError {
            path: if path == "." {
                "arguments".to_string()
            } else {
                path
            },
            message: e.into_inner().to_string(),
        }
    })
}

/// A relative path inside the root: no leading `/`, no `..` part, 1 to 500 characters.
fn rel_ok(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 500
        && !p.starts_with('/')
        && !p.contains('\0')
        && !p.split('/').any(|c| c == "..")
}

/// NAME or NAMES, not both: a name of 1 to 200 characters, or 1 to 20 of them (Task 29).
fn names_ok(name: &Option<String>, names: &Option<Vec<String>>) -> Result<(), ArgsError> {
    let bad = |n: &str| n.trim().is_empty() || n.chars().count() > 200;
    match (name, names) {
        (Some(_), Some(_)) => Err(arg_err("names", "name or names, not both")),
        (Some(n), None) if !bad(n) => Ok(()),
        (_, None) => Err(arg_err("name", "a name of 1 to 200 characters")),
        (None, Some(l)) if !l.is_empty() && l.len() <= 20 && !l.iter().any(|n| bad(n)) => Ok(()),
        (None, Some(_)) => Err(arg_err("names", "1 to 20 names of 1 to 200 characters")),
    }
}

/// The `names` argument's schema.
fn names_schema() -> Value {
    json!({"type": "array", "items": {"type": "string", "minLength": 1, "maxLength": 200}, "minItems": 1, "maxItems": 20, "description": "several names at once, each answered under its own (instead of name)"})
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SymbolsArgs {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    names: Option<Vec<String>>,
    #[serde(default, rename = "match")]
    mode: Option<w::NameMatch>,
    #[serde(default)]
    kind: Option<Vec<String>>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    scope: Option<w::Scope>,
    #[serde(default)]
    #[serde(rename = "limit")]
    k: Option<u32>,
    #[serde(default)]
    base: Option<bool>,
    worktree: Option<String>,
    #[serde(default)]
    handles: Option<bool>,
}

fn decode_symbols(args: &Value) -> Result<SymbolsArgs, ArgsError> {
    let a: SymbolsArgs = decode_as(args)?;
    names_ok(&a.name, &a.names)?;
    if a.k.is_some_and(|k| !(1..=100).contains(&k)) {
        return Err(arg_err("limit", "1 to 100"));
    }
    if a.kind.as_ref().is_some_and(|k| k.len() > 12) {
        return Err(arg_err("kind", "at most 12 kinds"));
    }
    if a.path.as_deref().is_some_and(|p| !rel_ok(p)) {
        return Err(arg_err(
            "path",
            "a glob relative to the project, inside it (no leading /, no ..)",
        ));
    }
    worktree_ok(&a.worktree)?;
    Ok(a)
}

struct Symbols;

impl Tool<SearchCtx> for Symbols {
    fn name(&self) -> &'static str {
        "symbols"
    }

    fn description(&self) -> &'static str {
        "Find where names are defined in this project: functions, types, macros, variables, methods, and markdown \
         headings (kind heading, by their text). Faster and exacter than search for a known name. Each answer gives \
         the place, kind, signature and first doc line. Several names: `names` (up to 20, each answered under its \
         own, exact by default), or `match=regex` with `^(a|b|c)$`. Pass your worktree when you work in one."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "name": {"type": "string", "minLength": 1, "maxLength": 200, "description": "a name, a prefix, part of a name, or a regular expression (see match)"},
                "names": names_schema(),
                "match": {"type": "string", "enum": ["auto", "exact", "prefix", "contains", "regex"], "description": "auto (default): exact, else prefix, else contains; the answer says which matched"},
                "kind": {"type": "array", "items": {"type": "string"}, "maxItems": 12, "description": "only these kinds, e.g. function, method, struct, class, macro, variable"},
                "path": {"type": "string", "maxLength": 500, "description": "only this file, folder (everything below it) or glob, relative to the project: `crates/hub`, `src/main.rs`, `**/*.toml`"},
                "scope": {"type": "string", "enum": ["code", "tests", "docs", "all"], "description": "all by default; tests are listed after code"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 100, "description": "how many; 20 by default"},
                "base": base_schema(),
                "handles": handles_schema(),
                "worktree": worktree_schema()
            },
            "additionalProperties": false
        })
    }

    fn check(&self, args: &Value) -> Result<(), ArgsError> {
        decode_symbols(args).map(drop)
    }

    fn call<'a>(&'a self, ctx: &'a SearchCtx, args: Value) -> BoxFuture<'a, ToolResult> {
        Box::pin(async move {
            let a = match decode_symbols(&args) {
                Ok(a) => a,
                Err(e) => return ToolResult::Err(e.into()),
            };
            let root = match view_root(ctx, a.worktree.as_deref()).await {
                Ok(r) => r,
                Err(e) => return ToolResult::Err(e),
            };
            let mut params = json!({"root": root});
            for (key, v) in [
                ("name", json!(a.name)),
                ("names", json!(a.names)),
                ("match", json!(a.mode)),
                ("kind", json!(a.kind)),
                // a plain name is the file or the folder of that name: its globs, comma-separated as the hub takes them
                (
                    "path",
                    json!(a.path.as_deref().map(|p| path_globs(p).join(","))),
                ),
                ("scope", json!(a.scope)),
                ("k", json!(a.k)),
                ("base", json!(a.base)),
                ("session", json!(ctx.session)),
            ] {
                if !v.is_null() {
                    params[key] = v;
                }
            }
            match ctx.backend.call("search/symbols", params).await {
                Ok(v) => match serde_json::from_value::<w::SymbolsAnswer>(v.clone()) {
                    Ok(answer) => {
                        let ranges = answer
                            .symbols
                            .iter()
                            .chain(answer.by_name.iter().flatten().flat_map(|g| &g.symbols))
                            .map(|s| (s.path.clone(), s.line_start, s.line_end))
                            .collect();
                        let handles = a.handles.unwrap_or(false);
                        let hashes =
                            hashes_for(ctx, handles, &answer.fresh.view, &root, ranges).await;
                        ToolResult::Ok {
                            text: render_symbols_at(
                                &answer,
                                ctx.handles
                                    .as_ref()
                                    .filter(|_| handles)
                                    .map(|at| (at, &hashes)),
                            ),
                            structured: Some(v),
                        }
                    }
                    Err(e) => ToolResult::Err(Fail::failed(e.to_string())),
                },
                Err(e) => ToolResult::Err(e),
            }
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutlineArgs {
    path: String,
    #[serde(default)]
    docs: Option<bool>,
    #[serde(default)]
    base: Option<bool>,
    #[serde(default, rename = "fresh")]
    _fresh: Option<bool>,
    #[serde(default)]
    worktree: Option<String>,
    #[serde(default)]
    members: Option<bool>,
    #[serde(default)]
    within: Option<String>,
    #[serde(default)]
    handles: Option<bool>,
}

fn decode_outline(args: &Value) -> Result<OutlineArgs, ArgsError> {
    let a: OutlineArgs = decode_as(args)?;
    if !rel_ok(&a.path) {
        return Err(arg_err(
            "path",
            "a file of this project, relative to its root (no leading /, no ..)",
        ));
    }
    worktree_ok(&a.worktree)?;
    Ok(a)
}

struct OutlineTool;

impl Tool<SearchCtx> for OutlineTool {
    fn name(&self) -> &'static str {
        "outline"
    }

    fn description(&self) -> &'static str {
        "The definitions in one file, in order, with their line ranges and nesting (methods under their class or \
         impl; a markdown file's headings, by level). Fields, variants and imports are counts in the row of their type. \
         Cheaper than reading the file. Pass your worktree when you work in one."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "minLength": 1, "maxLength": 500, "description": "a file of this project, relative to its root"},
                "docs": {"type": "boolean", "description": "add each definition's first doc line; true by default"},
                "base": base_schema(),
                "fresh": {"type": "boolean", "description": "accepted as for read: an outline is always the full one"},
                "members": {"type": "boolean", "description": "fields, variants and imports as rows of their own"},
                "within": {"type": "string", "maxLength": 200, "description": "only the definition of this name and what is in it"},
                "handles": handles_schema(),
                "worktree": worktree_schema()
            },
            "required": ["path"],
            "additionalProperties": false
        })
    }

    fn check(&self, args: &Value) -> Result<(), ArgsError> {
        decode_outline(args).map(drop)
    }

    fn call<'a>(&'a self, ctx: &'a SearchCtx, args: Value) -> BoxFuture<'a, ToolResult> {
        Box::pin(async move {
            let a = match decode_outline(&args) {
                Ok(a) => a,
                Err(e) => return ToolResult::Err(e.into()),
            };
            let root = match view_root(ctx, a.worktree.as_deref()).await {
                Ok(r) => r,
                Err(e) => return ToolResult::Err(e),
            };
            let mut params = json!({"root": root, "path": a.path, "docs": a.docs.unwrap_or(true)});
            if let Some(b) = a.base {
                params["base"] = json!(b);
            }
            if let Some(session) = &ctx.session {
                params["session"] = json!(session);
            }
            match ctx.backend.call("search/outline", params).await {
                Ok(v) => match serde_json::from_value::<w::OutlineAnswer>(v.clone()) {
                    Ok(answer) => {
                        let handles = a.handles.unwrap_or(false);
                        let ranges = answer
                            .entries
                            .iter()
                            .map(|e| (answer.path.clone(), e.line_start, e.line_end))
                            .collect();
                        let hashes =
                            hashes_for(ctx, handles, &answer.fresh.view, &root, ranges).await;
                        ToolResult::Ok {
                            text: render_outline_view(
                                &answer,
                                ctx.handles
                                    .as_ref()
                                    .filter(|_| handles)
                                    .map(|at| (at, &hashes)),
                                OutlineView {
                                    members: a.members.unwrap_or(false),
                                    within: a.within.as_deref(),
                                },
                            ),
                            structured: Some(v),
                        }
                    }
                    Err(e) => ToolResult::Err(Fail::failed(e.to_string())),
                },
                Err(e) => ToolResult::Err(e),
            }
        })
    }
}

/// `search/map`'s text answer: the map (its last line has the counts and the estimate), then the freshness line.
pub fn render_map(a: &w::MapAnswer) -> String {
    map_text(a, true)
}

/// [`render_map`]; FULL is the user's answer, else an agent's short one.
fn map_text(a: &w::MapAnswer, full: bool) -> String {
    let mut out = format!("{}{}\n", caution(&a.fresh.view), a.text);
    short::end_structural(&mut out, &a.fresh, a.notice.as_deref(), full);
    out
}

/// `search/usages`' text answer: a head line with where NAME is defined and that the match is by name, then one line
/// per using file: `path:line  in <definition>  ×n  [lines …]`. With `names`, that for each name in turn (NAME is
/// then unused).
pub fn render_usages(name: &str, a: &w::UsagesAnswer) -> String {
    usages_text(name, a, None, true)
}

/// [`render_usages`] as an agent gets it: short, with each using file's line ending in the handle of that line.
pub fn render_usages_at(name: &str, a: &w::UsagesAnswer, marks: Marks<'_>) -> String {
    usages_text(name, a, marks, false)
}

fn usages_text(name: &str, a: &w::UsagesAnswer, marks: Marks<'_>, full: bool) -> String {
    let mut groups = a.by_name.iter().flatten();
    let found = !(a.defined.is_empty() && a.usages.is_empty())
        || groups.any(|g| !(g.defined.is_empty() && g.usages.is_empty()));
    let mut out = if found {
        caution(&a.fresh.view)
    } else {
        String::new()
    };
    match &a.by_name {
        Some(groups) => {
            for g in groups {
                usage_lines(&mut out, &g.name, &g.defined, &g.usages, &a.fresh, marks);
            }
        }
        None => usage_lines(&mut out, name, &a.defined, &a.usages, &a.fresh, marks),
    }
    if let Some(next) = &a.next {
        out.push_str(&format!("more: cursor {}\n", next.as_str()));
    }
    short::end_structural(&mut out, &a.fresh, a.notice.as_deref(), full);
    out
}

/// One name's head line and its using files.
fn usage_lines(
    out: &mut String,
    name: &str,
    defined: &[w::SymbolHit],
    usages: &[w::Usage],
    fresh: &w::Fresh,
    marks: Marks<'_>,
) {
    let defined = if defined.is_empty() {
        "no definition in the index".to_string()
    } else {
        let places: Vec<String> = defined
            .iter()
            .map(|d| format!("{}:{}-{}", d.path, d.line_start, d.line_end))
            .collect();
        format!("defined at {}", places.join(", "))
    };
    out.push_str(&format!("{name}: {defined}; usages by name only\n"));
    if usages.is_empty() {
        out.push_str(&nothing(&fresh.view, "no usages"));
    }
    for u in usages {
        let lines: Vec<String> = u.lines.iter().map(u32::to_string).collect();
        out.push_str(&format!(
            "{}:{}  in {}  ×{}  [lines {}]{}{}\n",
            u.path,
            u.line,
            u.enclosing.as_deref().unwrap_or("(top level)"),
            u.n,
            lines.join(", "),
            source_mark(u.source),
            handle_tail(marks, &u.path, None, u.line, u.line)
        ));
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MapArgs {
    #[serde(default)]
    budget: Option<u32>,
    #[serde(default)]
    focus: Option<Vec<String>>,
    #[serde(default)]
    names: Option<Vec<String>>,
    #[serde(default)]
    scope: Option<w::MapScope>,
    #[serde(default)]
    base: Option<bool>,
    #[serde(default)]
    worktree: Option<String>,
}

fn decode_map(args: &Value) -> Result<MapArgs, ArgsError> {
    let a: MapArgs = decode_as(args)?;
    if a.budget.is_some_and(|b| !(256..=32_000).contains(&b)) {
        return Err(arg_err("budget", "256 to 32,000 tokens"));
    }
    if a.focus
        .as_ref()
        .is_some_and(|f| f.len() > 50 || !f.iter().all(|p| rel_ok(p)))
    {
        return Err(arg_err(
            "focus",
            "at most 50 files of this project, relative to its root (no leading /, no ..)",
        ));
    }
    if a.names
        .as_ref()
        .is_some_and(|n| n.len() > 50 || n.iter().any(|x| x.is_empty() || x.chars().count() > 200))
    {
        return Err(arg_err("names", "at most 50 names of 1 to 200 characters"));
    }
    worktree_ok(&a.worktree)?;
    Ok(a)
}

struct RepoMap;

impl Tool<SearchCtx> for RepoMap {
    fn name(&self) -> &'static str {
        "repo_map"
    }

    fn description(&self) -> &'static str {
        "A map of this project for a first look: the most-referenced files and their key definitions (signatures \
         only), ranked by how the code refers to itself, cut to a token budget. Give focus files to centre it on what \
         you are working on. Pass your worktree when you work in one."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "budget": {"type": "integer", "minimum": 256, "maximum": 32000, "description": "tokens the map may take; 2000 by default"},
                "focus": {"type": "array", "items": {"type": "string", "maxLength": 500}, "maxItems": 50, "description": "files you are working on (relative paths); the map ranks what they use and what uses them first, and leaves them out of the listing"},
                "names": {"type": "array", "items": {"type": "string", "maxLength": 200}, "maxItems": 50, "description": "identifiers you care about; their definitions rank higher"},
                "scope": {"type": "string", "enum": ["code", "all"], "description": "code by default (tests and docs left out)"},
                "base": base_schema(),
                "worktree": worktree_schema()
            },
            "additionalProperties": false
        })
    }

    fn check(&self, args: &Value) -> Result<(), ArgsError> {
        decode_map(args).map(drop)
    }

    fn call<'a>(&'a self, ctx: &'a SearchCtx, args: Value) -> BoxFuture<'a, ToolResult> {
        Box::pin(async move {
            let a = match decode_map(&args) {
                Ok(a) => a,
                Err(e) => return ToolResult::Err(e.into()),
            };
            let root = match view_root(ctx, a.worktree.as_deref()).await {
                Ok(r) => r,
                Err(e) => return ToolResult::Err(e),
            };
            let mut params = json!({"root": root});
            for (key, v) in [
                ("budget", json!(a.budget)),
                ("focus", json!(a.focus)),
                ("names", json!(a.names)),
                ("scope", json!(a.scope)),
                ("base", json!(a.base)),
            ] {
                if !v.is_null() {
                    params[key] = v;
                }
            }
            match ctx.backend.call("search/map", params).await {
                Ok(v) => match serde_json::from_value::<w::MapAnswer>(v.clone()) {
                    Ok(answer) => ToolResult::Ok {
                        text: map_text(&answer, false),
                        structured: Some(v),
                    },
                    Err(e) => ToolResult::Err(Fail::failed(e.to_string())),
                },
                Err(e) => ToolResult::Err(e),
            }
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UsagesArgs {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    names: Option<Vec<String>>,
    #[serde(default)]
    scope: Option<w::Scope>,
    #[serde(default)]
    #[serde(rename = "limit")]
    k: Option<u32>,
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    base: Option<bool>,
    #[serde(default)]
    include: Option<Vec<String>>,
    #[serde(default)]
    exclude: Option<Vec<String>>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    worktree: Option<String>,
    #[serde(default)]
    handles: Option<bool>,
}

fn decode_usages(args: &Value) -> Result<UsagesArgs, ArgsError> {
    let mut a: UsagesArgs = decode_as(args)?;
    names_ok(&a.name, &a.names)?;
    if a.k.is_some_and(|k| !(1..=100).contains(&k)) {
        return Err(arg_err("limit", "1 to 100"));
    }
    globs_ok("include", &a.include)?;
    globs_ok("exclude", &a.exclude)?;
    if let Some(p) = &a.path {
        if !rel_ok(p) {
            return Err(arg_err(
                "path",
                "a file, a folder or a glob of this project, relative to its root (no leading /, no ..)",
            ));
        }
        if a.include.is_some() {
            return Err(arg_err(
                "path",
                "path or include, not both: path is one include glob",
            ));
        }
        a.include = Some(path_globs(p));
    }
    worktree_ok(&a.worktree)?;
    Ok(a)
}

struct FindUsages;

impl Tool<SearchCtx> for FindUsages {
    fn name(&self) -> &'static str {
        "find_usages"
    }

    fn description(&self) -> &'static str {
        "Where a name is used, by name only (no type resolution: same-named things in other scopes show up too). \
         Grouped by the definition that uses it, ranked by how central the using file is. Several names: `names` (up \
         to 20, each answered under its own). Pass your worktree when you work in one."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "name": {"type": "string", "minLength": 1, "maxLength": 200},
                "names": names_schema(),
                "scope": {"type": "string", "enum": ["code", "tests", "docs", "all"], "description": "all by default; tests ranked after code"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 100, "description": "how many places; 20 by default"},
                "cursor": {"type": "string", "maxLength": 100, "description": "the `next` an answer ended with: the page after it (one name)"},
                "path": {"type": "string", "minLength": 1, "maxLength": 500, "description": "a file, folder or glob to keep to, as in search; not with `include`"},
                "include": globs_schema("only usages in files that match one of these globs (`*.rs` at any depth, `src/` everything below)"),
                "exclude": globs_schema("never usages in files that match one of these globs"),
                "base": base_schema(),
                "handles": handles_schema(),
                "worktree": worktree_schema()
            },
            "additionalProperties": false
        })
    }

    fn check(&self, args: &Value) -> Result<(), ArgsError> {
        decode_usages(args).map(drop)
    }

    fn call<'a>(&'a self, ctx: &'a SearchCtx, args: Value) -> BoxFuture<'a, ToolResult> {
        Box::pin(async move {
            let a = match decode_usages(&args) {
                Ok(a) => a,
                Err(e) => return ToolResult::Err(e.into()),
            };
            let root = match view_root(ctx, a.worktree.as_deref()).await {
                Ok(r) => r,
                Err(e) => return ToolResult::Err(e),
            };
            let mut params = json!({"root": root});
            for (key, v) in [
                ("name", json!(a.name)),
                ("names", json!(a.names)),
                ("scope", json!(a.scope)),
                // the method calls it `limit` too
                ("limit", json!(a.k)),
                ("cursor", json!(a.cursor)),
                ("base", json!(a.base)),
                ("include", json!(a.include)),
                ("exclude", json!(a.exclude)),
                ("session", json!(ctx.session)),
            ] {
                if !v.is_null() {
                    params[key] = v;
                }
            }
            match ctx.backend.call("search/usages", params).await {
                Ok(v) => match serde_json::from_value::<w::UsagesAnswer>(v.clone()) {
                    Ok(answer) => {
                        let ranges = answer
                            .usages
                            .iter()
                            .chain(answer.by_name.iter().flatten().flat_map(|g| &g.usages))
                            .map(|u| (u.path.clone(), u.line, u.line))
                            .collect();
                        let handles = a.handles.unwrap_or(false);
                        let hashes =
                            hashes_for(ctx, handles, &answer.fresh.view, &root, ranges).await;
                        ToolResult::Ok {
                            text: render_usages_at(
                                a.name.as_deref().unwrap_or(""),
                                &answer,
                                ctx.handles
                                    .as_ref()
                                    .filter(|_| handles)
                                    .map(|at| (at, &hashes)),
                            ),
                            structured: Some(v),
                        }
                    }
                    Err(e) => ToolResult::Err(Fail::failed(e.to_string())),
                },
                Err(e) => ToolResult::Err(e),
            }
        })
    }
}

/// No arguments.
fn no_args(args: &Value) -> Result<(), ArgsError> {
    match args {
        Value::Null => Ok(()),
        Value::Object(m) if m.is_empty() => Ok(()),
        Value::Object(m) => Err(arg_err(
            m.keys().next().map_or("", String::as_str),
            "takes no arguments",
        )),
        _ => Err(arg_err("", "an object")),
    }
}

/// `search/list` for an agent (§11A: agents see every root's index, and change none).
struct IndexList;

impl Tool<SearchCtx> for IndexList {
    fn name(&self) -> &'static str {
        "index_list"
    }

    fn description(&self) -> &'static str {
        "Every project this machine keeps a search index of: its state (idle, running, paused, stopped), why it waits, \
         and its files, chunks and size. Read only: pausing, stopping and deleting an index are the user's."
    }

    fn input_schema(&self) -> Value {
        json!({"type": "object", "properties": {}, "additionalProperties": false})
    }

    fn check(&self, args: &Value) -> Result<(), ArgsError> {
        no_args(args)
    }

    fn call<'a>(&'a self, ctx: &'a SearchCtx, args: Value) -> BoxFuture<'a, ToolResult> {
        Box::pin(async move {
            if let Err(e) = no_args(&args) {
                return ToolResult::Err(e.into());
            }
            match ctx.backend.call("search/list", json!({})).await {
                Ok(v) => match serde_json::from_value::<w::ListAnswer>(v.clone()) {
                    Ok(a) => ToolResult::Ok {
                        text: render_roots(&a.roots),
                        structured: Some(v),
                    },
                    Err(e) => ToolResult::Err(Fail::failed(e.to_string())),
                },
                Err(e) => ToolResult::Err(e),
            }
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusArgs {
    #[serde(default)]
    worktree: Option<String>,
}

fn decode_status(args: &Value) -> Result<StatusArgs, ArgsError> {
    let a: StatusArgs = match args {
        Value::Null => StatusArgs { worktree: None },
        args => decode_as(args)?,
    };
    worktree_ok(&a.worktree)?;
    Ok(a)
}

/// `search/status` of this project for an agent.
struct IndexStatus;

impl Tool<SearchCtx> for IndexStatus {
    fn name(&self) -> &'static str {
        "index_status"
    }

    fn description(&self) -> &'static str {
        "This project's search index: its state and why it waits, files and chunks, the models that have vectors, and \
         where vectors come from. Read only. Pass `worktree` for the project of a worktree or of a repository nested in \
         your folder."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {"worktree": worktree_schema()},
            "additionalProperties": false
        })
    }

    fn check(&self, args: &Value) -> Result<(), ArgsError> {
        decode_status(args).map(drop)
    }

    fn call<'a>(&'a self, ctx: &'a SearchCtx, args: Value) -> BoxFuture<'a, ToolResult> {
        Box::pin(async move {
            let a = match decode_status(&args) {
                Ok(a) => a,
                Err(e) => return ToolResult::Err(e.into()),
            };
            let root = match view_root(ctx, a.worktree.as_deref()).await {
                Ok(r) => r,
                Err(e) => return ToolResult::Err(e),
            };
            match ctx
                .backend
                .call("search/status", json!({"root": root}))
                .await
            {
                Ok(v) => match serde_json::from_value::<w::StatusAnswer>(v.clone()) {
                    Ok(a) => ToolResult::Ok {
                        text: render_status(&a),
                        structured: Some(v),
                    },
                    Err(e) => ToolResult::Err(Fail::failed(e.to_string())),
                },
                Err(e) => ToolResult::Err(e),
            }
        })
    }
}

/// A date in a commit line: the author time's day (UTC).
fn day(secs: i64) -> String {
    let mut s = stund::rfc3339(u64::try_from(secs).unwrap_or(0));
    s.truncate(10);
    s
}

/// `commits`' text: a line per commit (`sha  date  author  subject  [routes]`), its best hunk's first lines under it,
/// and the history's state last.
pub fn render_commits(a: &w::CommitsAnswer) -> String {
    let mut out = String::new();
    if a.commits.is_empty() {
        out.push_str("no commits\n");
    }
    for c in &a.commits {
        let short: String = c.sha.chars().take(12).collect();
        out.push_str(&format!(
            "{short}  {}  {}  {}",
            day(c.time),
            c.author,
            c.subject
        ));
        if let Some(ch) = &c.change {
            out.push_str(&format!("  ({ch}"));
            if let Some(p) = &c.path {
                out.push_str(&format!(" in {p}"));
            }
            out.push(')');
        }
        if !c.routes.is_empty() {
            out.push_str(&format!("  [{}]", c.routes.join(", ")));
        }
        out.push('\n');
        if let Some(t) = &c.task {
            out.push_str(&format!("    task {t}"));
            if let Some(p) = &c.plan {
                out.push_str(&format!(" of {p}"));
            }
            out.push('\n');
        }
        if let Some(h) = &c.hunk {
            out.push_str(&format!("    {}:{}-{}\n", h.path, h.line_start, h.line_end));
            for line in h.text.lines().take(4) {
                out.push_str("      ");
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    out.push('\n');
    let h = &a.history;
    out.push_str(&format!("history: {} commits", h.commits));
    if h.missing > 0 {
        out.push_str(&format!(
            "; {} vectors to make ({}); their text is still found by keyword and path search",
            h.missing,
            h.waiting.as_deref().unwrap_or("embedding")
        ));
    }
    out.push('\n');
    out.push_str(&notice_line(a.notice.as_deref()));
    out
}

/// `commit`'s text: the message, the files with their status, then the hunks.
pub fn render_commit(a: &w::CommitAnswer) -> String {
    let mut out = format!(
        "{}  {}  {}{}\n\n{}\n",
        a.sha,
        day(a.time),
        a.author,
        if a.merge { "  (merge)" } else { "" },
        a.subject
    );
    if !a.body.is_empty() {
        out.push('\n');
        out.push_str(&a.body);
        out.push('\n');
    }
    out.push('\n');
    for f in &a.files {
        match &f.old_path {
            Some(o) => out.push_str(&format!("{}  {o} -> {}", f.status, f.path)),
            None => out.push_str(&format!("{}  {}", f.status, f.path)),
        }
        if f.treat != "embed" {
            out.push_str(&format!("  ({})", f.treat));
        }
        out.push('\n');
    }
    if a.cut {
        out.push_str("(a wide commit: the hunks of its first 50 files only)\n");
    }
    for h in &a.hunks {
        out.push_str(&format!("\n{}:{}-{}\n", h.path, h.line_start, h.line_end));
        out.push_str(&h.text);
        if !h.text.ends_with('\n') {
            out.push('\n');
        }
    }
    if a.notice.is_some() {
        out.push('\n');
    }
    out.push_str(&notice_line(a.notice.as_deref()));
    out
}

/// `search/commits` with PARAMS, as a tool's answer.
async fn commits_call(ctx: &SearchCtx, params: Value) -> ToolResult {
    match ctx.backend.call("search/commits", params).await {
        Ok(v) => match serde_json::from_value::<w::CommitsAnswer>(v.clone()) {
            Ok(answer) => ToolResult::Ok {
                text: render_commits(&answer),
                structured: Some(v),
            },
            Err(e) => ToolResult::Err(Fail::failed(e.to_string())),
        },
        Err(e) => ToolResult::Err(e),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommitsArgs {
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    symbol: Option<String>,
    #[serde(default)]
    author: Option<String>,
    #[serde(default)]
    since: Option<i64>,
    #[serde(default)]
    until: Option<i64>,
    #[serde(default, rename = "ref")]
    git_ref: Option<String>,
    #[serde(default)]
    exact: Option<bool>,
    #[serde(default)]
    #[serde(rename = "limit")]
    k: Option<u32>,
    #[serde(default)]
    worktree: Option<String>,
}

fn decode_commits(args: &Value) -> Result<CommitsArgs, ArgsError> {
    let a: CommitsArgs = decode_as(args)?;
    if a.query
        .as_ref()
        .is_some_and(|q| q.trim().is_empty() || q.len() > 2000)
    {
        return Err(arg_err("query", "a question of 1 to 2000 characters"));
    }
    if a.path.as_ref().is_some_and(|p| !rel_ok(p)) {
        return Err(arg_err("path", "a relative path inside the project"));
    }
    for (key, v) in [("symbol", &a.symbol), ("author", &a.author)] {
        if v.as_ref()
            .is_some_and(|s| s.is_empty() || s.chars().count() > 200)
        {
            return Err(arg_err(key, "1 to 200 characters"));
        }
    }
    if a.k.is_some_and(|k| !(1..=100).contains(&k)) {
        return Err(arg_err("limit", "1 to 100"));
    }
    if a.git_ref.as_ref().is_some_and(|r| {
        r.is_empty() || r.chars().count() > 200 || r.starts_with('-') || r.contains('\0')
    }) {
        return Err(arg_err("ref", "a branch or tag name, 1 to 200 characters"));
    }
    worktree_ok(&a.worktree)?;
    Ok(a)
}

/// `search/commits` for an agent: the project's history.
struct Commits;

impl Tool<SearchCtx> for Commits {
    fn name(&self) -> &'static str {
        "commits"
    }

    fn description(&self) -> &'static str {
        "Search this project's history: commits ranked over their messages and changed lines (`query`: why something \
         changed), or the commits that touched a file through its renames (`path`), a definition's life (`symbol`: \
         added, changed, removed), by `author` or time (`since`/`until`, seconds). Each with its best hunk and, when \
         the work graph has it, its task. Pass your worktree when you work in one."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "a question about why or when something changed"},
                "path": {"type": "string", "description": "a file, relative to the project: the commits that touched it"},
                "symbol": {"type": "string", "description": "a definition's name: the commits that added, changed or removed it"},
                "author": {"type": "string", "description": "part of the author's name"},
                "since": {"type": "integer", "description": "author time, seconds since the epoch"},
                "until": {"type": "integer"},
                "ref": {"type": "string", "maxLength": 200, "description": "only the commits this branch or tag reaches"},
                "exact": {"type": "boolean", "description": "with symbol: git's own line history of the definition (git log -L), at most 50 commits"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 100, "description": "how many commits; 10 by default"},
                "worktree": worktree_schema()
            },
            "additionalProperties": false
        })
    }

    fn check(&self, args: &Value) -> Result<(), ArgsError> {
        decode_commits(args).map(drop)
    }

    fn call<'a>(&'a self, ctx: &'a SearchCtx, args: Value) -> BoxFuture<'a, ToolResult> {
        Box::pin(async move {
            let a = match decode_commits(&args) {
                Ok(a) => a,
                Err(e) => return ToolResult::Err(e.into()),
            };
            let root = match view_root(ctx, a.worktree.as_deref()).await {
                Ok(r) => r,
                Err(e) => return ToolResult::Err(e),
            };
            let mut params = json!({"root": root});
            for (key, v) in [
                ("query", json!(a.query)),
                ("path", json!(a.path)),
                ("symbol", json!(a.symbol)),
                ("author", json!(a.author)),
                ("since", json!(a.since)),
                ("until", json!(a.until)),
                ("ref", json!(a.git_ref)),
                ("exact", json!(a.exact)),
                ("k", json!(a.k)),
            ] {
                if !v.is_null() {
                    params[key] = v;
                }
            }
            commits_call(ctx, params).await
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommitArgs {
    sha: String,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    worktree: Option<String>,
}

fn decode_commit(args: &Value) -> Result<CommitArgs, ArgsError> {
    let a: CommitArgs = decode_as(args)?;
    if a.sha.is_empty() || a.sha.len() > 64 {
        return Err(arg_err(
            "sha",
            "a sha, or a prefix of four or more characters",
        ));
    }
    if a.query.as_ref().is_some_and(|q| q.len() > 2000) {
        return Err(arg_err("query", "at most 2000 characters"));
    }
    worktree_ok(&a.worktree)?;
    Ok(a)
}

/// `search/commit` for an agent: one commit of the history.
struct CommitTool;

impl Tool<SearchCtx> for CommitTool {
    fn name(&self) -> &'static str {
        "commit"
    }

    fn description(&self) -> &'static str {
        "One commit of this project's history: its message, author, files (with how history keeps each) and changed \
         lines. With `query`, only the hunks that hold one of its words. Pass your worktree when you work in one."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "sha": {"type": "string", "minLength": 1, "maxLength": 64, "description": "a sha, or a prefix of four or more characters that names one commit"},
                "query": {"type": "string", "description": "keep only the hunks that hold one of these words"},
                "worktree": worktree_schema()
            },
            "required": ["sha"],
            "additionalProperties": false
        })
    }

    fn check(&self, args: &Value) -> Result<(), ArgsError> {
        decode_commit(args).map(drop)
    }

    fn call<'a>(&'a self, ctx: &'a SearchCtx, args: Value) -> BoxFuture<'a, ToolResult> {
        Box::pin(async move {
            let a = match decode_commit(&args) {
                Ok(a) => a,
                Err(e) => return ToolResult::Err(e.into()),
            };
            let root = match view_root(ctx, a.worktree.as_deref()).await {
                Ok(r) => r,
                Err(e) => return ToolResult::Err(e),
            };
            let mut params = json!({"root": root, "sha": a.sha});
            if let Some(q) = a.query {
                params["query"] = json!(q);
            }
            match ctx.backend.call("search/commit", params).await {
                Ok(v) => match serde_json::from_value::<w::CommitAnswer>(v.clone()) {
                    Ok(answer) => ToolResult::Ok {
                        text: render_commit(&answer),
                        structured: Some(v),
                    },
                    Err(e) => ToolResult::Err(Fail::failed(e.to_string())),
                },
                Err(e) => ToolResult::Err(e),
            }
        })
    }
}

/// `search/why`'s text: the verdict on a file and the rule that made it.
pub fn render_why(path: &str, a: &w::WhyAnswer) -> String {
    let verdict = match a.verdict {
        w::WhyVerdict::Index => "indexed",
        w::WhyVerdict::NoEmbed => "kept for keyword and name search, not embedded",
        w::WhyVerdict::Ignored => "ignored",
        w::WhyVerdict::Unknown => "not known",
    };
    let layer = match a.layer {
        w::WhyLayer::Builtin => "built-in",
        w::WhyLayer::Repo => "repo",
        w::WhyLayer::User => "user",
    };
    let list = match a.list {
        w::WhyList::Include => "include",
        w::WhyList::Ignore => "ignore",
        w::WhyList::NoEmbed => "no-embed",
        w::WhyList::Default => "default",
    };
    let said = match &a.rule {
        Some(rule) => format!("{path}: {verdict} by the {layer}'s {list} list: {rule}\n"),
        None => format!("{path}: {verdict} (no rule matched; {layer} {list})\n"),
    };
    said + &notice_line(a.notice.as_deref())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WhyArgs {
    path: String,
    #[serde(default)]
    worktree: Option<String>,
}

fn decode_why(args: &Value) -> Result<WhyArgs, ArgsError> {
    let a: WhyArgs = decode_as(args)?;
    if !rel_ok(&a.path) {
        return Err(arg_err(
            "path",
            "a file of this project, relative to its root (no leading /, no ..)",
        ));
    }
    worktree_ok(&a.worktree)?;
    Ok(a)
}

/// `search/why` for an agent: why a file is or is not indexed.
struct Why;

impl Tool<SearchCtx> for Why {
    fn name(&self) -> &'static str {
        "why"
    }

    fn description(&self) -> &'static str {
        "Why a file is or is not in the search index: the layer (built-in, repo, user) and the rule that decided it \
         (also: git does not list it, or its content is a secret). Pass your worktree when you work in one."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "minLength": 1, "maxLength": 500, "description": "a file, relative to the project"},
                "worktree": worktree_schema()
            },
            "required": ["path"],
            "additionalProperties": false
        })
    }

    fn check(&self, args: &Value) -> Result<(), ArgsError> {
        decode_why(args).map(drop)
    }

    fn call<'a>(&'a self, ctx: &'a SearchCtx, args: Value) -> BoxFuture<'a, ToolResult> {
        Box::pin(async move {
            let a = match decode_why(&args) {
                Ok(a) => a,
                Err(e) => return ToolResult::Err(e.into()),
            };
            let root = match view_root(ctx, a.worktree.as_deref()).await {
                Ok(r) => r,
                Err(e) => return ToolResult::Err(e),
            };
            let params = json!({"root": root, "path": a.path});
            match ctx.backend.call("search/why", params).await {
                Ok(v) => match serde_json::from_value::<w::WhyAnswer>(v.clone()) {
                    Ok(answer) => ToolResult::Ok {
                        text: render_why(&a.path, &answer),
                        structured: Some(v),
                    },
                    Err(e) => ToolResult::Err(Fail::failed(e.to_string())),
                },
                Err(e) => ToolResult::Err(e),
            }
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SymbolAtArgs {
    file: String,
    line: u32,
    #[serde(default)]
    worktree: Option<String>,
}

fn decode_symbol_at(args: &Value) -> Result<SymbolAtArgs, ArgsError> {
    let a: SymbolAtArgs = decode_as(args)?;
    if !rel_ok(&a.file) {
        return Err(arg_err(
            "file",
            "a file of this project, relative to its root (no leading /, no ..)",
        ));
    }
    if a.line == 0 {
        return Err(arg_err("line", "lines count from 1"));
    }
    worktree_ok(&a.worktree)?;
    Ok(a)
}

/// `search/symbol-at` for an agent: the definition around a line.
struct SymbolAt;

impl Tool<SearchCtx> for SymbolAt {
    fn name(&self) -> &'static str {
        "symbol_at"
    }

    fn description(&self) -> &'static str {
        "The innermost definition that holds a line of a file (read from disk, up to 2 MB). Pass your worktree when \
         you work in one."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "file": {"type": "string", "minLength": 1, "maxLength": 500, "description": "a file, relative to the project"},
                "line": {"type": "integer", "minimum": 1, "description": "from 1"},
                "worktree": worktree_schema()
            },
            "required": ["file", "line"],
            "additionalProperties": false
        })
    }

    fn check(&self, args: &Value) -> Result<(), ArgsError> {
        decode_symbol_at(args).map(drop)
    }

    fn call<'a>(&'a self, ctx: &'a SearchCtx, args: Value) -> BoxFuture<'a, ToolResult> {
        Box::pin(async move {
            let a = match decode_symbol_at(&args) {
                Ok(a) => a,
                Err(e) => return ToolResult::Err(e.into()),
            };
            let root = match view_root(ctx, a.worktree.as_deref()).await {
                Ok(r) => r,
                Err(e) => return ToolResult::Err(e),
            };
            let params = json!({"root": root, "file": a.file, "line": a.line});
            match ctx.backend.call("search/symbol-at", params).await {
                Ok(v) => match serde_json::from_value::<w::SymbolAt>(v.clone()) {
                    Ok(answer) => ToolResult::Ok {
                        text: format!(
                            "{}:{}: {}\n{}",
                            a.file,
                            a.line,
                            answer.name.as_deref().unwrap_or("no definition"),
                            notice_line(answer.notice.as_deref())
                        ),
                        structured: Some(v),
                    },
                    Err(e) => ToolResult::Err(Fail::failed(e.to_string())),
                },
                Err(e) => ToolResult::Err(e),
            }
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FilesArgs {
    query: String,
    #[serde(default)]
    limit: Option<u32>,
    #[serde(default)]
    worktree: Option<String>,
}

fn decode_files(args: &Value) -> Result<FilesArgs, ArgsError> {
    let a: FilesArgs = decode_as(args)?;
    let n = a.query.chars().count();
    if n == 0 || n > 200 {
        return Err(arg_err("query", "1 to 200 characters"));
    }
    if a.limit.is_some_and(|k| !(1..=100).contains(&k)) {
        return Err(arg_err("limit", "1 to 100"));
    }
    worktree_ok(&a.worktree)?;
    Ok(a)
}

/// `search/files` for an agent (MCP tiers design §5): the project's file names ranked for the words, with no view.
struct FilesTool;

impl Tool<SearchCtx> for FilesTool {
    fn name(&self) -> &'static str {
        "files"
    }

    fn description(&self) -> &'static str {
        "Where a file is by its name: the project's file paths that hold every word (case-insensitive), a name that \
         starts with the first word first, at most 100. The same files and ignore rules as the Explorer. Pass your \
         worktree when you work in one."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "minLength": 1, "maxLength": 200, "description": "words of the path"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 100, "description": "how many files; 100 by default"},
                "worktree": worktree_schema()
            },
            "required": ["query"],
            "additionalProperties": false
        })
    }

    fn check(&self, args: &Value) -> Result<(), ArgsError> {
        decode_files(args).map(drop)
    }

    fn call<'a>(&'a self, ctx: &'a SearchCtx, args: Value) -> BoxFuture<'a, ToolResult> {
        Box::pin(async move {
            let a = match decode_files(&args) {
                Ok(a) => a,
                Err(e) => return ToolResult::Err(e.into()),
            };
            let root = match view_root(ctx, a.worktree.as_deref()).await {
                Ok(r) => r,
                Err(e) => return ToolResult::Err(e),
            };
            let params = json!({"root": root, "query": a.query});
            match ctx.backend.call("search/files", params).await {
                Ok(mut v) => match serde_json::from_value::<w::FilesAnswer>(v.clone()) {
                    Ok(mut answer) => {
                        if let Some(n) = a.limit {
                            answer.files.truncate(n as usize);
                            v["files"] = json!(answer.files);
                        }
                        let mut text: String =
                            answer.files.iter().map(|p| format!("{p}\n")).collect();
                        if text.is_empty() {
                            text.push_str("no file name matches\n");
                        }
                        text.push_str(&notice_line(answer.notice.as_deref()));
                        ToolResult::Ok {
                            text,
                            structured: Some(v),
                        }
                    }
                    Err(e) => ToolResult::Err(Fail::failed(e.to_string())),
                },
                Err(e) => ToolResult::Err(e),
            }
        })
    }
}

/// `search/scope-bases`' text: the branch menu of the `branch` git scope.
pub fn render_scope_bases(a: &w::ScopeBases) -> String {
    let mut out = String::new();
    match (&a.current, a.detached) {
        (Some(c), _) => out.push_str(&format!("branch: {c}\n")),
        (None, true) => out.push_str("HEAD is detached\n"),
        (None, false) => out.push_str("no branch yet\n"),
    }
    if let Some(u) = &a.upstream {
        out.push_str(&format!("upstream: {u}\n"));
    }
    if let Some(d) = &a.default {
        out.push_str(&format!("default base: {d}\n"));
    }
    if !a.recent.is_empty() {
        out.push_str(&format!("recent: {}\n", a.recent.join(", ")));
    }
    out
}

/// `search/scope-bases` for an agent: the bases `git_scope: branch` can take.
struct ScopeBasesTool;

impl Tool<SearchCtx> for ScopeBasesTool {
    fn name(&self) -> &'static str {
        "scope_bases"
    }

    fn description(&self) -> &'static str {
        "The branch menu for `git_scope: branch` in search: the current branch, its upstream, the base used when none \
         is given, and the branches most recently committed to."
    }

    fn input_schema(&self) -> Value {
        json!({"type": "object", "properties": {}, "additionalProperties": false})
    }

    fn check(&self, args: &Value) -> Result<(), ArgsError> {
        no_args(args)
    }

    fn call<'a>(&'a self, ctx: &'a SearchCtx, args: Value) -> BoxFuture<'a, ToolResult> {
        Box::pin(async move {
            if let Err(e) = no_args(&args) {
                return ToolResult::Err(e.into());
            }
            match ctx
                .backend
                .call("search/scope-bases", json!({"root": ctx.root}))
                .await
            {
                Ok(v) => match serde_json::from_value::<w::ScopeBases>(v.clone()) {
                    Ok(a) => ToolResult::Ok {
                        text: render_scope_bases(&a),
                        structured: Some(v),
                    },
                    Err(e) => ToolResult::Err(Fail::failed(e.to_string())),
                },
                Err(e) => ToolResult::Err(e),
            }
        })
    }
}

/// One saved or recent search as a line: `mode: typed  [scope; include …; exclude …]`.
fn search_line(s: &w::SearchSpec) -> String {
    let mode = match &s.query {
        w::FindQuery::Text { .. } => "text",
        w::FindQuery::Symbol { .. } => "symbol",
        w::FindQuery::Meaning { .. } => "meaning",
        w::FindQuery::Pattern { .. } => "pattern",
    };
    let mut notes: Vec<String> = Vec::new();
    if let Some(sc) = &s.scope {
        notes.push(
            match sc.kind {
                w::ScopeKind::Project => "project",
                w::ScopeKind::File => "file",
                w::ScopeKind::Open => "open",
                w::ScopeKind::Changed => "changed",
                w::ScopeKind::Staged => "staged",
                w::ScopeKind::Branch => "branch",
            }
            .to_string(),
        );
    }
    if let Some(i) = s.include.as_ref().filter(|i| !i.is_empty()) {
        notes.push(format!("include {}", i.join(", ")));
    }
    if let Some(e) = s.exclude.as_ref().filter(|e| !e.is_empty()) {
        notes.push(format!("exclude {}", e.join(", ")));
    }
    let tail = if notes.is_empty() {
        String::new()
    } else {
        format!("  [{}]", notes.join("; "))
    };
    format!("{mode}: {}{tail}", s.query.typed())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchesArgs {
    #[serde(default)]
    kind: Option<SearchesKind>,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum SearchesKind {
    Recent,
    Saved,
}

/// The recent and the saved searches of this project, read only.
struct Searches;

impl Tool<SearchCtx> for Searches {
    fn name(&self) -> &'static str {
        "searches"
    }

    fn description(&self) -> &'static str {
        "The searches the user ran (`recent`, the default) or saved (`saved`, with the project's own) in this \
         project's Search view. Read only."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "kind": {"type": "string", "enum": ["recent", "saved"], "description": "recent by default"}
            },
            "additionalProperties": false
        })
    }

    fn check(&self, args: &Value) -> Result<(), ArgsError> {
        decode_as::<SearchesArgs>(args).map(drop)
    }

    fn call<'a>(&'a self, ctx: &'a SearchCtx, args: Value) -> BoxFuture<'a, ToolResult> {
        Box::pin(async move {
            let a: SearchesArgs = match decode_as(&args) {
                Ok(a) => a,
                Err(e) => return ToolResult::Err(e.into()),
            };
            let params = json!({"root": ctx.root});
            if a.kind == Some(SearchesKind::Saved) {
                return match ctx.backend.call("search/saved/list", params).await {
                    Ok(v) => match serde_json::from_value::<w::SavedList>(v.clone()) {
                        Ok(l) => {
                            let mut text = String::new();
                            for s in &l.saved {
                                let pinned = if s.pinned { " (pinned)" } else { "" };
                                text.push_str(&format!(
                                    "{}{pinned}: {}\n",
                                    s.name,
                                    search_line(&s.search)
                                ));
                            }
                            for p in &l.problems {
                                text.push_str(&format!("refused: {p}\n"));
                            }
                            if text.is_empty() {
                                text.push_str("no saved searches\n");
                            }
                            ToolResult::Ok {
                                text,
                                structured: Some(v),
                            }
                        }
                        Err(e) => ToolResult::Err(Fail::failed(e.to_string())),
                    },
                    Err(e) => ToolResult::Err(e),
                };
            }
            match ctx.backend.call("search/recent", params).await {
                Ok(v) => match serde_json::from_value::<w::RecentAnswer>(v.clone()) {
                    Ok(r) => {
                        let mut text: String = r
                            .recent
                            .iter()
                            .map(|s| format!("{}\n", search_line(s)))
                            .collect();
                        if text.is_empty() {
                            text.push_str("no recent searches\n");
                        }
                        ToolResult::Ok {
                            text,
                            structured: Some(v),
                        }
                    }
                    Err(e) => ToolResult::Err(Fail::failed(e.to_string())),
                },
                Err(e) => ToolResult::Err(e),
            }
        })
    }
}

/// The tools of a search socket: `search`, `files`, `symbols`, `outline`, `repo_map`, `find_usages`, the history's
/// `commits` and `commit`, the index's `index_list` and `index_status` (read only: no tool pauses, stops or deletes an
/// index), and `why`, `symbol_at`, `scope_bases` and `searches`.
pub fn tools() -> Arc<[Box<dyn Tool<SearchCtx>>]> {
    search_tools().into()
}

fn search_tools() -> Vec<Box<dyn Tool<SearchCtx>>> {
    let all: Vec<Box<dyn Tool<SearchCtx>>> = vec![
        Box::new(Search),
        Box::new(FilesTool),
        Box::new(Symbols),
        Box::new(OutlineTool),
        Box::new(RepoMap),
        Box::new(FindUsages),
        Box::new(Commits),
        Box::new(CommitTool),
        Box::new(IndexList),
        Box::new(IndexStatus),
        Box::new(Why),
        Box::new(SymbolAt),
        Box::new(ScopeBasesTool),
        Box::new(Searches),
    ];
    all.into_iter()
        .map(|t| Box::new(Capped(t)) as Box<dyn Tool<SearchCtx>>)
        .collect()
}

/// A tool whose `limit` over the schema's maximum gives the maximum, and the answer says so.
struct Capped(Box<dyn Tool<SearchCtx>>);

impl Capped {
    /// ARGS with the limit no more than the maximum, and the line that says it was cut.
    fn capped(&self, mut args: Value) -> (Value, Option<String>) {
        let max = self.0.input_schema()["properties"]["limit"]["maximum"].as_u64();
        if let (Some(max), Some(n)) = (max, args.get("limit").and_then(Value::as_u64))
            && n > max
        {
            args["limit"] = json!(max);
            return (
                args,
                Some(format!(
                    "limit {n} is over the maximum {max}: {max} are given\n"
                )),
            );
        }
        (args, None)
    }
}

impl Tool<SearchCtx> for Capped {
    fn name(&self) -> &str {
        self.0.name()
    }

    fn description(&self) -> &str {
        self.0.description()
    }

    fn input_schema(&self) -> Value {
        self.0.input_schema()
    }

    fn output_schema(&self) -> Option<Value> {
        self.0.output_schema()
    }

    fn read_only(&self) -> bool {
        self.0.read_only()
    }

    fn always_load(&self) -> bool {
        self.0.always_load()
    }

    fn check(&self, args: &Value) -> Result<(), ArgsError> {
        self.0.check(&self.capped(args.clone()).0)
    }

    fn call<'a>(&'a self, ctx: &'a SearchCtx, args: Value) -> BoxFuture<'a, ToolResult> {
        let (args, note) = self.capped(args);
        Box::pin(async move {
            let answer = self.0.call(ctx, args).await;
            match (note, answer) {
                (Some(note), ToolResult::Ok { text, structured }) => ToolResult::Ok {
                    text: text + &note,
                    structured,
                },
                (
                    Some(note),
                    ToolResult::Rich {
                        text,
                        structured,
                        content,
                        meta,
                    },
                ) => ToolResult::Rich {
                    text: text + &note,
                    structured,
                    content,
                    meta,
                },
                (_, answer) => answer,
            }
        })
    }
}

/// What `read` asks (`code op=read`): a file's lines, or a symbol, or a handle; never two of them.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    path: Option<String>,
    lines: Option<String>,
    symbol: Option<String>,
    handle: Option<String>,
    fresh: Option<bool>,
    full: Option<bool>,
    numbers: Option<bool>,
    worktree: Option<String>,
}

fn decode_read(args: &Value) -> Result<ReadArgs, ArgsError> {
    let a: ReadArgs = decode_as(args)?;
    worktree_ok(&a.worktree)?;
    if let Some(h) = &a.handle {
        if a.path.is_some() || a.symbol.is_some() || a.lines.is_some() {
            return Err(arg_err(
                "handle",
                "a handle names its file and lines: give no path, symbol or lines",
            ));
        }
        if hefill::handle::Handle::parse(h).is_none() {
            return Err(arg_err(
                "handle",
                "a handle as an earlier answer gave it (H:path:A-B@hash or path@A-B hash)",
            ));
        }
        return Ok(a);
    }
    if let Some(p) = &a.path
        && !rel_ok(p)
    {
        return Err(arg_err(
            "path",
            "a file of this project, relative to its root (no leading /, no ..)",
        ));
    }
    if let Some(s) = &a.symbol {
        if a.lines.is_some() {
            return Err(arg_err("lines", "a symbol names its lines: give no lines"));
        }
        if s.is_empty() || s.len() > 200 {
            return Err(arg_err(
                "symbol",
                "a definition's name of 1 to 200 characters",
            ));
        }
    } else if a.path.is_none() {
        return Err(arg_err("path", "give a path, a symbol or a handle"));
    }
    if let Some(l) = &a.lines {
        let range = l
            .split_once('-')
            .and_then(|(s, e)| Some((s.parse::<u32>().ok()?, e.parse::<u32>().ok()?)));
        if !range.is_some_and(|(s, e)| s >= 1 && e >= s) {
            return Err(arg_err("lines", "A-B: line numbers from 1, A not after B"));
        }
    }
    Ok(a)
}

/// The `read` tool of `code`: a range of a file's text, with its handle, or what changed in it since the agent was sent it.
struct Read;

impl Tool<SearchCtx> for Read {
    fn name(&self) -> &'static str {
        "read"
    }

    fn description(&self) -> &'static str {
        "Read lines of a file, a symbol or a handle: the lines as the file has them (`numbers` puts a number on each), \
         then `@A-B PROOF`, which change takes as `at: \"PATH@A-B PROOF\"`. A large range of several definitions \
         answers folded (signatures, one line for each body, no proof); `full` sends every line."
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "a file, relative to the project"},
                "lines": {"type": "string", "description": "A-B: the lines of the file (with `path`)"},
                "symbol": {"type": "string", "description": "a definition's name (with `path` to name its file)"},
                "handle": {"type": "string", "description": "a handle (H:…) of an earlier answer"},
                "fresh": {"type": "boolean", "description": "you lost an earlier answer"},
                "full": {"type": "boolean", "description": "every line, also of a large range"},
                "numbers": {"type": "boolean", "description": "a number on each line"},
                "worktree": worktree_schema()
            },
            "additionalProperties": false
        })
    }

    fn check(&self, args: &Value) -> Result<(), ArgsError> {
        decode_read(args).map(drop)
    }

    fn call<'a>(&'a self, ctx: &'a SearchCtx, args: Value) -> BoxFuture<'a, ToolResult> {
        Box::pin(async move {
            let a = match decode_read(&args) {
                Ok(a) => a,
                Err(e) => return ToolResult::Err(e.into()),
            };
            let root = match view_root(ctx, a.worktree.as_deref()).await {
                Ok(r) => r,
                Err(e) => return ToolResult::Err(e),
            };
            let params = strip_nulls(json!({
                "root": root,
                "session": ctx.session,
                "path": a.path,
                "lines": a.lines,
                "symbol": a.symbol,
                "handle": a.handle,
                "fresh": a.fresh,
                // folded unless every line was asked for
                "fold": (!a.full.unwrap_or(false)).then_some(true),
                "numbers": a.numbers,
            }));
            match ctx.backend.call("search/read", params).await {
                Ok(v) => match serde_json::from_value::<w::ReadAnswer>(v) {
                    Ok(answer) => ToolResult::Ok {
                        // a line of its own, after the lines of the file
                        text: match answer.notice.as_deref() {
                            Some(n) => format!("{}\n\n{}", answer.text, notice_line(Some(n))),
                            None => answer.text,
                        },
                        structured: None,
                    },
                    Err(e) => ToolResult::Err(Fail::failed(e.to_string())),
                },
                Err(e) => ToolResult::Err(e),
            }
        })
    }
}

/// The tools of the `code` tool: the search tools and `read`.
pub fn code_tools() -> Arc<[Box<dyn Tool<SearchCtx>>]> {
    let mut list = search_tools();
    list.push(Box::new(Read));
    list.into()
}

/// The search tool each op of the hub's `code` tool runs (`verk::code::OPS` lists the ops; a test in `ratatoskr` keeps
/// the two lists equal).
pub const CODE_OPS: [(&str, &str); 15] = [
    ("search", "search"),
    ("files", "files"),
    ("symbols", "symbols"),
    ("outline", "outline"),
    ("read", "read"),
    ("map", "repo_map"),
    ("usages", "find_usages"),
    ("commits", "commits"),
    ("commit", "commit"),
    ("index", "index_list"),
    ("status", "index_status"),
    ("why", "why"),
    ("at", "symbol_at"),
    ("bases", "scope_bases"),
    ("searches", "searches"),
];

/// The project root and the worktree a question about DIR is asked with: the main worktree that `git worktree list` names
/// first, and the toplevel of DIR as the `worktree` when it is another one of them (the hub answers with that worktree's
/// view over the root's index). A folder that is no git work tree is its own root, with no worktree.
pub async fn code_root(dir: PathBuf) -> (PathBuf, Option<String>) {
    let fallback = dir.clone();
    code_root_found(dir).await.unwrap_or((fallback, None))
}

/// Why git gave no checkout for a folder, in git's own words or the system's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoCheckout {
    pub why: String,
    /// Whether the same call gets the same answer until the user changes something. False for a git that was stopped or
    /// that the system could not start just now.
    pub lasting: bool,
}

/// [`code_root`] that says why git gave no checkout for DIR.
pub async fn code_root_found(dir: PathBuf) -> Result<(PathBuf, Option<String>), NoCheckout> {
    eykt::clock::blocking(move |b| {
        let git = |args: &[&str]| -> Result<String, NoCheckout> {
            let out = stofn::proc::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .env("GIT_OPTIONAL_LOCKS", "0")
                .output(b)
                .map_err(|e| NoCheckout {
                    why: format!("git did not run: {e}"),
                    lasting: matches!(
                        e.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
                    ),
                })?;
            if out.status.success() {
                return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
            }
            let said = String::from_utf8_lossy(&out.stderr);
            let said = said.lines().map(str::trim).find(|l| !l.is_empty());
            Err(match (out.status.code(), said) {
                (Some(_), Some(said)) => NoCheckout {
                    why: said.to_owned(),
                    lasting: true,
                },
                _ => NoCheckout {
                    why: format!("git ended with {}", out.status),
                    lasting: out.status.code().is_some(),
                },
            })
        };
        let top = PathBuf::from(git(&["rev-parse", "--show-toplevel"])?.trim());
        let list = git(&["worktree", "list", "--porcelain"])?;
        let main = list
            .lines()
            .find_map(|l| l.strip_prefix("worktree "))
            .map(PathBuf::from)
            .ok_or_else(|| NoCheckout {
                why: "`git worktree list` names no checkout".to_owned(),
                lasting: true,
            })?;
        let same = |a: &Path, b2: &Path| {
            matches!((eitri::fs::canonicalize(b, a), eitri::fs::canonicalize(b, b2)), (Ok(x), Ok(y)) if x == y)
        };
        Ok(if same(&top, &main) {
            (main, None)
        } else {
            (main, Some(top.display().to_string()))
        })
    })
    .await
    .unwrap_or_else(|e| {
        Err(NoCheckout {
            why: format!("git did not answer: {e}"),
            lasting: false,
        })
    })
}

/// The op OP of the `code` tool with ARGS, answered by the search tool it names on CTX: the arguments are checked as the
/// tool checks them, and the answer is the tool's.
pub async fn code_op(
    ctx: &SearchCtx,
    tools: &[Box<dyn Tool<SearchCtx>>],
    op: &str,
    args: Value,
) -> ToolResult {
    let Some((_, name)) = CODE_OPS.iter().find(|(o, _)| *o == op) else {
        return ToolResult::Err(Fail::not_found(format!("code has no op {op}")));
    };
    let Some(tool) = tools.iter().find(|t| t.name() == *name) else {
        return ToolResult::Err(Fail::refused(format!(
            "code op {op}: the tool {name} is not served"
        )));
    };
    if let Err(e) = tool.check(&args) {
        return ToolResult::Err(e.into());
    }
    tool.call(ctx, args).await
}

#[cfg(test)]
mod tests;

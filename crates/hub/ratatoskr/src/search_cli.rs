//! `ratatoskr search …`: Hrafn from a terminal and for agents outside drgnx. A user client of the running hub (`ensure`d
//! first), so the checks are the hub's. `bin/drgnx search` runs it with the same arguments.
//!
//! - `search index ROOT [--rebuild] [--now]`: `search/index`.
//! - `search query ROOT QUESTION… [-k N] [--scope code|tests|docs|all] [--mode auto|text|regex|name|pattern|meaning]
//!   [--json]`: `search/query`, printed as the MCP tool prints it, or as the method's answer with `--json`.
//! - `search symbols ROOT NAME [--match auto|exact|prefix|contains|regex] [--kind K]… [--path GLOB] [--scope S] [-k N]
//!   [--json]`: `search/symbols`, printed as the MCP `symbols` tool prints it.
//! - `search outline ROOT PATH [--no-docs] [--json]`: `search/outline`, printed as the MCP `outline` tool prints it.
//! - `search why ROOT PATH [--json]`: `search/why`: which layer and rule decide whether PATH is indexed.
//! - `search map ROOT [--budget N] [--focus PATH]… [--name ID]… [--scope code|all] [--json]`: `search/map`, printed as
//!   the MCP `repo_map` tool prints it.
//! - `search usages ROOT NAME [--scope S] [-k N] [--json]`: `search/usages`, printed as the MCP `find_usages` tool
//!   prints it.
//! - `search commits ROOT [WORD…] [--path P] [--symbol NAME] [--author A] [-k N] [--json]`: `search/commits`, the
//!   project's history, printed as the MCP `commits` tool prints it.
//! - `search model import MODEL FROM`: `search/model-import`, MODEL's files from the folder FROM (the air-gapped
//!   install).
//! - `search mcp [ROOT]`: the MCP search tools on stdio, pinned to ROOT (the working folder by default); their questions
//!   go to the hub. Outside agents run it (`docs/guide/agents.md`).
//!
//! Exit 0 when the hub did what was asked, 1 when it answered with an error (its text on stderr), 2 for arguments that do
//! not parse.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use runstav::methods::search as w;
use runstav::paths::Env;
use serde_json::json;

use crate::cli::ENSURE_TIMEOUT;
use crate::client::Client;
use crate::search::mcp::{
    Backend, SearchCtx, render, render_commits, render_map, render_outline, render_symbols,
    render_usages,
};

/// How long one call to the hub may take: a first query builds the index.
const CALL: Duration = Duration::from_secs(120);

#[derive(Debug, PartialEq, Eq)]
pub enum SearchCommand {
    Index {
        root: PathBuf,
        rebuild: bool,
        now: bool,
    },
    Query {
        root: PathBuf,
        text: String,
        scope: Option<String>,
        k: Option<u32>,
        /// `--mode`: auto (default), text, regex, name, pattern, meaning.
        mode: Option<String>,
        json: bool,
    },
    Mcp {
        root: Option<PathBuf>,
    },
    Symbols {
        root: PathBuf,
        name: String,
        mode: Option<String>,
        kinds: Vec<String>,
        path: Option<String>,
        scope: Option<String>,
        k: Option<u32>,
        json: bool,
    },
    Outline {
        root: PathBuf,
        path: String,
        docs: bool,
        json: bool,
    },
    Why {
        root: PathBuf,
        path: String,
        json: bool,
    },
    Map {
        root: PathBuf,
        budget: Option<u32>,
        focus: Vec<String>,
        names: Vec<String>,
        scope: Option<String>,
        json: bool,
    },
    Usages {
        root: PathBuf,
        name: String,
        scope: Option<String>,
        k: Option<u32>,
        json: bool,
    },
    /// ROOT's history (`search/commits`): QUERY words and the narrowing options.
    Commits {
        root: PathBuf,
        query: Option<String>,
        path: Option<String>,
        symbol: Option<String>,
        author: Option<String>,
        k: Option<u32>,
        json: bool,
    },
    /// A vector pack of the repo's vectors (`search/export`).
    Export {
        root: PathBuf,
        out: Option<PathBuf>,
        branch: Option<String>,
        all_trees: bool,
        /// `--history`: the history's rows and vectors too.
        history: bool,
    },
    /// A vector pack merged into the machine's cache (`search/import`).
    Import {
        file: PathBuf,
        root: Option<PathBuf>,
        keep_all: bool,
    },
    /// `eval gen|run|compare` (`crate::eval_cli`): needs no hub.
    Eval(crate::eval_cli::EvalCommand),
    /// Every root's index (`search/list`).
    List {
        json: bool,
    },
    /// One root's index (`search/status`), the working folder's without ROOT.
    Status {
        root: Option<PathBuf>,
        json: bool,
    },
    /// `pause`, `resume` or `stop` of ROOT's index, or of every root's with `--all`.
    Manage {
        verb: Verb,
        root: Option<PathBuf>,
        all: bool,
    },
    /// `download MODEL --consent-bytes N`: the consent to a model's (or the local engine's) download and the download
    /// itself (`search/model-download`); N must be the bytes the hub names. Without N (sent as 0) the hub refuses and
    /// lists each file, its bytes, the total and the command to run.
    Download {
        model: String,
        bytes: u64,
    },
    /// `model import MODEL FROM`: MODEL's files from the folder FROM on this machine (`search/model-import`), the
    /// air-gapped install.
    ModelImport {
        model: String,
        from: PathBuf,
    },
    /// ROOT's index removed (`search/delete`); asks first unless YES.
    Delete {
        root: PathBuf,
        yes: bool,
    },
}

/// What `search pause|resume|stop` does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verb {
    Pause,
    Resume,
    Stop,
}

impl Verb {
    pub fn method(self) -> &'static str {
        match self {
            Verb::Pause => "search/pause",
            Verb::Resume => "search/resume",
            Verb::Stop => "search/stop",
        }
    }
}

/// Whether `search delete ROOT` goes on: with YES at once; else the question on OUT and a `y` answer from INPUT, which
/// only a terminal (TTY) can give.
pub fn confirm_delete(
    root: &str,
    yes: bool,
    tty: bool,
    input: &mut dyn std::io::BufRead,
    out: &mut dyn std::io::Write,
) -> bool {
    if yes {
        return true;
    }
    if !tty {
        crate::soft::done(
            writeln!(
                out,
                "search delete {root}: not a terminal to ask; run it with --yes to delete"
            ),
            "writeln",
        );
        return false;
    }
    crate::soft::done(
        write!(
            out,
            "Delete the index of {root} (its store, packs and the vectors no other root holds)? [y/N] "
        ),
        "write",
    );
    crate::soft::done(out.flush(), "search_cli");
    let mut answer = String::new();
    if input.read_line(&mut answer).is_err() {
        return false;
    }
    matches!(answer.trim(), "y" | "Y" | "yes")
}

/// The arguments after `search`.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> villa::Result<SearchCommand> {
    use lexopt::Arg::{Long, Short, Value as Word};
    use lexopt::ValueExt;
    let mut p = lexopt::Parser::from_args(args);
    let e = |e: lexopt::Error| villa::Error::invalid(e.to_string());
    let name = match p.next().map_err(e)? {
        Some(Word(v)) => v.string().map_err(e)?,
        Some(other) => return Err(villa::Error::invalid(other.unexpected().to_string())),
        None => {
            return Err(villa::Error::invalid(
                "search needs a subcommand: index, query, mcp, export, import or eval",
            ));
        }
    };
    if name == "eval" {
        return crate::eval_cli::parse(p.raw_args().map_err(e)?.collect()).map(SearchCommand::Eval);
    }
    if name == "commits" {
        return parse_commits(p);
    }
    if name == "model" {
        let mut words = Vec::new();
        while let Some(arg) = p.next().map_err(e)? {
            match arg {
                Word(v) => words.push(v.string().map_err(e)?),
                other => return Err(villa::Error::invalid(other.unexpected().to_string())),
            }
        }
        return match words.as_slice() {
            [verb, model, from] if verb == "import" => Ok(SearchCommand::ModelImport {
                model: model.clone(),
                from: from.into(),
            }),
            _ => Err(villa::Error::invalid(
                "search model import MODEL FROM: a model id and the folder its files are in",
            )),
        };
    }
    if ![
        "index", "query", "mcp", "symbols", "outline", "why", "map", "usages", "export", "import",
        "download",
    ]
    .contains(&name.as_str())
    {
        return parse_manage(&name, p);
    }
    let (mut rebuild, mut now, mut json, mut scope, mut k) = (false, false, false, None, None);
    let (mut mode, mut kinds, mut glob, mut docs) = (None, Vec::new(), None, true);
    let (mut budget, mut focus, mut names) = (None, Vec::new(), Vec::new());
    let (mut out, mut branch, mut all_trees, mut keep_all) = (None, None, false, false);
    let mut history = false;
    let mut consent: Option<u64> = None;
    let asks = matches!(name.as_str(), "query" | "symbols" | "usages");
    let mut words: Vec<String> = Vec::new();
    while let Some(arg) = p.next().map_err(e)? {
        match arg {
            Long("out") if name == "export" => {
                out = Some(PathBuf::from(p.value().map_err(e)?));
            }
            Long("branch") if name == "export" => {
                branch = Some(p.value().map_err(e)?.string().map_err(e)?)
            }
            Long("all-trees") if name == "export" => all_trees = true,
            Long("history") if name == "export" => history = true,
            Long("keep-all") if name == "import" => keep_all = true,
            Long("consent-bytes") if name == "download" => {
                consent = Some(p.value().map_err(e)?.parse().map_err(e)?);
            }
            Long("rebuild") if name == "index" => rebuild = true,
            Long("now") if name == "index" => now = true,
            Long("json") if asks || name == "outline" || name == "why" || name == "map" => {
                json = true
            }
            Long("budget") if name == "map" => {
                let b: u32 = p.value().map_err(e)?.parse().map_err(e)?;
                if !(256..=32_000).contains(&b) {
                    return Err(villa::Error::invalid("--budget is 256 to 32000 tokens"));
                }
                budget = Some(b);
            }
            Long("focus") if name == "map" => {
                focus.push(p.value().map_err(e)?.string().map_err(e)?)
            }
            Long("name") if name == "map" => names.push(p.value().map_err(e)?.string().map_err(e)?),
            Long("scope") if name == "map" => {
                let s = p.value().map_err(e)?.string().map_err(e)?;
                if !["code", "all"].contains(&s.as_str()) {
                    return Err(villa::Error::invalid(format!(
                        "--scope is code or all, not {s:?}"
                    )));
                }
                scope = Some(s);
            }
            Long("match") if name == "symbols" => {
                let m = p.value().map_err(e)?.string().map_err(e)?;
                if !["auto", "exact", "prefix", "contains", "regex"].contains(&m.as_str()) {
                    return Err(villa::Error::invalid(format!(
                        "--match is auto, exact, prefix, contains or regex, not {m:?}"
                    )));
                }
                mode = Some(m);
            }
            Long("mode") if name == "query" => {
                let m = p.value().map_err(e)?.string().map_err(e)?;
                if !["auto", "text", "regex", "name", "pattern", "meaning"].contains(&m.as_str()) {
                    return Err(villa::Error::invalid(format!(
                        "--mode is auto, text, regex, name, pattern or meaning, not {m:?}"
                    )));
                }
                mode = Some(m);
            }
            Long("kind") if name == "symbols" => {
                kinds.push(p.value().map_err(e)?.string().map_err(e)?)
            }
            Long("path") if name == "symbols" => {
                glob = Some(p.value().map_err(e)?.string().map_err(e)?)
            }
            Long("no-docs") if name == "outline" => docs = false,
            Long("scope") if asks => {
                let s = p.value().map_err(e)?.string().map_err(e)?;
                if !["code", "tests", "docs", "all"].contains(&s.as_str()) {
                    return Err(villa::Error::invalid(format!(
                        "--scope is code, tests, docs or all, not {s:?}"
                    )));
                }
                scope = Some(s);
            }
            Short('k') if asks => {
                let n: u32 = p.value().map_err(e)?.parse().map_err(e)?;
                if !(1..=100).contains(&n) {
                    return Err(villa::Error::invalid("-k is 1 to 100"));
                }
                k = Some(n);
            }
            Word(v) => words.push(v.string().map_err(e)?),
            other => return Err(villa::Error::invalid(other.unexpected().to_string())),
        }
    }
    let mut words = words.into_iter();
    Ok(match name.as_str() {
        "index" => {
            let root = words
                .next()
                .ok_or_else(|| villa::Error::invalid("search index needs a project root"))?;
            if let Some(extra) = words.next() {
                return Err(villa::Error::invalid(format!(
                    "search index: unexpected argument {extra:?}"
                )));
            }
            SearchCommand::Index {
                root: root.into(),
                rebuild,
                now,
            }
        }
        "query" => {
            let root = words
                .next()
                .ok_or_else(|| villa::Error::invalid("search query needs a project root"))?;
            let text = words.collect::<Vec<_>>().join(" ");
            if text.trim().is_empty() {
                return Err(villa::Error::invalid("search query needs a question"));
            }
            SearchCommand::Query {
                root: root.into(),
                text,
                scope,
                k,
                mode,
                json,
            }
        }
        "symbols" => {
            let root = words
                .next()
                .ok_or_else(|| villa::Error::invalid("search symbols needs a project root"))?;
            let name = words
                .next()
                .ok_or_else(|| villa::Error::invalid("search symbols needs a name"))?;
            if let Some(extra) = words.next() {
                return Err(villa::Error::invalid(format!(
                    "search symbols: unexpected argument {extra:?}"
                )));
            }
            SearchCommand::Symbols {
                root: root.into(),
                name,
                mode,
                kinds,
                path: glob,
                scope,
                k,
                json,
            }
        }
        "outline" => {
            let root = words
                .next()
                .ok_or_else(|| villa::Error::invalid("search outline needs a project root"))?;
            let path = words
                .next()
                .ok_or_else(|| villa::Error::invalid("search outline needs a file"))?;
            if let Some(extra) = words.next() {
                return Err(villa::Error::invalid(format!(
                    "search outline: unexpected argument {extra:?}"
                )));
            }
            SearchCommand::Outline {
                root: root.into(),
                path,
                docs,
                json,
            }
        }
        "why" => {
            let root = words
                .next()
                .ok_or_else(|| villa::Error::invalid("search why needs a project root"))?;
            let path = words
                .next()
                .ok_or_else(|| villa::Error::invalid("search why needs a file"))?;
            if let Some(extra) = words.next() {
                return Err(villa::Error::invalid(format!(
                    "search why: unexpected argument {extra:?}"
                )));
            }
            SearchCommand::Why {
                root: root.into(),
                path,
                json,
            }
        }
        "map" => {
            let root = words
                .next()
                .ok_or_else(|| villa::Error::invalid("search map needs a project root"))?;
            if let Some(extra) = words.next() {
                return Err(villa::Error::invalid(format!(
                    "search map: unexpected argument {extra:?}"
                )));
            }
            SearchCommand::Map {
                root: root.into(),
                budget,
                focus,
                names,
                scope,
                json,
            }
        }
        "export" => {
            let root = words
                .next()
                .ok_or_else(|| villa::Error::invalid("search export needs a project root"))?;
            if let Some(extra) = words.next() {
                return Err(villa::Error::invalid(format!(
                    "search export: unexpected argument {extra:?}"
                )));
            }
            if all_trees && branch.is_some() {
                return Err(villa::Error::invalid(
                    "search export: --branch or --all-trees, not both",
                ));
            }
            SearchCommand::Export {
                root: root.into(),
                out,
                branch,
                all_trees,
                history,
            }
        }
        "download" => {
            let model = words
                .next()
                .ok_or_else(|| villa::Error::invalid("search download needs a model id"))?;
            // without --consent-bytes the hub answers with what the download fetches, its total and the command
            let bytes = consent.unwrap_or(0);
            if let Some(extra) = words.next() {
                return Err(villa::Error::invalid(format!(
                    "search download: unexpected argument {extra:?}"
                )));
            }
            SearchCommand::Download { model, bytes }
        }
        "import" => {
            let file = words
                .next()
                .ok_or_else(|| villa::Error::invalid("search import needs a pack file"))?;
            let root = words.next();
            if let Some(extra) = words.next() {
                return Err(villa::Error::invalid(format!(
                    "search import: unexpected argument {extra:?}"
                )));
            }
            SearchCommand::Import {
                file: file.into(),
                root: root.map(PathBuf::from),
                keep_all,
            }
        }
        "usages" => {
            let root = words
                .next()
                .ok_or_else(|| villa::Error::invalid("search usages needs a project root"))?;
            let name = words
                .next()
                .ok_or_else(|| villa::Error::invalid("search usages needs a name"))?;
            if let Some(extra) = words.next() {
                return Err(villa::Error::invalid(format!(
                    "search usages: unexpected argument {extra:?}"
                )));
            }
            SearchCommand::Usages {
                root: root.into(),
                name,
                scope,
                k,
                json,
            }
        }
        _ => {
            let root = words.next();
            if let Some(extra) = words.next() {
                return Err(villa::Error::invalid(format!(
                    "search mcp: unexpected argument {extra:?}"
                )));
            }
            SearchCommand::Mcp {
                root: root.map(PathBuf::from),
            }
        }
    })
}

/// `list`, `status`, `pause`, `resume`, `stop` and `delete` (Hrafn redesign §11A).
fn parse_manage(name: &str, mut p: lexopt::Parser) -> villa::Result<SearchCommand> {
    use lexopt::Arg::{Long, Value as Word};
    use lexopt::ValueExt;
    let verb = match name {
        "pause" => Some(Verb::Pause),
        "resume" => Some(Verb::Resume),
        "stop" => Some(Verb::Stop),
        "list" | "status" | "delete" => None,
        _ => {
            return Err(villa::Error::invalid(format!(
                "unknown search subcommand {name:?}"
            )));
        }
    };
    let e = |e: lexopt::Error| villa::Error::invalid(e.to_string());
    let (mut json, mut all, mut yes, mut words) = (false, false, false, Vec::new());
    while let Some(arg) = p.next().map_err(e)? {
        match arg {
            Long("json") if matches!(name, "list" | "status") => json = true,
            Long("all") if verb.is_some() => all = true,
            Long("yes") if name == "delete" => yes = true,
            Word(v) => words.push(PathBuf::from(v.string().map_err(e)?)),
            other => return Err(villa::Error::invalid(other.unexpected().to_string())),
        }
    }
    let max = if name == "list" { 0 } else { 1 };
    if words.len() > max {
        return Err(villa::Error::invalid(format!(
            "search {name}: unexpected argument {:?}",
            words[max]
        )));
    }
    let root = words.pop();
    Ok(match (name, verb) {
        ("list", _) => SearchCommand::List { json },
        ("status", _) => SearchCommand::Status { root, json },
        ("delete", _) => SearchCommand::Delete {
            root: root.ok_or_else(|| {
                villa::Error::invalid("search delete needs a project root (one at a time)")
            })?,
            yes,
        },
        (_, Some(verb)) => {
            if root.is_some() == all {
                return Err(villa::Error::invalid(format!(
                    "search {name} needs a project root or --all"
                )));
            }
            SearchCommand::Manage { verb, root, all }
        }
        _ => unreachable!("every name is matched above"),
    })
}

fn absolute(cwd: &Path, p: &Path) -> String {
    cwd.join(p).to_string_lossy().into_owned()
}

/// The hub's answers over its socket, one blocking call at a time off the runtime's threads.
struct ClientBackend {
    env: Env,
}

impl Backend for ClientBackend {
    fn query<'a>(
        &'a self,
        p: w::QueryParams,
    ) -> mimir::BoxFuture<'a, Result<w::QueryAnswer, String>> {
        Box::pin(async move {
            let env = self.env.clone();
            crate::clock::blocking(move || {
                let v = Client::user(&env, Duration::from_secs(5))
                    .and_then(|mut c| c.call("search/query", json!(p), CALL))
                    .map_err(|e| e.message().to_owned())?;
                serde_json::from_value(v).map_err(|e| e.to_string())
            })
            .await
            .map_err(|e| e.to_string())?
        })
    }

    fn call<'a>(
        &'a self,
        method: &'static str,
        params: serde_json::Value,
    ) -> mimir::BoxFuture<'a, Result<serde_json::Value, String>> {
        Box::pin(async move {
            if !crate::search::mcp::mcp_may_call(method) {
                return Err(crate::search::mcp::not_for_mcp(method));
            }
            let env = self.env.clone();
            crate::clock::blocking(move || {
                Client::user(&env, Duration::from_secs(5))
                    .and_then(|mut c| c.call(method, params, CALL))
            })
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.message().to_owned())
        })
    }
}

/// The MCP `search` tool on stdio, pinned to ROOT.
fn serve_mcp(env: &Env, root: PathBuf) -> i32 {
    let rt = match saman::Executor::new(1) {
        Ok(r) => r,
        Err(e) => {
            crate::soft::err_line(&format!("ratatoskr search: no runtime: {e}"));
            return 1;
        }
    };
    let ctx = Arc::new(SearchCtx {
        root,
        backend: Arc::new(ClientBackend { env: env.clone() }),
    });
    let end = rt.block_on(mimir::serve(
        ctx,
        crate::search::mcp::tools(),
        mimir::ServerInfo::default(),
        tokio::io::stdin(),
        tokio::io::stdout(),
        mimir::Limits::default(),
    ));
    tracing::debug!(?end, "search mcp ended");
    0
}

/// `search/why`'s text answer: `ignored by repo rule "vendor/**" (.drgnx/search.toml, ignore)`.
pub fn render_why(a: &w::WhyAnswer) -> String {
    let (layer, source) = match a.layer {
        w::WhyLayer::Builtin => ("built-in", "built-in defaults"),
        w::WhyLayer::Repo => ("repo", ".drgnx/search.toml"),
        w::WhyLayer::User => ("user", "search.rules"),
    };
    let list = match a.list {
        w::WhyList::Include => "include",
        w::WhyList::Ignore => "ignore",
        w::WhyList::NoEmbed => "no-embed",
        w::WhyList::Default => "default",
    };
    let by = match (&a.rule, a.list) {
        (Some(r), w::WhyList::Default) => format!("{r} (never indexed)"),
        (Some(r), _) => format!("{layer} rule {r:?} ({source}, {list})"),
        (None, w::WhyList::Include) => {
            format!("the {layer} include list: no line matches it ({source}, include)")
        }
        (None, _) => "no rule".to_string(),
    };
    let what = match (a.verdict, a.list) {
        (w::WhyVerdict::Ignored, _) => format!("ignored by {by}"),
        (w::WhyVerdict::NoEmbed, _) => format!("indexed without vectors by {by}"),
        (w::WhyVerdict::Index, w::WhyList::Default) => "indexed: no rule applies".to_string(),
        (w::WhyVerdict::Index, _) => format!("indexed: taken back by {by}"),
    };
    format!("{what}\n")
}

/// `search/export`'s text answer: the warning first, then where the pack is.
pub fn render_export(a: &w::ExportAnswer) -> String {
    format!(
        "{}\n\n{}\nsha256 {}, {} vectors\n",
        a.warning,
        a.path.as_str(),
        a.sha256,
        a.keys
    )
}

/// Roots, one a line: the state (and why it waits), the counts, the root.
pub fn render_roots(roots: &[w::RootInfo]) -> String {
    if roots.is_empty() {
        return "no index on this machine\n".into();
    }
    let mut out = String::new();
    for r in roots {
        let why = r
            .why
            .as_ref()
            .map_or_else(String::new, |w| format!(" ({})", w.text));
        out.push_str(&format!(
            "{:<8} {:>7} files {:>8} chunks {:>6} MiB  {}{why}\n",
            r.state,
            r.files,
            r.chunks,
            r.bytes >> 20,
            r.root
        ));
    }
    out
}

/// `search/status`'s text answer: the state and why, the counts, tier 2, the lag, the sources.
pub fn render_status(s: &w::StatusAnswer) -> String {
    let why = s
        .why
        .as_ref()
        .map_or_else(String::new, |w| format!(": {}", w.text));
    let mut out = format!(
        "{}{why}\n{} files, {} chunks; tier 2 {}, {} vectors written since the hub opened it\n",
        s.state, s.files, s.chunks, s.tier2, s.embedded
    );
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

/// `search/import`'s text answer: what was kept, and of which model.
pub fn render_import(a: &w::ImportAnswer) -> String {
    format!(
        "{} (model {}, fingerprint {})\n",
        crate::search::packs::summary(
            a.keys_in_pack,
            a.kept,
            a.already_had,
            a.skipped_unreferenced
        ),
        a.label,
        &a.fingerprint[..16.min(a.fingerprint.len())]
    )
}

/// METHOD's answer A as the MCP tool prints it (`search/index`'s as data); PARAMS are the call's.
/// `search commits ROOT [WORD…] [--path P] [--symbol NAME] [--author A] [-k N] [--json]`.
fn parse_commits(mut p: lexopt::Parser) -> villa::Result<SearchCommand> {
    use lexopt::Arg::{Long, Short, Value as Word};
    use lexopt::ValueExt;
    let e = |e: lexopt::Error| villa::Error::invalid(e.to_string());
    let (mut path, mut symbol, mut author, mut k, mut json) = (None, None, None, None, false);
    let mut words: Vec<String> = Vec::new();
    while let Some(arg) = p.next().map_err(e)? {
        match arg {
            Long("path") => path = Some(p.value().map_err(e)?.string().map_err(e)?),
            Long("symbol") => symbol = Some(p.value().map_err(e)?.string().map_err(e)?),
            Long("author") => author = Some(p.value().map_err(e)?.string().map_err(e)?),
            Long("json") => json = true,
            Short('k') => {
                let n: u32 = p.value().map_err(e)?.parse().map_err(e)?;
                if !(1..=100).contains(&n) {
                    return Err(villa::Error::invalid("-k is 1 to 100"));
                }
                k = Some(n);
            }
            Word(v) => words.push(v.string().map_err(e)?),
            other => return Err(villa::Error::invalid(other.unexpected().to_string())),
        }
    }
    let mut words = words.into_iter();
    let root = words
        .next()
        .ok_or_else(|| villa::Error::invalid("search commits needs a project root"))?;
    let query: Vec<String> = words.collect();
    if query.is_empty() && path.is_none() && symbol.is_none() && author.is_none() {
        return Err(villa::Error::invalid(
            "search commits needs a question, --path, --symbol or --author",
        ));
    }
    Ok(SearchCommand::Commits {
        root: root.into(),
        query: (!query.is_empty()).then(|| query.join(" ")),
        path,
        symbol,
        author,
        k,
        json,
    })
}

fn text(
    method: &str,
    params: &serde_json::Value,
    a: serde_json::Value,
) -> Result<String, serde_json::Error> {
    Ok(match method {
        "search/query" => render(&serde_json::from_value(a)?),
        "search/symbols" => render_symbols(&serde_json::from_value(a)?),
        "search/outline" => render_outline(&serde_json::from_value(a)?),
        "search/why" => render_why(&serde_json::from_value(a)?),
        "search/map" => render_map(&serde_json::from_value(a)?),
        "search/export" => render_export(&serde_json::from_value(a)?),
        "search/import" => render_import(&serde_json::from_value(a)?),
        "search/list" => render_roots(&serde_json::from_value::<w::ListAnswer>(a)?.roots),
        "search/pause" | "search/resume" | "search/stop" => {
            render_roots(&serde_json::from_value::<w::ManageAnswer>(a)?.roots)
        }
        "search/status" => render_status(&serde_json::from_value(a)?),
        "search/model-download" => {
            "the download started (or one is already running); `search status` shows the models\n"
                .into()
        }
        "search/model-import" => {
            let i: w::ModelImportAnswer = serde_json::from_value(a)?;
            let assets = if i.assets.is_empty() {
                String::new()
            } else {
                format!(" with {}", i.assets.join(", "))
            };
            format!("imported {} ({}){assets}\n", i.model, i.sha)
        }
        "search/delete" => {
            let d: w::DeleteAnswer = serde_json::from_value(a)?;
            format!(
                "deleted the index of {}: {} bytes, {} vectors no other root held, {} packs\n",
                d.root, d.bytes, d.vectors, d.packs
            )
        }
        "search/usages" => render_usages(
            params["name"].as_str().unwrap_or_default(),
            &serde_json::from_value(a)?,
        ),
        "search/commits" => render_commits(&serde_json::from_value(a)?),
        _ => format!("{a}\n"),
    })
}

pub fn run(env: &Env, cmd: SearchCommand) -> i32 {
    let cwd = match std::env::current_dir() {
        Ok(c) => c,
        Err(e) => {
            crate::soft::err_line(&format!("ratatoskr search: no working directory: {e}"));
            return 1;
        }
    };
    if let SearchCommand::Eval(e) = cmd {
        return crate::eval_cli::run(env, e);
    }
    let hub = crate::supervise::ensure_quiet(env, ENSURE_TIMEOUT);
    if hub != 0 {
        return hub;
    }
    let (method, params, json) = match &cmd {
        SearchCommand::Mcp { root } => {
            let root = root.as_ref().map_or(cwd.clone(), |r| cwd.join(r));
            return serve_mcp(env, root);
        }
        SearchCommand::Eval(_) => unreachable!("handled above"),
        SearchCommand::List { json } => ("search/list", json!({}), *json),
        SearchCommand::Status { root, json } => {
            let root = root.as_ref().map_or(cwd.clone(), |r| cwd.join(r));
            (
                "search/status",
                json!({"root": absolute(&cwd, &root)}),
                *json,
            )
        }
        SearchCommand::Manage { verb, root, all } => {
            let p = match root {
                Some(r) => json!({"root": absolute(&cwd, r)}),
                None => json!({"all": all}),
            };
            (verb.method(), p, false)
        }
        SearchCommand::Download { model, bytes } => (
            "search/model-download",
            json!({"model": model, "consent": {"bytes": bytes}}),
            false,
        ),
        SearchCommand::ModelImport { model, from } => (
            "search/model-import",
            json!({"model": model, "from": absolute(&cwd, from)}),
            false,
        ),
        SearchCommand::Delete { root, yes } => {
            use std::io::IsTerminal as _;
            let root = absolute(&cwd, root);
            let tty = std::io::stdin().is_terminal();
            let (mut input, mut out) = (std::io::stdin().lock(), annall::raw_err());
            if !confirm_delete(&root, *yes, tty, &mut input, &mut out) {
                return 1;
            }
            (
                "search/delete",
                json!({"root": root, "confirm": true}),
                false,
            )
        }
        SearchCommand::Export {
            root,
            out,
            branch,
            all_trees,
            history,
        } => {
            let mut p = json!({"root": absolute(&cwd, root)});
            if let Some(o) = out {
                p["out"] = json!(absolute(&cwd, o));
            }
            if let Some(b) = branch {
                p["branch"] = json!(b);
            }
            if *all_trees {
                p["all_trees"] = json!(true);
            }
            if *history {
                p["history"] = json!(true);
            }
            ("search/export", p, false)
        }
        SearchCommand::Import {
            file,
            root,
            keep_all,
        } => {
            let mut p = json!({"file": absolute(&cwd, file)});
            if let Some(r) = root {
                p["root"] = json!(absolute(&cwd, r));
            }
            if *keep_all {
                p["keep_all"] = json!(true);
            }
            ("search/import", p, false)
        }
        SearchCommand::Index { root, rebuild, now } => {
            let mut p = json!({"root": absolute(&cwd, root)});
            if *rebuild {
                p["rebuild"] = json!(true);
            }
            if *now {
                p["now"] = json!(true);
            }
            ("search/index", p, true)
        }
        SearchCommand::Query {
            root,
            text,
            scope,
            k,
            mode,
            json,
        } => {
            let mut p = json!({"root": absolute(&cwd, root), "text": text});
            if let Some(s) = scope {
                p["scope"] = json!(s);
            }
            if let Some(k) = k {
                p["k"] = json!(k);
            }
            if let Some(m) = mode {
                p["mode"] = json!(m);
            }
            ("search/query", p, *json)
        }
        SearchCommand::Symbols {
            root,
            name,
            mode,
            kinds,
            path,
            scope,
            k,
            json,
        } => {
            let mut p = json!({"root": absolute(&cwd, root), "name": name});
            if let Some(m) = mode {
                p["match"] = json!(m);
            }
            if !kinds.is_empty() {
                p["kind"] = json!(kinds);
            }
            if let Some(g) = path {
                p["path"] = json!(g);
            }
            if let Some(s) = scope {
                p["scope"] = json!(s);
            }
            if let Some(k) = k {
                p["k"] = json!(k);
            }
            ("search/symbols", p, *json)
        }
        SearchCommand::Outline {
            root,
            path,
            docs,
            json,
        } => (
            "search/outline",
            json!({"root": absolute(&cwd, root), "path": path, "docs": docs}),
            *json,
        ),
        SearchCommand::Why { root, path, json } => (
            "search/why",
            json!({"root": absolute(&cwd, root), "path": path}),
            *json,
        ),
        SearchCommand::Map {
            root,
            budget,
            focus,
            names,
            scope,
            json,
        } => {
            let mut p = json!({"root": absolute(&cwd, root)});
            if let Some(b) = budget {
                p["budget"] = json!(b);
            }
            if !focus.is_empty() {
                p["focus"] = json!(focus);
            }
            if !names.is_empty() {
                p["names"] = json!(names);
            }
            if let Some(s) = scope {
                p["scope"] = json!(s);
            }
            ("search/map", p, *json)
        }
        SearchCommand::Usages {
            root,
            name,
            scope,
            k,
            json,
        } => {
            let mut p = json!({"root": absolute(&cwd, root), "name": name});
            if let Some(s) = scope {
                p["scope"] = json!(s);
            }
            if let Some(k) = k {
                p["k"] = json!(k);
            }
            ("search/usages", p, *json)
        }
        SearchCommand::Commits {
            root,
            query,
            path,
            symbol,
            author,
            k,
            json,
        } => {
            let mut p = json!({"root": absolute(&cwd, root)});
            for (key, v) in [
                ("query", json!(query)),
                ("path", json!(path)),
                ("symbol", json!(symbol)),
                ("author", json!(author)),
                ("k", json!(k)),
            ] {
                if !v.is_null() {
                    p[key] = v;
                }
            }
            ("search/commits", p, *json)
        }
    };
    let answer = Client::user(env, Duration::from_secs(5))
        .and_then(|mut c| c.call(method, params.clone(), CALL));
    match answer {
        Ok(a) if json => {
            crate::soft::out_line(&a.to_string());
            0
        }
        Ok(a) => match text(method, &params, a) {
            Ok(t) => {
                crate::soft::out_text(&t);
                0
            }
            Err(e) => {
                crate::soft::err_line(&format!("ratatoskr search: {e}"));
                1
            }
        },
        Err(e) => {
            crate::soft::err_line(&format!("ratatoskr search: {e}"));
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str]) -> villa::Result<SearchCommand> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn the_three_subcommands_parse() {
        assert_eq!(
            p(&["index", "/r", "--rebuild"]).unwrap(),
            SearchCommand::Index {
                root: "/r".into(),
                rebuild: true,
                now: false
            }
        );
        assert_eq!(
            p(&["query", "/r", "where", "is", "it", "-k", "5"]).unwrap(),
            SearchCommand::Query {
                root: "/r".into(),
                text: "where is it".into(),
                scope: None,
                k: Some(5),
                mode: None,
                json: false
            }
        );
        assert_eq!(
            p(&["query", "/r", "fn_x", "--mode", "text"]).unwrap(),
            SearchCommand::Query {
                root: "/r".into(),
                text: "fn_x".into(),
                scope: None,
                k: None,
                mode: Some("text".into()),
                json: false
            }
        );
        assert!(p(&["query", "/r", "x", "--mode", "fuzzy"]).is_err());
        assert_eq!(p(&["mcp"]).unwrap(), SearchCommand::Mcp { root: None });
        assert!(p(&[]).is_err());
        assert!(p(&["query", "/r"]).is_err());
        assert!(p(&["index"]).is_err());
        assert!(p(&["query", "/r", "x", "--scope", "everything"]).is_err());
    }

    #[test]
    fn symbols_and_outline_parse() {
        assert_eq!(
            p(&[
                "symbols", "/r", "make_", "--match", "prefix", "--kind", "function", "--kind",
                "method", "--path", "src/*.rs", "-k", "3", "--json"
            ])
            .unwrap(),
            SearchCommand::Symbols {
                root: "/r".into(),
                name: "make_".into(),
                mode: Some("prefix".into()),
                kinds: vec!["function".into(), "method".into()],
                path: Some("src/*.rs".into()),
                scope: None,
                k: Some(3),
                json: true
            }
        );
        assert_eq!(
            p(&["outline", "/r", "src/a.rs", "--no-docs"]).unwrap(),
            SearchCommand::Outline {
                root: "/r".into(),
                path: "src/a.rs".into(),
                docs: false,
                json: false
            }
        );
        assert!(p(&["symbols", "/r"]).is_err());
        assert!(p(&["symbols", "/r", "x", "--match", "fuzzy"]).is_err());
        assert!(p(&["outline", "/r"]).is_err());
        assert!(p(&["outline", "/r", "a.rs", "--match", "exact"]).is_err());
    }

    #[test]
    fn why_parses_and_prints_the_layer_and_rule() {
        assert_eq!(
            p(&["why", "/r", "vendor/a.go", "--json"]).unwrap(),
            SearchCommand::Why {
                root: "/r".into(),
                path: "vendor/a.go".into(),
                json: true
            }
        );
        assert!(p(&["why", "/r"]).is_err());
        let a = |verdict, layer, list, rule: Option<&str>| w::WhyAnswer {
            verdict,
            layer,
            list,
            rule: rule.map(str::to_string),
        };
        assert_eq!(
            render_why(&a(
                w::WhyVerdict::Ignored,
                w::WhyLayer::Repo,
                w::WhyList::Ignore,
                Some("vendor/**")
            )),
            "ignored by repo rule \"vendor/**\" (.drgnx/search.toml, ignore)\n"
        );
        assert_eq!(
            render_why(&a(
                w::WhyVerdict::NoEmbed,
                w::WhyLayer::User,
                w::WhyList::NoEmbed,
                Some("*.json")
            )),
            "indexed without vectors by user rule \"*.json\" (search.rules, no-embed)\n"
        );
        assert_eq!(
            render_why(&a(
                w::WhyVerdict::Index,
                w::WhyLayer::Builtin,
                w::WhyList::Default,
                None
            )),
            "indexed: no rule applies\n"
        );
    }

    #[test]
    fn download_parses() {
        assert_eq!(
            p(&[
                "download",
                "qwen3-embedding-0.6b-q8_0",
                "--consent-bytes",
                "7"
            ])
            .unwrap(),
            SearchCommand::Download {
                model: "qwen3-embedding-0.6b-q8_0".into(),
                bytes: 7
            }
        );
        assert_eq!(
            p(&["download", "m"]).unwrap(),
            SearchCommand::Download {
                model: "m".into(),
                bytes: 0
            },
            "no consent asks the hub for the list"
        );
        assert!(p(&["download", "--consent-bytes", "7"]).is_err());
        assert!(p(&["download", "m", "--consent-bytes", "x"]).is_err());
        assert!(p(&["download", "m", "n", "--consent-bytes", "7"]).is_err());
    }

    #[test]
    fn model_import_parses() {
        assert_eq!(
            p(&["model", "import", "m", "/media/m"]).unwrap(),
            SearchCommand::ModelImport {
                model: "m".into(),
                from: "/media/m".into()
            }
        );
        assert!(p(&["model", "import", "m"]).is_err(), "no folder");
        assert!(p(&["model", "export", "m", "/x"]).is_err());
        assert!(p(&["model", "import", "m", "/x", "--yes"]).is_err());
    }

    #[test]
    fn commits_parse() {
        assert_eq!(
            p(&[
                "commits", "/r", "why", "is", "it", "--path", "a.rs", "-k", "3", "--json"
            ])
            .unwrap(),
            SearchCommand::Commits {
                root: "/r".into(),
                query: Some("why is it".into()),
                path: Some("a.rs".into()),
                symbol: None,
                author: None,
                k: Some(3),
                json: true
            }
        );
        assert!(p(&["commits", "/r"]).is_err(), "nothing to ask");
        assert!(p(&["commits"]).is_err());
    }

    #[test]
    fn export_and_import_parse() {
        assert_eq!(
            p(&["export", "/r", "--out", "/o.pack", "--branch", "main"]).unwrap(),
            SearchCommand::Export {
                root: "/r".into(),
                out: Some("/o.pack".into()),
                branch: Some("main".into()),
                all_trees: false,
                history: false
            }
        );
        assert_eq!(
            p(&["export", "/r", "--all-trees", "--history"]).unwrap(),
            SearchCommand::Export {
                root: "/r".into(),
                out: None,
                branch: None,
                all_trees: true,
                history: true
            }
        );
        assert_eq!(
            p(&["import", "/f.pack"]).unwrap(),
            SearchCommand::Import {
                file: "/f.pack".into(),
                root: None,
                keep_all: false
            }
        );
        assert_eq!(
            p(&["import", "/f.pack", "/r", "--keep-all"]).unwrap(),
            SearchCommand::Import {
                file: "/f.pack".into(),
                root: Some("/r".into()),
                keep_all: true
            }
        );
        assert!(p(&["export"]).is_err());
        assert!(p(&["import"]).is_err());
        assert!(p(&["export", "/r", "--keep-all"]).is_err());
        assert!(p(&["import", "/f", "--out", "/x"]).is_err());
        assert!(p(&["export", "/r", "--branch", "a", "--all-trees"]).is_err());
        assert!(p(&["import", "/f", "/r", "extra"]).is_err());
    }

    /// Task 23b. `delete` asks unless `--yes`, and only a terminal's `y` goes on; the other verbs take ROOT or `--all`.
    #[test]
    fn delete_asks_without_yes() {
        assert_eq!(
            p(&["delete", "/r"]).unwrap(),
            SearchCommand::Delete {
                root: "/r".into(),
                yes: false
            }
        );
        assert_eq!(
            p(&["delete", "/r", "--yes"]).unwrap(),
            SearchCommand::Delete {
                root: "/r".into(),
                yes: true
            }
        );
        assert!(p(&["delete"]).is_err());
        assert!(p(&["delete", "--all"]).is_err(), "one root at a time");
        let ask = |yes: bool, tty: bool, answer: &str| {
            let mut out = Vec::new();
            let ok = confirm_delete("/r", yes, tty, &mut answer.as_bytes(), &mut out);
            (ok, String::from_utf8(out).unwrap())
        };
        let (ok, question) = ask(false, true, "y\n");
        assert!(
            ok && question.contains("/r") && question.contains("[y/N]"),
            "{question}"
        );
        assert!(!ask(false, true, "\n").0, "the default is no");
        assert!(!ask(false, true, "no\n").0);
        let (ok, said) = ask(false, false, "y\n");
        assert!(
            !ok && said.contains("--yes"),
            "no terminal: refused, {said}"
        );
        assert_eq!(
            ask(true, false, ""),
            (true, String::new()),
            "--yes asks nothing"
        );
        assert_eq!(
            p(&["pause", "--all"]).unwrap(),
            SearchCommand::Manage {
                verb: Verb::Pause,
                root: None,
                all: true
            }
        );
        assert_eq!(
            p(&["stop", "/r"]).unwrap(),
            SearchCommand::Manage {
                verb: Verb::Stop,
                root: Some("/r".into()),
                all: false
            }
        );
        assert!(p(&["resume"]).is_err(), "ROOT or --all");
        assert!(p(&["pause", "/r", "--all"]).is_err(), "not both");
        assert_eq!(p(&["list"]).unwrap(), SearchCommand::List { json: false });
        assert_eq!(
            p(&["status", "/r", "--json"]).unwrap(),
            SearchCommand::Status {
                root: Some("/r".into()),
                json: true
            }
        );
    }

    /// Task 23b. No MCP tool pauses, resumes, stops or deletes, and neither backend calls those methods for one: an
    /// agent gets the index's list and status only.
    #[test]
    fn mcp_has_no_pause_stop_or_delete() {
        use crate::search::mcp::{Backend, HubBackend, mcp_may_call, tools};
        let all = tools();
        let names: Vec<&str> = all.iter().map(|t| t.name()).collect();
        for verb in ["pause", "resume", "stop", "delete"] {
            assert!(names.iter().all(|n| !n.contains(verb)), "{names:?}");
            assert!(!mcp_may_call(&format!("search/{verb}")), "{verb}");
        }
        for ok in [
            "search/list",
            "search/status",
            "search/symbols",
            "search/usages",
        ] {
            assert!(mcp_may_call(ok), "{ok}");
        }
        let rt = saman::Executor::new(1).unwrap();
        let client = ClientBackend {
            env: Env::new(&[(stig::HOME_VAR, "/nonexistent")], 1),
        };
        let hub = HubBackend(std::sync::Weak::new());
        for method in [
            "search/pause",
            "search/resume",
            "search/stop",
            "search/delete",
        ] {
            for (who, got) in [
                ("client", rt.block_on(client.call(method, json!({})))),
                ("hub", rt.block_on(hub.call(method, json!({})))),
            ] {
                let e = got.expect_err(method);
                assert!(e.contains("not for an MCP tool"), "{who} {method}: {e}");
            }
        }
    }

    #[test]
    fn map_and_usages_parse() {
        assert_eq!(
            p(&[
                "map",
                "/r",
                "--budget",
                "4000",
                "--focus",
                "src/a.rs",
                "--focus",
                "src/b.rs",
                "--name",
                "make_widget",
                "--scope",
                "all",
                "--json"
            ])
            .unwrap(),
            SearchCommand::Map {
                root: "/r".into(),
                budget: Some(4000),
                focus: vec!["src/a.rs".into(), "src/b.rs".into()],
                names: vec!["make_widget".into()],
                scope: Some("all".into()),
                json: true
            }
        );
        assert_eq!(
            p(&["usages", "/r", "make_widget", "--scope", "code", "-k", "5"]).unwrap(),
            SearchCommand::Usages {
                root: "/r".into(),
                name: "make_widget".into(),
                scope: Some("code".into()),
                k: Some(5),
                json: false
            }
        );
        assert!(p(&["map"]).is_err());
        assert!(p(&["map", "/r", "--budget", "100"]).is_err(), "under 256");
        assert!(
            p(&["map", "/r", "--scope", "tests"]).is_err(),
            "code or all"
        );
        assert!(p(&["map", "/r", "extra"]).is_err());
        assert!(p(&["usages", "/r"]).is_err());
        assert!(p(&["usages", "/r", "x", "--focus", "a.rs"]).is_err());
    }
}

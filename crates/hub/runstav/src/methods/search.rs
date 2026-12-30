//! Hrafn's methods (code search; docs/develop/runtime.md, "Hrafn"): the query, the index and its status, the embedders
//! the wizard and the doctor show, the consented model download, and the typing signal that holds the vectors back.
//!
//! All are the user's: they take the caller's `root`. An agent has no search method; its way in is the MCP search
//! tools (`search`, `symbols`, `outline`, `repo_map`, `find_usages`) on its session's `search.sock`, pinned to its job's root (runtime design §5.8).

use super::{Empty, method};
use crate::registry::Method;
use crate::types::{AbsPath, Cursor, Id, Prompt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Which files a query looks in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// Code, and tests below it.
    Code,
    Tests,
    Docs,
    All,
    /// The hits of `code`, then a few of `docs`, marked.
    Auto,
}

/// How a query reads its text (Hrafn one-engine design §3, "The planner").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum QueryMode {
    /// Every mode that applies: the exact hits of the text first (a complete group), then the ranked ones.
    #[default]
    Auto,
    /// The text as it is: every match, complete.
    Text,
    /// A regular expression (the regex crate's syntax): every match, complete.
    Regex,
    /// A name: its definitions, then the text's exact hits as a whole word.
    Name,
    /// A structural pattern (`$A` metavariables) in the language `lang` names: every match.
    Pattern,
    /// Ranked by meaning alone (names, keywords and vectors fused).
    Meaning,
}

/// How case counts in an exact mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum QueryCase {
    /// Any case unless the text has an upper-case letter (the default).
    Smart,
    Sensitive,
    /// Unicode simple case folding.
    Insensitive,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct QueryParams {
    /// The project's root: any checkout of it.
    pub root: AbsPath,
    pub text: Prompt,
    /// Default `code`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<Scope>,
    /// How many ranked hits, 1 to 100; default 10. The exact group is complete up to 10 000 hits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 100))]
    pub k: Option<u32>,
    /// True: answer from the base (the main checkout's rows) even when `root` is a linked worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<bool>,
    /// Default `auto`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<QueryMode>,
    /// Default `smart`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case: Option<QueryCase>,
    /// Whole words only (the exact modes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub word: Option<bool>,
    /// Ignored files too: gitignored files and dot paths. A secret-looking file is never answered on the wire.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_ignored: Option<bool>,
    /// `pattern`'s language, as a file's language is named (`rust`, `python`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    /// Only the files that match one of these globs (each string may hold several, comma-separated). A glob without
    /// `/` matches at any depth; a trailing `/` means everything below. Applies to the exact group and the ranked hits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include: Option<Vec<String>>,
    /// Never the files that match one of these globs (same form as `include`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude: Option<Vec<String>>,
    /// Only the files of a git scope: the working tree's changes, the staged files or the branch's changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_scope: Option<GitScopeKind>,
    /// `branch`'s base (none: the upstream, else `main`, else `master`). Only with `git_scope: branch`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_base: Option<String>,
    /// The asking agent's key: the files of its overlay are read in place of the index and the disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

/// The git scopes `search/query` takes (the Search view's `changed`, `staged` and `branch`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum GitScopeKind {
    /// The working tree's modified, added and untracked files.
    Changed,
    /// The files whose index entry differs from HEAD.
    Staged,
    /// The files changed since the merge base of HEAD and the base, and the working tree's changes.
    Branch,
}

/// One exact match.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExactHit {
    pub path: String,
    /// Its first line, from 1.
    pub line: u32,
    /// Its bytes in the file: `start` to `end`.
    pub start: u64,
    pub end: u64,
    /// Its first line, without the line end.
    pub text: String,
    #[serde(default)]
    pub col: u32, // the byte of `text` where the match starts
    /// As [`SymbolHit::source`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<TextSource>,
}

/// Where a text that is not the disk's comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TextSource {
    /// The overlay of the session that asks.
    Overlay,
    /// Unsaved in the editor.
    Unsaved,
}

/// Which view answered: the base, or a linked worktree's rows over it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct QueryView {
    /// The worktree's key (history's worktree id); absent in the base view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// The paths where the worktree differs from the base (tombstones too); 0 in the base view.
    pub differing_files: u32,
    /// `base`; or the tree's `seeding` (the base answered meanwhile), `live`, `stale` or `unwatched`: the state the
    /// worktree's rows are in after the query's check.
    pub state: String,
    /// The commit the worktree's HEAD was at when its rows were made; absent in the base view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    /// The commit the base's rows were built from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// What lags in this answer, with the paths where they are known. Empty: the answer is exact, read from a view that
    /// was brought up to the checkout's git state when it was asked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lags: Vec<QueryViewLag>,
    /// How many journals of the user's editor cannot be read and name no file, so the answer cannot show the text that
    /// they may hold. It does not make the answer less than exact.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub unplaced: u32,
}

/// One thing that lags in an answer.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct QueryViewLag {
    /// Why: `seeding`, `seed-base-moved`, `checking`, `git-locked`, `base-pass`, `store-busy`, `owed`, `budget`,
    /// `unreadable` (the `files` are there and cannot be read), `no-grammar` (the packs whose grammar is not built are
    /// the `files`), `editor-unread` (the unsaved text of the user's editor could not be read: the saved text answers) or
    /// `text-not-known` (the editor's text of the `files` is not known to the hub: their saved text answers).
    pub why: String,
    /// The first paths it concerns (none where they are not known).
    pub files: Vec<String>,
    /// How many more paths there are than `files` names.
    pub more: u32,
}

impl QueryView {
    /// The worktree that the question was about, when it has no rows of its own yet: the main checkout's text and lines are
    /// the answer.
    pub fn in_place_of(&self) -> Option<&str> {
        self.worktree.as_deref().filter(|_| self.state == "seeding")
    }

    /// The part of an answer's last line that is about the view: `worktree KEY at HEAD: N files differ from the base at
    /// BASE (main checkout, with uncommitted files)` (or `base at BASE`, with the worktree it answers in place of), then `exact`, or each lag as `lags: why:
    /// paths`. Every tool prints this, so none says "current" without the view having said so.
    pub fn line(&self) -> String {
        let short = |c: &str| c.chars().take(7).collect::<String>();
        let base = self.base.as_deref().map(short);
        let mut out = match (&self.worktree, &self.at) {
            _ if self.in_place_of().is_some() => {
                let base = base.map_or("base".to_string(), |b| format!("base at {b}"));
                format!(
                    "{base} in place of worktree {}",
                    self.in_place_of().unwrap_or_default()
                )
            }
            (Some(key), at) => {
                let at = at
                    .as_deref()
                    .map_or(String::new(), |a| format!(" at {}", short(a)));
                // the base is the main checkout's files, not the commit's: what is changed or untracked there counts
                let of = base.map_or(String::new(), |b| {
                    format!(" from the base at {b} (main checkout, with uncommitted files)")
                });
                format!(
                    "worktree {key}{at}: {} files differ{of}",
                    self.differing_files
                )
            }
            (None, _) => base.map_or("base".to_string(), |b| format!("base at {b}")),
        };
        if self.lags.is_empty() {
            out.push_str("; exact");
        } else {
            let lags: Vec<String> = self.lags.iter().map(QueryViewLag::text).collect();
            out.push_str("; lags: ");
            out.push_str(&lags.join("; "));
        }
        match self.unplaced {
            0 => {}
            1 => out.push_str(
                "; the editor has 1 unsaved text that cannot be read and that names no file",
            ),
            n => out.push_str(&format!(
                "; the editor has {n} unsaved texts that cannot be read and that name no file"
            )),
        }
        out
    }
}

impl QueryViewLag {
    /// Why this lag leaves the files' saved text unknown, in words; none when it does not.
    fn not_known(&self) -> Option<String> {
        Some(match self.why.as_str() {
            // the saved text is all there
            "editor-unread" | "text-not-known" => return None,
            "no-grammar" => format!(
                "this hub has no grammar for {}, so it did not look for definitions and uses in their files; \
                 `drgnx packs install` builds the grammars",
                self.files.join(", ")
            ),
            "base-pass" if self.files.is_empty() => {
                "the index is not complete: the base's pass has not ended".into()
            }
            _ => format!("the index is not complete: {}", self.text()),
        })
    }

    /// The lag in words: why, then the paths it names and how many more.
    pub fn text(&self) -> String {
        let why = match self.why.as_str() {
            "seeding" => {
                "the worktree is opened now and its first rows are being made, the base answers"
            }
            "seed-base-moved" => {
                "the worktree's seed gave up: the base kept moving under it; the base answers"
            }
            "checking" => "the worktree's check has not ended or it failed, its stored rows answer",
            "git-locked" => "git is writing the index, the last pass answered",
            "base-pass" => "the base's pass has not ended, the last pass answered",
            "store-busy" => "the store's disk is saturated, so tier 1 is behind",
            "owed" => "saved files not parsed yet",
            "no-grammar" => "these packs' grammars are not built, their files read as text",
            "budget" => "files changed since the last pass and not read in time",
            "unreadable" => "these files cannot be read now, what the index has of them can be old",
            "editor-unread" => {
                "the editor's unsaved text could not be read, the saved text answers"
            }
            "text-not-known" => {
                "these files changed outside the editor and the hub does not know the editor's text of them, the saved text answers"
            }
            other => other,
        };
        if self.files.is_empty() && self.more == 0 {
            return why.to_string();
        }
        let more = if self.more > 0 {
            format!(" (+{} more)", self.more)
        } else {
            String::new()
        };
        format!("{why}: {}{more}", self.files.join(", "))
    }
}

/// One hit.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct Hit {
    pub path: String,
    pub line_start: u32,
    pub line_end: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    pub score: f64,
    pub preview: String,
    /// The routes that found it: `symbol`, `name`, `path`, `keyword`, `vector`.
    pub routes: Vec<String>,
    /// Its lines were found again in the file as it is now.
    pub reanchored: bool,
    /// One of the docs hits of an `auto` answer.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub docs: bool,
    /// Where its text is from, when it is not the disk's: the lines are those of that text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<TextSource>,
}

/// How far behind the vectors are.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Lag {
    /// The fingerprint (64 hex characters) of the model these vectors belong to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The chunks that get a vector at all. An answer that asked for no vectors does not count them: 0.
    pub chunks_total: u32,
    pub chunks_behind: u32,
    pub files_behind: u32,
    pub dirty_files: u32,
    pub built_from: String,
}

/// One notice of an answer: a typed kind and the reason in words.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QueryNotice {
    /// `no-model`, `embed-down`, `rerank`, `cpu-fallback` or `deny-list` (the user bypasses a problem of the deny-list).
    pub kind: String,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct QueryAnswer {
    pub hits: Vec<Hit>,
    pub lag: Lag,
    /// The fingerprint of the model whose vectors took part; none when the answer is keyword, symbol and path results only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// That model as the user reads it (`granite-embedding-small-english-r2`); what a client prints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// What the reader must know: a part that did not answer (no model, an embedder down, the reranker, the CPU path).
    /// Empty: every part that should answer did.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notices: Vec<QueryNotice>,
    /// The line that ends a text answer, about the vectors, e.g. "vectors: pending: 12 chunks in 3 files (…); their text is still found by exact, keyword and symbol search".
    pub lag_line: String,
    pub view: QueryView,
    /// The snapshot every part of the answer was read from (the store's epoch; it only moves up).
    pub epoch: u64,
    /// The exact group is the view's whole answer: every visible text file searched to its end, nothing cut by the
    /// limit, no file past the read budget left unsearched, and the view's own rows applied (a seeding worktree is not).
    pub complete: bool,
    /// The exact hits (`text`, `regex`, `name`, `pattern`, and first in `auto`), by path then line.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exact: Vec<ExactHit>,
    /// The files whose bytes changed after the snapshot, past the query's read budget: not searched. A changed file
    /// within the budget is searched in its newer bytes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub moved: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct RootParams {
    pub root: AbsPath,
}

/// Files and chunks of one class.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ClassCount {
    pub class: String,
    pub files: u64,
    pub chunks: u64,
}

/// The device the built-in worker runs on, as it said first.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Device {
    /// `gpu` or `cpu`.
    pub kind: String,
    pub name: String,
    pub why: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkerStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<Device>,
    /// Set when a lost GPU sent the work to the CPU path: the reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<String>,
    pub spawns: u32,
    pub crashes: u32,
}

/// How far the history's messages have their vectors.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HistoryVectors {
    /// Whether messages get vectors (`search.history-vectors`).
    pub on: bool,
    /// Vectors made.
    pub done: u64,
    /// Vectors wanted: one for each distinct message with a text, for each model.
    pub needed: u64,
    /// Messages a source refused.
    pub refused: u64,
    /// Why the history cannot be read; the counts are then 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct StatusAnswer {
    /// The vectors of the history's messages; none when the project has no history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<HistoryVectors>,
    /// The root's index id: the hub's own name for it, as `search/list` gives it. Its bus stores are `hrafn/<id>` and
    /// `hrafn-state/<id>`.
    pub id: String,
    pub files: u64,
    pub chunks: u64,
    pub per_class: Vec<ClassCount>,
    /// Classes with listed files and no chunks, and non-empty files with none (storage design §12A.3 item 9); or that the
    /// files cannot be listed now.
    pub coverage_errors: Vec<String>,
    pub lag: Lag,
    /// The last pass over the files failed, so what is indexed can be old (none: it did not fail).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_pass: Option<FailedPass>,
    /// Models that have vectors here: the model, and how many.
    pub models: Vec<ModelCount>,
    /// Where each fingerprint's vectors come from here: its chain of sources as the last pass of tier 2 left it.
    pub sources: Vec<ChainStatus>,
    pub worker: WorkerStatus,
    /// Tier 2's one state: `idle`, `running`, `paused` (the user's pause or stop), `typing`, `battery`, `load`,
    /// `disk-floor`, `store-slow`, `deny-list`, `no-source` or `failed` (tried again when due).
    pub tier2: String,
    /// The pressure of this root's stores (its code store and the vector caches opened): the state each store thread
    /// judged from its own commits, with its reason and when it last measured.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stores: Vec<super::hub::StorePressure>,
    /// The root's state as the user sees it (Hrafn redesign §11A): idle, running, paused with its typed reason, or
    /// stopped.
    pub state: IndexState,
    /// Vectors tier 2 wrote since the hub opened the project.
    pub embedded: u64,
    /// The project's worktree overlays.
    pub trees: Vec<TreeInfo>,
    pub watch: SearchWatch,
}

/// What failed a pass. The text of the error is in the hub's log only: it can name a file outside the checkout, or one that
/// the user keeps out, and an agent can ask for the status.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum FailedPassWhy {
    /// The files could not be listed (git, or the root).
    List,
    /// The index could not be written.
    Store,
}

impl FailedPassWhy {
    /// The words for a person.
    pub fn text(self) -> &'static str {
        match self {
            FailedPassWhy::List => "the files cannot be listed",
            FailedPassWhy::Store => "the index cannot be written",
        }
    }
}

/// A pass over a root's files that failed. A change of a file, of the rules or of git, and `search/index` with `now`, end
/// the wait for the next try at once.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FailedPass {
    pub why: FailedPassWhy,
    /// How many passes failed in a row, the last one too.
    pub failures: u32,
    /// Seconds until the next try, at the latest.
    pub retry_in_s: u64,
}

/// One fingerprint's chain of sources, in the order they are asked.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct ChainStatus {
    /// The fingerprint (64 hex characters).
    pub model: String,
    pub entries: Vec<SourceEntry>,
}

/// One source of a chain.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SourceEntry {
    /// A provider id, or `cache` or `builtin`.
    pub id: String,
    /// `cache`, `lookup`, `embed`, `engine` or `builtin`.
    pub kind: String,
    /// `answering`, `down`, `held` (battery, or another program uses the engine's device: `why` says which) or
    /// `no text` (a remote not allowed text).
    pub state: String,
    /// Why it is down.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// One worktree overlay.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TreeInfo {
    /// History's worktree id.
    pub worktree: String,
    pub root: String,
    /// `seeding`, `live`, `stale` or `unwatched`.
    pub state: String,
    /// The git door: `cli`, or `gix` for a tree an agent's sandbox touched.
    pub door: String,
    pub differing_files: u32,
    /// Whether the project's watcher serves it (else every query checks it; queries at once share one check).
    pub watched: bool,
}

/// The project's file watches.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchWatch {
    /// Directories under watch.
    pub used: u64,
    /// What Hrafn allows itself: half of `limit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<u64>,
    /// `fs.inotify.max_user_watches`, where there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
    /// Trees that run unwatched.
    pub unwatched: u64,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelCount {
    /// The fingerprint (64 hex characters).
    pub model: String,
    /// The model as the user reads it, when an embedder of this hub states that fingerprint now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub vectors: u64,
}

/// A root's index as the user sees it (Hrafn redesign §11A): one typed state, never a word to match.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum IndexState {
    /// Nothing to do.
    Idle,
    /// Filling vectors.
    Running,
    /// Waiting, and why. `text` is the words for a person; no client reads meaning from it.
    Paused { why: PauseWhy, text: String },
    /// Stopped by the user: the next change or `search/index` continues.
    Stopped,
}

impl IndexState {
    /// The state's name as the command line and the status line print it.
    pub fn name(&self) -> &'static str {
        match self {
            IndexState::Idle => "idle",
            IndexState::Running => "running",
            IndexState::Paused { .. } => "paused",
            IndexState::Stopped => "stopped",
        }
    }

    /// The words that say why it waits, when it does.
    pub fn text(&self) -> Option<&str> {
        match self {
            IndexState::Paused { text, .. } => Some(text),
            _ => None,
        }
    }
}

/// Why a root's index waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum PauseWhy {
    /// `search/pause`.
    User,
    /// On battery, with only local sources to fill.
    Battery,
    /// The machine is busy.
    Load,
    /// The disk is near its floor.
    DiskFloor,
    /// No source answers.
    NoEmbedder,
    /// The local engine's own wait.
    Engine,
    /// The last pass failed; tried again when due.
    Failed,
    /// A store's disk is slow (its thread's pressure is `elevated`, or `saturated` for `index now`): the vectors wait
    /// until it clears. The `text` says which store and why.
    StoreSlow,
    /// The user bypasses a problem of the deny-list (`search/bypass-deny`): no new vectors until the file is right.
    DenyList,
}

/// One root the hub keeps an index of.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RootInfo {
    /// The checkout the index is built from.
    pub root: String,
    /// The store's id.
    pub id: String,
    pub state: IndexState,
    /// Whether this hub has it open (a closed root's state is what the user set).
    pub open: bool,
    pub files: u64,
    pub chunks: u64,
    /// The store's bytes on disk.
    pub bytes: u64,
}

/// `search/list`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct ListAnswer {
    pub roots: Vec<RootInfo>,
}

/// `search/pause`, `search/resume`, `search/stop`: ROOT, or every root with ALL.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManageParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<AbsPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub all: Option<bool>,
}

/// The roots a pause, resume or stop reached, as they are after it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct ManageAnswer {
    pub roots: Vec<RootInfo>,
}

/// What the user answered to the notice about GPUs beyond the chosen one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ExtraGpusChoice {
    /// Turn `search.gpus` to `"all"`.
    Use,
    /// Leave it; the notice is not shown again for this set of GPUs.
    Dismiss,
}

/// `search/extra-gpus`: the answer to the one-time notice.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExtraGpusParams {
    pub answer: ExtraGpusChoice,
}

/// The GPUs the answer was for (none: there was nothing to answer, and nothing changed).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct ExtraGpusAnswer {
    pub gpus: Vec<String>,
    pub changed: bool,
}

/// `search/bypass-deny`: with neither ACCEPT nor OFF, only what is so now.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BypassDenyParams {
    /// The `mark` of the problem that the user has seen and accepts. A mark of another problem starts nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accept: Option<String>,
    /// Ends the bypass: the search is stopped again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub off: Option<bool>,
}

/// What the search does about the user's deny-list (`personal-notes-deny.json`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum DenyListState {
    /// The file has no problem: the search holds to all of it.
    InForce,
    /// The file has a problem: the search is stopped.
    Stopped,
    /// The file has a problem, and the user lets the search go on past it.
    Bypassed,
}

/// What holds of the user's list during a bypass, besides the built-in entries, which always hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum DenyListHolds {
    /// The entries of the file that are right; a bad one is skipped.
    GoodEntries,
    /// The last list without a problem that this hub had.
    LastWhole,
    /// Nothing of the user's.
    BuiltIns,
}

/// The deny-list's state; the other fields are there when it is not `in-force`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DenyListStatus {
    pub state: DenyListState,
    /// The file and its problem, in words; it names no path that the user keeps out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// Says which problem of which content of the file this is, for `accept`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<String>,
    /// What holds during a bypass of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holds: Option<DenyListHolds>,
}

/// `search/delete`: ROOT's index, once the user CONFIRMed (the CLI asks).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteParams {
    pub root: AbsPath,
    pub confirm: bool,
}

/// What a delete freed.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteAnswer {
    pub root: String,
    pub bytes: u64,
    /// Vectors no other root held.
    pub vectors: u64,
    pub packs: u64,
}

/// `search/forget-pin`: the `vectors` provider whose pinned certificate is forgotten.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ForgetPinParams {
    pub provider: String,
}

/// `embed/serve-start`: serve this machine's vectors on LISTEN (`ADDR:PORT`).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServeStartParams {
    pub listen: String,
    /// Plain HTTP: loopback or a Tailscale address only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plain: Option<bool>,
    /// Lookups only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_embed: Option<bool>,
}

/// A running vector server.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServeAnswer {
    pub url: String,
    /// The certificate's sha256 (none when plain).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cert_sha256: Option<String>,
    /// The token, the first time only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

/// `embed/serve-token`: a new token, shown once.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServeToken {
    #[serde(with = "crate::secret_text")]
    #[schemars(with = "String")]
    pub token: hulda::Secret<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct IndexParams {
    pub root: AbsPath,
    /// Drop the index and build it again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rebuild: Option<bool>,
    /// Overrides the battery and load gates (not the disk floor): tier 2 runs until nothing is missing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Started {
    pub started: bool,
}

/// The built-in model.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BuiltinInfo {
    pub model: String,
    /// The model's fingerprint (64 hex characters): what its vectors are keyed by.
    pub fingerprint: String,
    /// The model as the user reads it.
    pub label: String,
    /// Its install row's state: `missing` (never installed), `downloading`, `importing`, `ready`, `failed` or `gone`
    /// (installed, and a file of it is gone).
    pub state: String,
    /// What the download is, in bytes.
    pub bytes: u64,
    /// Bytes held: the download's so far, all of them when ready.
    pub downloaded: u64,
    /// Why the last install failed, or which file is gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<Device>,
}

/// A server that can embed (the `tei` and `ollama` providers).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServerInfo {
    pub kind: String,
    pub url: String,
    /// The fingerprint its model proved at the last probe; none while it has not answered one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    /// Its model as the user reads it (the server's model id), or the provider's id while it has not answered.
    pub label: String,
    pub answering: bool,
    /// The address family that answered the probe: `ipv4` or `ipv6`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct EmbeddersAnswer {
    pub builtin: BuiltinInfo,
    pub servers: Vec<ServerInfo>,
    /// The fingerprint of the model a query uses when every project is fully indexed: a server that answers, else the
    /// built-in model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefer: Option<String>,
    /// The entity embedder's chain in the user's order (the embed role), each entry's live state; empty until its first
    /// step.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chain: Vec<ChainEntry>,
}

/// One embedder of the chain and how it stands.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChainEntry {
    pub model: String,
    /// As the user reads it: `TEI at 127.0.0.1:8080`, `the built-in model`.
    pub label: String,
    /// `answering` or `backing-off`.
    pub state: String,
    /// While backing off: when it is asked again, in seconds since the epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<u64>,
    /// While backing off: why it failed last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

/// The user agreed to the download of this size.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConsentParam {
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct DownloadParams {
    pub model: Id,
    pub consent: ConsentParam,
}

/// `search/model-import`: MODEL's files from the folder FROM on this machine (the built-in model's files, or the
/// engine's GGUF and this machine's engine archives as the download names them).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelImportParams {
    pub model: Id,
    pub from: AbsPath,
}

/// The model installed by an import.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct ModelImportAnswer {
    pub model: String,
    /// What was verified: the model's revision, or the GGUF's sum.
    pub sha: String,
    /// The engine assets installed with it (none for the built-in model).
    pub assets: Vec<String>,
}

/// Which files a text search and the ranked file query look in (the setting `search.ignore-rules`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum GrepIgnore {
    /// The index's filters: no dot paths, no secret-looking names.
    Index,
    /// Only what `.gitignore` files and the globs name.
    Real,
}

/// `search/run`: run SEARCH over ROOT and send its matches to VIEW as rows (the event `view-patch`): a reset at once,
/// then each file's header and matches as it is complete. A newer search of the same view stops this one. The rows
/// preview SEARCH's `replace` (old struck out, new beside it; a regexp search's `\1` are the groups). Text mode with
/// the scopes Project and File (`scope.files`, the one file), so far; Symbol (a name's definitions, then its uses) and
/// Meaning (the chunks a question finds, each with its symbol and score) ask the index, all their files at once, and
/// are read-only: a `replace` is refused.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunParams {
    /// The hub-fed view that shows the rows (`view/env`).
    pub view: String,
    pub root: AbsPath,
    pub search: SearchSpec,
    /// Default: the setting `search.ignore-rules`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore: Option<GrepIgnore>,
    /// The match ids of the view's last run the user unticked: a match of this run that is the same match (its file,
    /// columns and the text around it) comes back unticked, named in `search-run-done`'s `off`, when exactly one match
    /// has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub off: Option<Vec<String>>,
    /// A dim label row above the first match of each definition (the innermost one around it), from one parse of the
    /// file; none at the top level or for a language without definitions. Default true (the setting
    /// `drgnx-search-context`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<bool>,
    /// Only the totals (`search-run-done`): no rows, no model, and the search is not recorded as recent. For a search
    /// the user did not type: a pinned saved search's live count. Default false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<bool>,
    /// How the rows are grouped (`search/group` changes it without searching again). Default `file`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<GrepGroup>,
    /// The order of the groups. Default: files as the search completes them (Files), by path (Folders, Symbols).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<GrepSort>,
}

/// How a search's rows are grouped: by file (a header and its matches); in a tree of folders (one-child chains joined,
/// `d:` nodes, each with its matches' count); or by file, then the definition each match is in (`s:` nodes, the
/// matches outside any under "(top level)").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum GrepGroup {
    #[default]
    File,
    Tree,
    Symbol,
}

/// The order of a search's groups: by path; by match count (most first, then by path); or by the file's rank in
/// Hrafn's map (most central first, then by path; a folder by its files' ranks together), which only `search/group`
/// takes (it waits for the project's index; `search/run` refuses it).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum GrepSort {
    Path,
    Count,
    Rank,
}

/// `search/group`: VIEW's search grouped as GROUP (in the order SORT) without searching again: its rows and model
/// again, the same match ids (ticks stay); folded folders open again.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GroupParams {
    pub view: String,
    pub group: GrepGroup,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<GrepSort>,
}

/// `search/fold`: in VIEW's search grouped by Folders, fold the folder NODE (`d:PATH`: its rows go, its count
/// stays) or open it (OPEN). Only the rows change: the model keeps every node, so ticks and Next Match still reach a
/// folded match (going to it opens the folders above it).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FoldParams {
    pub view: String,
    pub node: String,
    pub open: bool,
}

/// `search/run`'s answer: RUN numbers the search (its match ids are `m:RUN:N`; the event `search-run-done` names it).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunStarted {
    pub run: u64,
}

/// `search/buffer`: the editor's buffer of PATH holds unsaved edits: VIEW's searches search TEXT in place of the file
/// from now on, and the current one takes its matches at once. A buffer over the editor's large-file threshold sends
/// `large` and no text: the file is searched on disk, its header saying the buffer is open in chunks. Neither: the
/// buffer was saved or killed, and the next search reads the file again. `mirror` sends no text: the hub takes the
/// text of the editor's tracked buffer from the edit history's mirror, once the mirror's version is at least `version`
/// (the editor's drain counter after it handed its changes over); until then, or with no tracked buffer of the file,
/// the answer is false and nothing changes.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BufferParams {
    pub view: String,
    pub path: AbsPath,
    /// The buffer's `buffer-chars-modified-tick`.
    #[serde(default)]
    pub tick: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub large: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror: Option<bool>,
    /// With `mirror`: the version the editor's changes to the buffer have reached.
    #[serde(default)]
    pub version: u64,
}

/// `search/grep-replace`: VIEW's rows preview REPLACE now (no new search).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GrepReplaceParams {
    pub view: String,
    pub replace: String,
}

/// `search/grep-skipped`: VIEW's search lists only the matches Replace All skipped, each with why (after the
/// match's text); the rest go and the search stops.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GrepSkippedParams {
    pub view: String,
    pub skipped: Vec<GrepSkip>,
}

/// One skipped match: its node id (`m:RUN:N`) and why.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GrepSkip {
    pub id: String,
    pub why: String,
}

/// What made a change set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ChangeOrigin {
    ReplaceAll,
    EditResults,
    Undo,
}

/// One edit the caller names itself (the language server's rename, Replace This of Emacs's own rows): its file, its
/// first line (from 1), its character columns (from 0) and the text it expects there (`old`).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GivenEdit {
    pub path: AbsPath,
    pub line: u32,
    pub col: u32,
    /// Default: `line`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u32>,
    pub end_col: u32,
    pub old: String,
    pub new: String,
}

/// `search/edits`: the edit set of VIEW's search. IDS names the matches to write; without it, every match of the run
/// but those OFF names (the user's unticks). EDITS are edits the caller names itself, in place of the run's matches.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditsParams {
    pub view: String,
    /// The project the given EDITS are in (their files are written only inside it); the run's own root otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<AbsPath>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub off: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edits: Option<Vec<GivenEdit>>,
    /// The replacement, when the view's fields have one the search has not been told yet (`search/grep-replace`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replace: Option<String>,
    /// Lines of an Edit Results buffer the user changed (`search/edit-doc`), in place of the run's matches; their
    /// files are written only inside the run's root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<Vec<EditedLine>>,
}

/// One line of an Edit Results buffer as the user left it: its id (`l:K`, from `search/edit-doc`), its file, its first
/// line (from 1) and the text it expects there (OLD: several lines once an earlier save split it), and what it becomes
/// (NEW: one string per line; none: the line is deleted). EOL: a newline ends the line in the file (false: the file's
/// last line, which a delete empties).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditedLine {
    pub line_id: String,
    pub path: AbsPath,
    pub line: u32,
    pub old: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new: Option<Vec<String>>,
    #[serde(default = "yes")]
    pub eol: bool,
}

fn yes() -> bool {
    true
}

/// `search/edit-doc`: the lines of VIEW's search for an Edit Results buffer, CONTEXT lines (0 to 3) around each match
/// line; refused (none, OVER) past MAX lines (default 20,000).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditDocParams {
    pub view: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<u32>,
}

/// What an Edit Results line is: a line with a match, or a line of context around one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum EditLineKind {
    Match,
    Context,
}

/// One source line of an Edit Results buffer, once however many matches or context windows name it: its id, its file,
/// its line (from 1), its text (no newline), what it is, and whether a newline ends it in the file; HELD when an agent
/// editing this checkout (a pair's hand-off of this view, not yet done) holds it: the editor keeps it read-only.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditLine {
    pub line_id: String,
    pub path: String,
    pub line: u32,
    pub text: String,
    pub kind: EditLineKind,
    pub eol: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub held: bool,
}

/// `search/edit-doc`'s answer: the lines by file and line, how many there are, OVER when they are more than the max
/// (then no lines: the user narrows the search), and the files left out with why.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditDocAnswer {
    pub lines: Vec<EditLine>,
    pub total: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub over: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<EditSkip>,
}

/// Who a Search view's hand-off goes to: a new worker of PROFILE in a worktree of its own, or the live session ID
/// (a chat, a worker, a paired chat in this checkout).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum HandoffTo {
    New {
        profile: String,
    },
    /// A new chat of PROFILE in the view's checkout, paired: it edits the user's buffers.
    Pair {
        profile: String,
    },
    Session {
        id: Id,
    },
}

/// `search/handoff`: hand VIEW's matches to an agent with INSTRUCTION: the matches IDS names (else all but OFF), to TO.
/// Paths the index never reads (dot paths, secret-looking names) are left out unless HIDDEN. The handed-off rows show
/// MARK.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HandoffParams {
    pub view: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub off: Option<Vec<String>>,
    pub instruction: Prompt,
    pub to: HandoffTo,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<HandoffMark>,
}

/// The mark the handed-off rows show: the agent's colour (a face name) and its glyph (one column), as the editor gives
/// them (the agents' identity scheme), and the name their groups' chip shows (`Ada · editing 9/14`).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HandoffMark {
    pub face: String,
    pub glyph: String,
    pub name: String,
}

/// `search/handoff`'s answer: the hand-off's id, the session it went to (and the worktree of a new worker), the match
/// ids handed off, how many lines the brief holds and how many more `search_results` serves, and the hidden paths
/// left out.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HandoffAnswer {
    pub handoff: String,
    pub session: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    pub ids: Vec<String>,
    pub sent: u32,
    pub more: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden: Vec<String>,
}

/// `search/handoff-context`: what Ask an Agent's card shows of the brief before it is sent: the matches IDS (else
/// all but OFF; hidden paths only when HIDDEN) of VIEW's search.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HandoffContextParams {
    pub view: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub off: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
}

/// One place of the card's context box: its file (relative to the search's folder), line (from 1), the definition
/// it is in and its line's text, trimmed.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HandoffContextRow {
    pub path: String,
    pub line: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ctx: Option<String>,
    pub text: String,
}

/// `search/handoff-context`'s answer: the first places, how many there are in all, the brief's size in tokens
/// (about four characters a token, without the instruction) and the hidden paths left out.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HandoffContext {
    pub rows: Vec<HandoffContextRow>,
    pub total: u32,
    pub tokens: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden: Vec<String>,
}

/// `search/handoff-mark`: hand-off HANDOFF's rows show MARK (a new worker's mark, known from its first snapshot,
/// after `search/handoff` answered).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HandoffMarkParams {
    pub handoff: String,
    pub mark: HandoffMark,
}

/// `search/handoff-state`: where hand-off HANDOFF is.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HandoffStateParams {
    pub handoff: String,
}

/// Where a hand-off is: sent (no edit yet), editing (the agent edits), done (the agent stopped after editing).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum HandoffPhase {
    Sent,
    Editing,
    Done,
}

/// `search-handoff-state` (and `search/handoff-state`'s answer): hand-off HANDOFF of VIEW, to SESSION, at PHASE: the
/// handed-off matches its agent's edits took out (DONE), those still there (LEFT: skipped once it is done), and those
/// whose line moved where it cannot be found again (UNKNOWN, never counted done).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HandoffState {
    pub handoff: String,
    pub view: String,
    pub session: String,
    pub phase: HandoffPhase,
    pub done: Vec<String>,
    pub left: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unknown: Vec<String>,
}

/// One edit of a file: its id (a match's `m:RUN:N`, `e:K` for the K-th given edit), its range
/// as lines (from 1) and character columns (from 0) for the editor and as UTF-8 byte offsets for the hub, the text it
/// expects there and the text it puts in.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchEdit {
    pub id: String,
    pub line: u32,
    pub col: u32,
    pub end_line: u32,
    pub end_col: u32,
    #[serde(default)]
    pub byte_start: u64,
    #[serde(default)]
    pub byte_end: u64,
    pub old: String,
    pub new: String,
}

/// An edit (or a whole file: no id) left out, and why.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditSkip {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub path: String,
    pub why: String,
}

/// Where a file's text came from: its file on disk, or the editor's buffer of it (`search/buffer`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum EditSource {
    Disk,
    Buffer,
}

/// One file of an edit set: its edits in order (none overlap).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FileEdits {
    pub path: String,
    pub source: EditSource,
    pub edits: Vec<SearchEdit>,
}

/// `search/edits`' answer: the change set it made (`search/apply` writes it), its files and what it left out.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditsAnswer {
    pub change: u64,
    pub files: Vec<FileEdits>,
    pub skipped: Vec<EditSkip>,
}

/// `search/apply`: write change set CHANGE (from `search/edits`). OPEN lists the files the asking editor has open:
/// those (and the ones any editor told the hub it has, `pair/open`) are written by their editor (`search-apply`), the
/// rest by the hub on disk. The end is the event `search-change`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApplyParams {
    pub view: String,
    pub change: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open: Vec<String>,
}

/// `search/undo`: put back every file change set CHANGE wrote, leaving alone a file edited since; a new change set
/// (origin `undo`), ended by `search-change`.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UndoParams {
    pub view: String,
    pub change: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open: Vec<String>,
}

/// `search-apply`: the editor that has PATH open writes these edits of change set CHANGE into its buffer, each only
/// where its `old` text is, one undo group, saving unless the buffer held unsaved edits; it answers `search/applied`
/// within `ttl_ms` of the event's arrival, else the hub skips the file. TICK (an undo's) is the buffer's
/// `buffer-chars-modified-tick` after the write it undoes: a buffer edited since is left alone.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchApply {
    pub view: String,
    pub change: u64,
    pub path: String,
    pub edits: Vec<SearchEdit>,
    pub ttl_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tick: Option<u64>,
}

/// `search/applied`: the editor's answer to `search-apply`: the edits it APPLIED and SKIPPED (each with why), the
/// INVERSE edits that put the buffer back (in the buffer's coordinates after the write), its TICK after it, whether it
/// SAVED; NOT_OPEN when no buffer visits PATH any more (the hub then writes the file on disk).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AppliedParams {
    pub change: u64,
    pub path: String,
    #[serde(default)]
    pub applied: Vec<String>,
    #[serde(default)]
    pub skipped: Vec<GrepSkip>,
    #[serde(default)]
    pub inverse: Vec<SearchEdit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tick: Option<u64>,
    #[serde(default)]
    pub saved: bool,
    #[serde(default)]
    pub not_open: bool,
}

/// `search-change`: change set CHANGE (ORIGIN; UNDOES the change set an undo puts back) of VIEW is final: WRITTEN
/// edits in FILES files, the SKIPPED (each with why), and LEFT the files an undo left alone (edited since).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChangeDone {
    pub view: String,
    pub change: u64,
    pub origin: ChangeOrigin,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undoes: Option<u64>,
    pub written: u64,
    pub files: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<EditSkip>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left: Vec<String>,
}

/// `search/preview`: one file's changes of VIEW's search as a diff (the Search view's preview tile). The matches as
/// `search/edits` takes them (all but `off`; `replace` when the fields have one the run was not told yet), of PATH only.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PreviewParams {
    pub view: String,
    pub path: AbsPath,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub off: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replace: Option<String>,
}

/// A regexp match's groups (`\1` …, at most 8, each at most 200 characters): `None` for one that matched nothing.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MatchGroups {
    pub id: String,
    pub groups: Vec<Option<String>>,
}

/// One hunk of a preview: its ranges (lines from 1, as the diff's `@@` line), the ids of the matches in it and, for a
/// regexp search, their groups.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PreviewHunk {
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
    pub ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub captures: Vec<MatchGroups>,
    /// The definition the hunk's first match is in, as the Search view's context label shows it (`ƒ name`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The lines (the old file's) of the unticked matches inside the hunk: they stay as they are.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kept: Vec<u32>,
}

/// `search/preview`'s answer: the file's unified diff (3 lines of context), its lines added and removed, the hunks in
/// the diff's order and the matches skipped, each with why (an empty diff: none of its matches would be written).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PreviewAnswer {
    pub path: String,
    pub diff: String,
    pub plus: u32,
    pub minus: u32,
    pub hunks: Vec<PreviewHunk>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<EditSkip>,
}

/// `search/grep-look`: VIEW's rows of its search go on. A search sends a view its first 200 rows (a file's header and
/// its matches, in order), and the totals in `search-run-done`; the hub keeps every match, and Sjá's model holds them.
/// The editor asks for more when its window nears the end of the rows (`more`), or when it goes to a match beyond them
/// (`upto`: the row's key, and 100 rows after it come too). A match more than 400 rows past the rows sent comes with
/// the 100 rows before it too, after a gap row (key `gap`); `fill` (the gap row in sight) sends the 200 rows before
/// it, and the gap row goes when they meet the rows after it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GrepLookParams {
    pub view: String,
    /// One more window (200 rows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub more: Option<bool>,
    /// The key of a row to reach (`f:FILE`, `m:RUN:N`); over `more`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upto: Option<String>,
    /// The rows before the gap row, one window more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill: Option<bool>,
}

/// `search-run-done`: search RUN of VIEW ended with FILES files holding MATCHES matches; ERROR is why it could not
/// run; OFF the matches that come back unticked (`search/run`'s `off`); SCOPE what a git scope searched. A search a
/// newer one stopped says nothing. KINDS (a Symbol search): how many of the name's definitions are of each kind, a list in
/// the chips' order (`fn`, `macro`, `var`, `type`, `other`; a kind with none left out), before the query's `kinds` filter: the view's kind chips and their counts.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunDone {
    pub view: String,
    pub run: u64,
    pub files: u64,
    pub matches: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub off: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<ScopeDone>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kinds: Option<Vec<KindCount>>,
}

/// How many of a Symbol search's definitions are of KIND (`fn`, `macro`, `var`, `type`, `other`).
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KindCount {
    pub kind: String,
    pub count: u64,
}

/// What a git scope (Changed, Staged, Branch) searched: FILES files of the repository (before the globs), the
/// SUBMODULES and DELETED files it skipped, Branch's BASE, why it is empty (WHY_EMPTY), or why Branch has no base to
/// take (NEEDS_BASE: the view asks, `search/scope-bases`).
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScopeDone {
    pub files: u64,
    #[serde(default)]
    pub submodules: u64,
    #[serde(default)]
    pub deleted: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why_empty: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_base: Option<String>,
}

/// `search/files`: rank ROOT's file names for QUERY and answer the N best as paths relative to ROOT, best first
/// ([`FilesAnswer`]). A repository's names are what git lists (nothing is read), elsewhere a walk that follows no link
/// and applies `.gitignore` files; binary, large and linked files are listed. Dot paths and secret-looking names are
/// left out, as in every agent's search. A call with VIEW (rows sent to a hub-fed view as `view-patch`) is refused
/// until the Living Document UI feeds views again.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FilesParams {
    /// The hub-fed view that shows the rows (`view/env`); absent: the answer has the paths.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<String>,
    pub root: AbsPath,
    /// Words, each of which a path must hold (case-insensitive); empty: every file.
    pub query: String,
    /// How many paths, 1 to 200; default 100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 200))]
    pub n: Option<u32>,
    /// Default: the setting `search.ignore-rules`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignore: Option<GrepIgnore>,
    /// True: only a file whose name (the basename) holds every word (the Explorer's Find). Default false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<bool>,
    /// File and folder names left out, as the Explorer's `exclude` (exact, or globs with `*` and `?`), at most 256:
    /// a path any part of which is one is not listed. Default none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude: Option<Vec<String>>,
}

/// `search/symbol-at`: the name of the innermost symbol that FILE (relative to ROOT, read from disk) defines around
/// LINE, from Hrafn's outline of it; what the editor's agent line shows for a buffer that is saved.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SymbolAtParams {
    pub root: AbsPath,
    /// Relative to ROOT, inside it.
    pub file: String,
    /// From 1.
    pub line: u32,
}

/// `search/symbol-at`'s answer: NAME is absent when no symbol holds the line (or the file is not read: missing, larger
/// than 2 MB).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SymbolAt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// What the user must know of this answer: a bypass of the deny-list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

/// How `search/symbols` matches a name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum NameMatch {
    /// Exact, else prefix, else contains; the answer says which matched.
    Auto,
    /// Equal, case and all.
    Exact,
    /// Starts with it, ignoring case.
    Prefix,
    /// Holds it, ignoring case.
    Contains,
    /// A regular expression (Rust's `regex` syntax) over the names.
    Regex,
}

/// `search/symbols`: where names are defined, in ROOT's view.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SymbolsParams {
    pub root: AbsPath,
    /// A name, a prefix, part of a name or a regular expression, 1 to 200 characters. NAME or NAMES, not both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Several names, 1 to 20 of 1 to 200 characters, each answered on its own (`by_name`); the match defaults to
    /// `exact` for them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub names: Option<Vec<String>>,
    /// Default `auto` (`exact` with NAMES).
    #[serde(default, rename = "match", skip_serializing_if = "Option::is_none")]
    pub mode: Option<NameMatch>,
    /// Only these kinds (`function`, `method`, `struct`, `class`, `macro`, `variable`, …), at most 12.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<Vec<String>>,
    /// Only files this glob (relative to ROOT) matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Default `all`; tests are listed after code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<Scope>,
    /// 1 to 100; default 20.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 100))]
    pub k: Option<u32>,
    /// True: the base's rows even when ROOT is a linked worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<bool>,
    /// The asking agent's key: its overlay's changed files are read in place of the index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

/// One definition.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SymbolHit {
    pub path: String,
    pub name: String,
    pub kind: String,
    pub line_start: u32,
    pub line_end: u32,
    /// The definition's head (its lines up to the one that names it, before a `{`).
    pub sig: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc1: Option<String>,
    /// The definition around it in the same file (a method's impl or class).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    /// `code`, `test` or `docs`.
    pub class: String,
    /// The text that answered is not the disk's (none: it is).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<TextSource>,
}

/// How current a structural answer is: the files tier 1 has still to index, and the view that answered.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Fresh {
    pub files_pending: u32,
    pub view: QueryView,
    /// How many files of the asking agent's overlay the answer read in place of the index (no vectors for them).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub overlay_files: u32,
}

/// Why an index with LAGS cannot say that there is nothing: it has no grammar for some of the files, or its rows of them
/// are not complete. None when it can. An answer that found nothing says this in place of "nothing", and a caller that
/// asks whether the index can answer at all gets the same words.
pub fn not_known(lags: &[QueryViewLag]) -> Option<String> {
    let why: Vec<String> = lags.iter().filter_map(QueryViewLag::not_known).collect();
    (!why.is_empty()).then(|| why.join("; "))
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct SymbolsAnswer {
    /// The match that answered (never `auto`).
    pub matched: NameMatch,
    /// With NAMES: every group's hits, in the order of the names.
    pub symbols: Vec<SymbolHit>,
    /// With NAMES: one group per name, in their order; a name with no definition has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by_name: Option<Vec<SymbolsOfName>>,
    pub fresh: Fresh,
    /// As [`SymbolAt::notice`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

/// The definitions of one of `search/symbols`' NAMES.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct SymbolsOfName {
    pub name: String,
    pub matched: NameMatch,
    pub symbols: Vec<SymbolHit>,
}

/// `search/outline`: one file's definitions, in ROOT's view.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OutlineParams {
    pub root: AbsPath,
    /// Relative to ROOT, inside it.
    pub path: String,
    /// Each definition's first doc line; default true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docs: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<bool>,
    /// The asking agent's key: its overlay's changed files are read in place of the index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

/// One definition of an outline; DEPTH counts the definitions around it.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OutlineEntry {
    pub name: String,
    pub kind: String,
    pub line_start: u32,
    pub line_end: u32,
    pub sig: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc1: Option<String>,
    pub depth: u32,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct OutlineAnswer {
    pub path: String,
    /// The language the index parsed it as (`rust`, `elisp`, `text`, …).
    pub lang: String,
    pub entries: Vec<OutlineEntry>,
    pub fresh: Fresh,
    /// As [`SymbolAt::notice`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
    /// As [`SymbolHit::source`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<TextSource>,
}

/// `search/list`.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListParams {
    /// False: no store's rows and bytes are counted (`files`, `chunks` and `bytes` are 0), for a caller that wants
    /// the roots alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counts: Option<bool>,
}

/// `search/why`: which layer and rule decide whether a file is indexed.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WhyParams {
    pub root: AbsPath,
    /// Relative to ROOT, inside it.
    pub path: String,
    /// Only whether the open index of ROOT's project has the file, read from its rows: `index` when it has, `ignored`
    /// when it has not, `unknown` when the project or its view of the worktree is not ready. No rule is read and no git
    /// runs: what a hook asks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<bool>,
}

/// What the rules do with a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum WhyVerdict {
    Index,
    NoEmbed,
    Ignored,
    /// With `held` only: the project is not open, or its view of the worktree is not ready, so nothing is known.
    Unknown,
}

/// The layer that decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum WhyLayer {
    Builtin,
    Repo,
    User,
}

/// The list of that layer that decided (`default`: none did).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum WhyList {
    Include,
    Ignore,
    NoEmbed,
    Default,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WhyAnswer {
    pub verdict: WhyVerdict,
    pub layer: WhyLayer,
    pub list: WhyList,
    /// The rule line that matched (`!` and all); none when no line did (the allowlist, or no rule at all).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// As [`SymbolAt::notice`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

/// What a repo map ranks: code only, or tests and docs too.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum MapScope {
    Code,
    All,
}

/// `search/map`: the most-referenced definitions of ROOT's view, cut to a token budget.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MapParams {
    pub root: AbsPath,
    /// Tokens the map may take (an estimate: characters ÷ 4), 256 to 32,000; default 2,000.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<u32>,
    /// Files to centre on, relative to ROOT and inside it, at most 50; they are left out of the listing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<Vec<String>>,
    /// Identifiers whose definitions rank higher, at most 50.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub names: Option<Vec<String>>,
    /// Default `code`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<MapScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<bool>,
}

/// One file of a map: its rank and the definitions shown.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct MapFile {
    pub path: String,
    pub rank: f64,
    pub defs: Vec<OutlineEntry>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct MapAnswer {
    /// The map as the agent reads it; its last line gives the counts and the estimate.
    pub text: String,
    pub files: Vec<MapFile>,
    /// The estimate of `text` (characters ÷ 4).
    pub tokens: u32,
    /// The files ranked.
    pub files_total: u32,
    pub fresh: Fresh,
    /// As [`SymbolAt::notice`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

/// `search/usages`: where a name is used in ROOT's view, by name only.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UsagesParams {
    pub root: AbsPath,
    /// 1 to 200 characters. NAME or NAMES, not both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Several names, 1 to 20 of 1 to 200 characters, each answered on its own (`by_name`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub names: Option<Vec<String>>,
    /// Default `all`; tests are ranked after code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<Scope>,
    /// The page size, 1 to [`USAGES_MAX_LIMIT`]; [`USAGES_DEFAULT_LIMIT`] when not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<bool>,
    /// The `next` of the page before: the page after it, read at the same epoch, with the same other params. A cursor
    /// of an older epoch is refused (`invalid-params`, `cursor`): ask again from the first page. One NAME only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<Cursor>,
    /// Only the usages in files that match one of these globs (as `search/query`'s `include`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include: Option<Vec<String>>,
    /// Never the usages in files that match one of these globs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude: Option<Vec<String>>,
    /// The asking agent's key: its overlay's changed files are read in place of the index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

/// One file's use of the name.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Usage {
    pub path: String,
    /// The first line it is used on.
    pub line: u32,
    /// The first lines it is used on, at most 8.
    #[schemars(length(max = 8))]
    pub lines: Vec<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 8))]
    pub text: Vec<String>, // the text of each of `lines`; empty where it was not read
    /// How often the file uses it.
    pub n: u32,
    /// The innermost definition holding `line`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enclosing: Option<String>,
    pub rank: f64,
    /// As [`SymbolHit::source`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<TextSource>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct UsagesAnswer {
    /// Where the name is defined (exact). With NAMES: none (each group has its own, in `by_name`).
    #[schemars(length(max = 256))]
    pub defined: Vec<SymbolHit>,
    /// The page of usages. With NAMES: none (each group has its own, in `by_name`).
    #[schemars(length(max = 100))]
    pub usages: Vec<Usage>,
    /// With NAMES: one group per name, in their order (at most 50).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 50))]
    pub by_name: Option<Vec<UsagesOfName>>,
    pub fresh: Fresh,
    /// The cursor of the next page (one NAME only); none: this was the last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Cursor>,
    /// As [`SymbolAt::notice`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

/// How many usages `search/usages` answers in a page when `limit` is not given.
pub const USAGES_DEFAULT_LIMIT: u32 = 20;

/// The most usages that `limit` of `search/usages` may ask for.
pub const USAGES_MAX_LIMIT: u32 = 100;

/// Where one of `search/usages`' NAMES is defined and used.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct UsagesOfName {
    pub name: String,
    pub defined: Vec<SymbolHit>,
    pub usages: Vec<Usage>,
}

/// `search/commits`: a question to a project's history (Hrafn §11B). Every field narrows it; with no `query` the
/// commits come newest first (a `symbol`'s life oldest first).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommitsParams {
    pub root: AbsPath,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// The commits that touched this file (relative to ROOT), through its renames.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The life of a definition of this name: the commits that added, changed or removed it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    /// Part of the author's name, any case.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// Author time, seconds since the epoch, inclusive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<i64>,
    /// Only the commits this branch or tag reaches (none for a name the repository does not have).
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub git_ref: Option<String>,
    /// With `symbol`: git's own line history of the definition (`git log -L :symbol:file`, the file `path` or where
    /// the symbol last was), at most 50 commits, newest first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exact: Option<bool>,
    /// The most commits (default 10, at most 100).
    #[schemars(range(max = 100))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub k: Option<u32>,
}

/// One hunk of a commit: its changed lines (`+`/`-` prefixed) and where they are in the new file.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommitHunk {
    pub path: String,
    pub line_start: u32,
    pub line_end: u32,
    pub text: String,
}

/// One commit of a `search/commits` answer.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct CommitHitWire {
    pub sha: String,
    pub subject: String,
    /// Author time, seconds since the epoch.
    pub time: i64,
    pub author: String,
    pub score: f64,
    /// The routes that found it: `keyword`, `vector`, `path`, `symbol`.
    pub routes: Vec<String>,
    /// The hunk that matched best.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hunk: Option<CommitHunk>,
    /// A symbol's life: `added`, `changed` or `removed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<String>,
    /// The file's path in that commit, for a `path` or `symbol` question.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The work graph's task, plan and session of the commit, when it has them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

/// The history index's state.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HistoryState {
    pub commits: u64,
    /// Vectors still to make (the keyword and path routes answer meanwhile).
    pub missing: u64,
    /// Why they wait, in the words of the file index's state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct CommitsAnswer {
    pub commits: Vec<CommitHitWire>,
    pub history: HistoryState,
    /// As [`SymbolAt::notice`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

/// `search/commit`: one commit of a project's history, by its sha or a prefix of four or more characters that names
/// one; with `query`, only the hunks that hold one of its words (all when none does).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommitParams {
    pub root: AbsPath,
    pub sha: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
}

/// A file of a commit and how history keeps it (`embed`, `keyword`: rows without vectors, `names`: listed only).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommitFile {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    /// `A`, `M`, `D` or `R`.
    pub status: String,
    pub treat: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct CommitAnswer {
    pub sha: String,
    pub subject: String,
    pub body: String,
    pub author: String,
    pub time: i64,
    pub merge: bool,
    /// A commit of more than 200 files: its hunks are of its first 50 files only.
    pub cut: bool,
    pub files: Vec<CommitFile>,
    pub hunks: Vec<CommitHunk>,
    /// As [`SymbolAt::notice`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

/// `search/files`' answer with a view (the view path, switched off with the views): QUERY numbers the query.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FilesStarted {
    pub query: u64,
}

/// `search/files`' answer: the paths, relative to the root, best first.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct FilesAnswer {
    pub files: Vec<String>,
    /// As [`SymbolAt::notice`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

/// `explorer/subscribe`: list ROOTS, and inside them the folders of EXPANDED, for the Explorer's hub-fed VIEW: its
/// model (a `tree` of path nodes, a folder open when it is a root or in EXPANDED) and its rows (one per entry, guides
/// and chevron, the path over the row) go to every class of VIEW. Folders come first, then names in natural,
/// case-insensitive order; the names a version-control folder, `.DS_Store`, `__pycache__` and `.#…` locks never show.
/// An open folder whose only entry is a folder shares its row with it (`src/app`) unless COMPACT is false. A newer
/// subscription of the same view stops this one; ask again with the new EXPANDED to open or close a folder.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExplorerParams {
    /// The hub-fed view that shows the rows (`view/env`).
    pub view: String,
    /// The roots, 1 to 16 existing folders.
    pub roots: Vec<AbsPath>,
    /// The open folders under the roots (no trailing slash), at most 10000.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expanded: Vec<AbsPath>,
    /// Join single-folder chains on one row; default on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact: Option<bool>,
    /// A level's indent on a graphical display, in logical px (the density's `tree-indent`); default 12.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub indent: Option<u32>,
    /// Names never listed, at most 256: exact names or globs (`*` any run, `?` one character); default `.git`,
    /// `.hg`, `.svn`, `.DS_Store`, `__pycache__` and `.#*`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude: Option<Vec<String>>,
    /// Find: list only these files (at most 5000) under the roots, each with the folders above it open; nothing is
    /// read from disk and nothing watched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub only: Option<Vec<AbsPath>>,
    /// How many entries the model and the rows hold, 50 to 20000 (what the editor shows and a margin; `view/window`
    /// moves it); default 20000.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<u32>,
    /// An entry the window must hold once listed (a reveal): when it falls outside, the window moves to hold it a
    /// quarter of the way down.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub around: Option<AbsPath>,
}

/// `explorer/subscribe`'s answer: LISTING numbers the listing.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExplorerStarted {
    pub listing: u64,
}

/// What the Search view's Find means: the mode and what was typed, with the mode's toggles.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "mode", rename_all = "lowercase", deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub enum FindQuery {
    /// Text or a regular expression (`hrafn::exact`).
    Text {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        case: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        word: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        regexp: Option<bool>,
    },
    /// Definitions and uses of a name, from the index (by name only).
    Symbol {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        case: Option<bool>,
        /// Only the definitions of these kinds (`fn`, `type`, `macro`, `var`) and the uses in their files; none or
        /// empty is every kind (the view's kind chips).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kinds: Option<Vec<String>>,
    },
    /// A question about what the code does (Hrafn's hybrid query).
    Meaning { question: String },
    /// A code pattern with metavariables (`$A` one node, `$$$A` any number, `$_` one unnamed; ast-grep's syntax),
    /// matched in each file's syntax tree (`hrafn::structural`). LANG (Hrafn's name: `rust`, `elisp`, …) narrows to
    /// one language's files; none is every language the pattern parses in.
    Pattern {
        pattern: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lang: Option<String>,
    },
}

impl FindQuery {
    /// What was typed: the text, the name or the question.
    pub fn typed(&self) -> &str {
        match self {
            FindQuery::Text { text, .. } => text,
            FindQuery::Symbol { name, .. } => name,
            FindQuery::Meaning { question } => question,
            FindQuery::Pattern { pattern, .. } => pattern,
        }
    }
}

/// Which files a search looks in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ScopeKind {
    /// The root, the ignore rules as set.
    Project,
    /// One file: the view's origin buffer.
    File,
    /// The files normal buffers visit under the root.
    Open,
    /// The working tree's modified, added and untracked files.
    Changed,
    /// The files whose index entry differs from HEAD (their working-tree text is searched).
    Staged,
    /// The files changed since the merge base of HEAD and BASE, and the working tree's changes.
    Branch,
}

/// A search's scope: its kind, Branch's base (none: the upstream, else `main`, else `master`), whether only matches
/// in changed lines count (Changed, Staged, Branch), and the files of File and Open (the editor's state, never saved).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct SearchScope {
    pub kind: ScopeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_lines: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<AbsPath>>,
}

/// A search as the user made it: what recent and saved searches keep, and what a click runs again.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct SearchSpec {
    pub query: FindQuery,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<SearchScope>,
    /// Globs; each string may hold several, comma-separated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude: Option<Vec<String>>,
}

/// One saved search: its NAME, the search, whether it is PINNED to the view's header (a live count), whether it comes
/// from the project's `.drgnx/searches.toml` (PROJECT: read-only here) and whether the user shared it there (SHARED).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SavedSearch {
    pub name: String,
    pub search: SearchSpec,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub project: bool,
    #[serde(default)]
    pub shared: bool,
}

/// `search/recent`'s answer: ROOT's recent searches, newest first (at most 50).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct RecentAnswer {
    pub recent: Vec<SearchSpec>,
}

/// `search/saved/list`'s answer: the hub's saved searches of ROOT, then the project's; PROBLEMS names each search of
/// `.drgnx/searches.toml` that was refused, and why.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct SavedList {
    pub saved: Vec<SavedSearch>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<String>,
}

/// `search/saved/put`: save SEARCH under NAME in ROOT (a search of that name is replaced).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SavedPutParams {
    pub root: AbsPath,
    pub name: String,
    pub search: SearchSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
}

/// `search/saved/delete` and `search/saved/share`: ROOT's saved search NAME.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SavedNameParams {
    pub root: AbsPath,
    pub name: String,
}

/// `search/saved/share`'s answer: the file it was written to.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SavedShared {
    pub path: AbsPath,
}

/// `search/scope-bases`'s answer: the Branch scope's menu. CURRENT is the branch (none: detached or unborn),
/// UPSTREAM its upstream, DEFAULT the base Branch uses when none is chosen (none: it must ask), RECENT the branches
/// most recently committed to.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = crate::cap::lists_256)]
pub struct ScopeBases {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    pub recent: Vec<String>,
    pub detached: bool,
}

/// A vector pack of a repo's vectors (`search/export`).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ExportParams {
    pub root: AbsPath,
    /// Where to write it. Without it the pack goes into the repo's `.drgnx/packs/`; a place outside the repo is the
    /// user's to name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out: Option<AbsPath>,
    /// The tree of this branch instead of the folder's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Every key of every tree the repo's index has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub all_trees: Option<bool>,
    /// The history's rows and vectors too (off by default: a commit message can name people and machines).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<bool>,
}

impl ExportParams {
    /// Whether the pack takes the history: only when the caller asked (`history: true`).
    pub fn wants_history(&self) -> bool {
        self.history == Some(true)
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExportAnswer {
    pub path: AbsPath,
    /// The file's sha256, hex: its name among packs.
    pub sha256: String,
    /// Vectors in it, chunk and path.
    pub keys: u64,
    /// What a pack is: a file that can recreate the code's text. Shown before the path.
    pub warning: String,
}

/// A vector pack merged into the machine's cache (`search/import`).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct ImportParams {
    pub file: AbsPath,
    /// A project whose index is current before the keys are matched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<AbsPath>,
    /// Keep the whole pack, for a repo opened later, and for a model no source here can use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_all: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportAnswer {
    /// The pack's fingerprint (64 hex characters) and its model.
    pub fingerprint: String,
    pub label: String,
    pub keys_in_pack: u64,
    /// Written to the cache now.
    pub kept: u64,
    /// No repo here references them.
    pub skipped_unreferenced: u64,
    /// Referenced, and the cache had them.
    pub already_had: u64,
}

/// `search/read`: lines of one file of a view, a symbol it defines or a handle, answered as the agent SESSION is to be told
/// (what it was sent before is not sent again). One of PATH (with LINES, or alone: the file's first lines), SYMBOL (with
/// PATH to name its file) or HANDLE.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadParams {
    /// The view's root: the project's root, or a worktree of it.
    pub root: AbsPath,
    /// The agent whose seen ledger answers (a bridge identity, or `session:SID`); none: the full text, no ledger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// A file, relative to ROOT and inside it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// `A-B`: the lines of PATH (1-based, both in).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<String>,
    /// A definition's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    /// A handle (`H:…`) of an earlier answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    /// The full text whatever the ledger says (the client lost an earlier answer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fresh: Option<bool>,
    /// True: a range of many bytes is answered folded (signatures, one line for each body), with no proof. None: every
    /// line of the range.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fold: Option<bool>,
    /// A number on each line. None: the lines as the file has them; the last line says the range.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub numbers: Option<bool>,
}

/// What `search/read` answers: the text an agent reads.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadAnswer {
    pub text: String,
    /// As [`SymbolAt::notice`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

pub(crate) fn methods() -> Vec<Method> {
    let of_the_search = of_the_search().into_iter().map(|m| Method {
        served_by: Some(crate::service::Service::Index),
        ..m
    });
    of_the_hub().into_iter().chain(of_the_search).collect()
}

/// The rows that the hub answers itself, so that they work while the search has no process.
fn of_the_hub() -> Vec<Method> {
    vec![
        method!(
            "search/read", SearchRead(ReadParams) -> ReadAnswer,
            size: Small,
            classes: [User], writes: false,
            doc: "lines of a file of a project's view, a symbol or a handle, as text with line numbers and the range's handle; for an agent session (its seen ledger), a range it was sent and that did not change answers one line, and a changed one its diff",
        ),
        method!(
            "search/bypass-deny", SearchBypassDeny(BypassDenyParams) -> DenyListStatus,
            size: Small,
            classes: [User], writes: true,
            doc: "let the search go on while personal-notes-deny.json has a problem: without accept it only answers the problem and its mark, with accept (that mark) it starts the bypass, with off it ends it; the bypass ends when the file changes and when the hub restarts; the user's, never an MCP tool's",
        ),
    ]
}

/// The rows that the process of the search answers.
fn of_the_search() -> Vec<Method> {
    vec![
        method!(
            "search/query", SearchQuery(QueryParams) -> QueryAnswer,
            size: Small,
            classes: [User], writes: false,
            doc: "hybrid keyword, symbol, path and vector results for a question about a project's code; every answer says which model took part and what lags",
        ),
        method!(
            "search/status", SearchStatus(RootParams) -> StatusAnswer,
            size: Small,
            classes: [User], writes: false,
            doc: "a project's index: files and chunks per class, coverage errors, the lag, the models that have vectors, tier 2's state and the embed worker's device",
        ),
        method!(
            "search/index", SearchIndex(IndexParams) -> Started,
            size: Small,
            classes: [User], writes: true,
            doc: "start or rebuild a project's index; now overrides the battery and load gates",
        ),
        method!(
            "search/embed-retry", SearchEmbedRetry(Empty) -> bool,
            size: Small,
            classes: [User], writes: false,
            doc: "Retry now: every embedder of the chain that backs off is asked again at the hub's next tick",
        ),
        method!(
            "search/embedders", SearchEmbedders(Empty) -> EmbeddersAnswer,
            size: Small,
            classes: [User], writes: false,
            doc: "the built-in model's state and device, the servers that can embed and which answer, and the model a query prefers",
        ),
        method!(
            "search/model-download", SearchModelDownload(DownloadParams) -> Started,
            size: Small,
            classes: [User], writes: true,
            doc: "download the built-in model after the user agreed to its size; nothing downloads without this consent",
        ),
        method!(
            "search/model-import", SearchModelImport(ModelImportParams) -> ModelImportAnswer,
            size: Small,
            classes: [User], writes: true,
            doc: "install a model from a folder on this machine (an air-gapped install): every file checked by its sum, then linked or copied; refused while an install of the model runs",
        ),
        method!(
            "search/symbol-at", SearchSymbolAt(SymbolAtParams) -> SymbolAt,
            size: Small,
            classes: [User], writes: false,
            doc: "the name of the innermost symbol a file (read from disk) defines around a line, from Hrafn's outline; none outside every symbol",
        ),
        method!(
            "search/symbols", SearchSymbols(SymbolsParams) -> SymbolsAnswer,
            size: Small,
            classes: [User], writes: false,
            doc: "where names are defined in a project's view (exact, prefix, contains or a regular expression), from the index alone: lines, signature, first doc line, the definition around it; code before tests",
        ),
        method!(
            "search/outline", SearchOutline(OutlineParams) -> OutlineAnswer,
            size: Small,
            classes: [User], writes: false,
            doc: "one indexed file's definitions in file order with their lines, signatures and nesting, from the index alone; an error for a file the view does not index",
        ),
        method!(
            "search/why", SearchWhy(WhyParams) -> WhyAnswer,
            size: Small,
            classes: [User], writes: false,
            doc: "why a file is or is not indexed: the verdict (index, no-embed, ignored) with the layer (built-in, repo, user), the list and the rule line that decided it",
        ),
        method!(
            "search/map", SearchMap(MapParams) -> MapAnswer,
            size: Small,
            classes: [User], writes: false,
            doc: "a map of a project's view for a first look: the most-referenced definitions (signatures and lines) ranked by PageRank over the files' references, optionally centred on focus files and names, cut to a token budget (an estimate)",
        ),
        method!(
            "search/usages", SearchUsages(UsagesParams) -> UsagesAnswer,
            size: Paged { default: USAGES_DEFAULT_LIMIT, max: USAGES_MAX_LIMIT },
            classes: [User], writes: false,
            doc: "where a name is used in a project's view, by name only (no type resolution): the files and first lines, under the definition that uses it, ranked by the using file; its definitions first; a page at a time (limit, cursor; next in the answer, for one name)",
        ),
        method!(
            "search/commits", SearchCommits(CommitsParams) -> CommitsAnswer,
            size: Small,
            classes: [User], writes: false,
            doc: "a project's history searched: commits ranked over their messages and hunks (keyword, vector, path), or narrowed to a file through its renames, a definition's life, an author or a time; each with its best hunk and, when the work graph has it, its task",
        ),
        method!(
            "search/commit", SearchCommit(CommitParams) -> CommitAnswer,
            size: Small,
            classes: [User], writes: false,
            doc: "one commit of a project's history: its message, author, files (with how history keeps each) and hunks; a sha it does not have is an error on sha",
        ),
        method!(
            "search/recent", SearchRecent(RootParams) -> RecentAnswer,
            size: Small,
            classes: [User], writes: false,
            doc: "a project's recent searches, newest first (the last 50): each search that stood past the typing pause and was not empty, with its mode, toggles, replacement, scope and globs",
        ),
        method!(
            "search/saved/list", SearchSavedList(RootParams) -> SavedList,
            size: Small,
            classes: [User], writes: false,
            doc: "a project's saved searches: the hub's, then the project's .drgnx/searches.toml (read as data only, nothing evaluated; a refused search is named in problems)",
        ),
        method!(
            "search/saved/put", SearchSavedPut(SavedPutParams) -> bool,
            size: Small,
            classes: [User], writes: true,
            doc: "save a search under a name for a project (the hub's state, not the project's files); a search of that name is replaced",
        ),
        method!(
            "search/saved/delete", SearchSavedDelete(SavedNameParams) -> bool,
            size: Small,
            classes: [User], writes: true,
            doc: "delete a project's saved search from the hub's state; false when there is none of that name",
        ),
        method!(
            "search/saved/share", SearchSavedShare(SavedNameParams) -> SavedShared,
            size: Small,
            classes: [User], writes: true,
            doc: "write a saved search into the project's .drgnx/searches.toml as a [[search]] row (atomically: a temporary file, then a rename; the comments and the other rows kept as they were), on the user's click",
        ),
        method!(
            "search/files", SearchFiles(FilesParams) -> FilesAnswer,
            size: Small,
            classes: [User], writes: false,
            doc: "rank a folder's file names for a query and answer the best as paths (at most 200): git's list in a repository, a walk that follows no link elsewhere; the agents' files tool; a call that names a view is refused until the Living Document UI feeds views",
        ),
        method!(
            "search/scope-bases", SearchScopeBases(RootParams) -> ScopeBases,
            size: Small,
            classes: [User], writes: false,
            doc: "the Branch scope's menu for a folder's repository: the current branch, its upstream, the default base, the recent branches, and whether HEAD is detached",
        ),
        method!(
            "search/typing", SearchTyping(Empty) -> Empty,
            size: Small,
            classes: [User], writes: false,
            doc: "the editor's keystroke signal: the vectors wait between requests while typing holds",
        ),
        method!(
            "search/export", SearchExport(ExportParams) -> ExportAnswer,
            size: Small,
            classes: [User], writes: true,
            doc: "write a vector pack: the vectors (no paths, no text) of the keys a repo's tree references, from the cache; the file is source-equivalent and the answer says so",
        ),
        method!(
            "search/import", SearchImport(ImportParams) -> ImportAnswer,
            size: Small,
            classes: [User], writes: true,
            doc: "merge a vector pack into the cache: only the keys a repo store here references (or all with keep_all); a model no source here can use is refused unless keep_all",
        ),
        method!(
            "search/list", SearchList(ListParams) -> ListAnswer,
            size: Small,
            classes: [User], writes: false,
            doc: "every root this machine keeps an index of: its state, why it waits, its files, chunks and bytes",
        ),
        method!(
            "search/pause", SearchPause(ManageParams) -> ManageAnswer,
            size: Small,
            classes: [User], writes: true,
            doc: "pause a root's index (or every root's with all): the batch in flight finishes, then tier 2 holds until resume; kept across restarts and changes; the user's, never an MCP tool's",
        ),
        method!(
            "search/extra-gpus", SearchExtraGpus(ExtraGpusParams) -> ExtraGpusAnswer,
            size: Small,
            classes: [User], writes: true,
            doc: "answer the one-time notice about GPUs beyond the chosen one: use turns search.gpus to all, dismiss leaves it; either is stored (search.gpus-noticed) so the notice is not shown again for that set; the user's, never an MCP tool's",
        ),
        method!(
            "search/resume", SearchResume(ManageParams) -> ManageAnswer,
            size: Small,
            classes: [User], writes: true,
            doc: "resume a paused or stopped index: it goes on with the keys still missing; the user's, never an MCP tool's",
        ),
        method!(
            "search/stop", SearchStop(ManageParams) -> ManageAnswer,
            size: Small,
            classes: [User], writes: true,
            doc: "stop a root's index now: what it finished stays; the next change or search/index goes on; the user's, never an MCP tool's",
        ),
        method!(
            "search/delete", SearchDelete(DeleteParams) -> DeleteAnswer,
            size: Small,
            classes: [User], writes: true,
            doc: "delete a root's index (confirm must be true): its store, its packs and the vectors no other root holds; recorded with its reason; the user's, never an MCP tool's",
        ),
        method!(
            "search/packs-reload", SearchPacksReload(Empty) -> bool,
            size: Small,
            classes: [User], writes: true,
            doc: "read the installed grammars and fetched packs again and parse with them from now on; true when the parser set changed (the code indexes parse their files again); the user's, never an MCP tool's",
        ),
        method!(
            "search/forget-pin", SearchForgetPin(ForgetPinParams) -> bool,
            size: Small,
            classes: [User], writes: true,
            doc: "forget a vectors provider's pinned certificate: the next answer pins the one it shows",
        ),
        method!(
            "embed/serve-start", EmbedServeStart(ServeStartParams) -> ServeAnswer,
            size: Small,
            classes: [User], writes: true,
            doc: "serve this machine's vector cache and embedders over the vector protocol v1 (TLS, or plain HTTP on loopback or a Tailscale address); the token is shown the first time only",
        ),
        method!(
            "embed/serve-stop", EmbedServeStop(Empty) -> bool,
            size: Small,
            classes: [User], writes: true,
            doc: "stop serving vectors; false when none was served",
        ),
        method!(
            "embed/serve-token", EmbedServeToken(Empty) -> ServeToken,
            size: Small,
            classes: [User], writes: true,
            doc: "a new token for the vector server, shown once; the old one is refused from the next request",
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_serve_token_never_prints() {
        let t = ServeToken {
            token: hulda::Secret::new("tok-0123456789".into()),
        };
        for shown in [format!("{t:?}"), format!("{:#?}", t), t.token.to_string()] {
            assert!(!shown.contains("tok-0123456789"), "{shown}");
        }
        assert!(format!("{t:?}").contains(hulda::REDACTED));
        let wire = serde_json::to_value(&t).unwrap();
        assert_eq!(wire["token"], "tok-0123456789");
        let back: ServeToken = serde_json::from_value(wire).unwrap();
        assert_eq!(back.token.expose(), "tok-0123456789");
    }

    /// The kinds of the state in a schema of `search/status`'s or `search/list`'s answer: the values of the `kind`
    /// property of the `IndexState` alternatives (a typed state lists each; a free string would list none).
    fn state_kinds(method: &str) -> Vec<String> {
        let m = crate::registry::find(method).unwrap();
        let schema = serde_json::to_value((m.result)()).unwrap();
        let alternatives = schema["$defs"]["IndexState"]["oneOf"]
            .as_array()
            .unwrap_or_else(|| panic!("{method}: the state has no alternatives: {schema}"));
        alternatives
            .iter()
            .map(|a| {
                let kind = &a["properties"]["kind"];
                kind["const"]
                    .as_str()
                    .or_else(|| kind["enum"][0].as_str())
                    .unwrap_or_else(|| panic!("{method}: an alternative has no kind: {a}"))
                    .to_owned()
            })
            .collect()
    }

    #[test]
    fn the_status_state_is_an_enum_in_the_schema() {
        for method in ["search/status", "search/list"] {
            assert_eq!(
                state_kinds(method),
                ["idle", "running", "paused", "stopped"],
                "{method}"
            );
        }
    }

    #[test]
    fn a_state_the_enum_does_not_name_is_a_typed_error() {
        let bad = serde_json::json!({"kind": "napping"});
        assert!(serde_json::from_value::<IndexState>(bad).is_err());
        let no_reason = serde_json::json!({"kind": "paused", "text": "x"});
        assert!(serde_json::from_value::<IndexState>(no_reason).is_err());
        let ok = serde_json::json!({"kind": "paused", "why": "disk-floor", "text": "x"});
        assert_eq!(
            serde_json::from_value::<IndexState>(ok).unwrap(),
            IndexState::Paused {
                why: PauseWhy::DiskFloor,
                text: "x".into()
            }
        );
    }

    /// `search/export` as the wire sends it: the history goes into a pack only when the call says `history: true`.
    #[test]
    fn export_takes_the_history_only_when_asked() {
        let of = |v: serde_json::Value| -> bool {
            serde_json::from_value::<ExportParams>(v)
                .unwrap()
                .wants_history()
        };
        assert!(!of(serde_json::json!({"root": "/r"})), "absent: no history");
        assert!(!of(serde_json::json!({"root": "/r", "history": false})));
        assert!(of(serde_json::json!({"root": "/r", "history": true})));
    }

    fn view_of(worktree: Option<&str>, lags: Vec<QueryViewLag>) -> QueryView {
        QueryView {
            worktree: worktree.map(str::to_string),
            differing_files: 298,
            state: worktree.map_or("base", |_| "live").into(),
            at: worktree.map(|_| "9f863b648aa0".into()),
            base: Some("a96363f2d11e".into()),
            lags,
            unplaced: 0,
        }
    }

    /// The line says that the editor's unsaved text was not read, and how many unsaved texts name no file: that number
    /// leaves an exact answer exact.
    #[test]
    fn the_view_line_tells_what_it_could_not_show_of_the_editor() {
        let unread = QueryViewLag {
            why: "editor-unread".into(),
            files: vec![],
            more: 0,
        };
        assert_eq!(
            view_of(None, vec![unread]).line(),
            "base at a96363f; lags: the editor's unsaved text could not be read, the saved text answers"
        );
        let of = |unplaced| QueryView {
            unplaced,
            ..view_of(None, vec![])
        };
        assert_eq!(
            of(1).line(),
            "base at a96363f; exact; the editor has 1 unsaved text that cannot be read and that names no file"
        );
        assert_eq!(
            of(2).line(),
            "base at a96363f; exact; the editor has 2 unsaved texts that cannot be read and that name no file"
        );
    }

    /// The line says the commits the view was made at, and `exact` only when nothing lags; a lag is named with its
    /// paths, the rest counted. No view says "current".
    #[test]
    fn the_view_line_is_exact_or_names_the_lag() {
        assert_eq!(view_of(None, vec![]).line(), "base at a96363f; exact");
        assert_eq!(
            view_of(Some("standards"), vec![]).line(),
            "worktree standards at 9f863b6: 298 files differ from the base at a96363f (main checkout, with uncommitted files); exact"
        );
        let lag = QueryViewLag {
            why: "owed".into(),
            files: vec!["a.rs".into(), "b.rs".into()],
            more: 3,
        };
        let line = view_of(Some("standards"), vec![lag]).line();
        assert!(!line.contains("current"), "{line}");
        assert!(!line.contains("exact"), "{line}");
        assert!(
            line.ends_with("; lags: saved files not parsed yet: a.rs, b.rs (+3 more)"),
            "{line}"
        );
        let opens = QueryView {
            state: "seeding".into(),
            at: None,
            ..view_of(
                Some("standards"),
                vec![QueryViewLag {
                    why: "seeding".into(),
                    files: vec![],
                    more: 0,
                }],
            )
        };
        assert_eq!(
            opens.line(),
            "base at a96363f in place of worktree standards; lags: the worktree is opened now and its first rows are \
             being made, the base answers"
        );
        let git = QueryViewLag {
            why: "git-locked".into(),
            files: vec![],
            more: 0,
        };
        assert!(
            view_of(None, vec![git])
                .line()
                .ends_with("; lags: git is writing the index, the last pass answered"),
        );
        let packs = QueryViewLag {
            why: "no-grammar".into(),
            files: vec!["go".into(), "rust".into()],
            more: 0,
        };
        assert!(view_of(None, vec![packs]).line().ends_with(
            "; lags: these packs' grammars are not built, their files read as text: go, rust"
        ));
        let closed = QueryViewLag {
            why: "unreadable".into(),
            files: vec!["a.rs".into()],
            more: 0,
        };
        assert!(view_of(None, vec![closed]).line().ends_with(
            "; lags: these files cannot be read now, what the index has of them can be old: a.rs"
        ));
    }

    /// A reason that this build does not know (a newer hub's) is still a lag with its files, and never an exact answer.
    #[test]
    fn a_reason_that_is_not_known_is_still_a_lag() {
        let lag: QueryViewLag = serde_json::from_value(
            serde_json::json!({"why": "a-later-reason", "files": ["a.rs"], "more": 2}),
        )
        .expect("the reason is a word of the wire, not a closed list");
        let line = view_of(None, vec![lag]).line();
        assert!(
            line.ends_with("; lags: a-later-reason: a.rs (+2 more)"),
            "{line}"
        );
    }
}

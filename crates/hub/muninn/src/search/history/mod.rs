//! History: the commits of a project, searched (Hrafn redesign §11B, Task 27).
//!
//! - **Read** ([`read`]): the refs (local branches and tags), the commits a ref move added (`rev-list NEW --not
//!   INDEXED_TIPS`), and each commit's message, files (renames found) and hunks, through the trusted git. A merge keeps
//!   its file list and its conflict resolution only (`--cc`, MP-28).
//! - **§11's rules** ([`Filter`]): a file the built-in layer refuses or ignores (locks, vendored and minified files,
//!   images, dot paths, secrets' names) has its name listed and no hunks ([`Treat::Names`]), and so has a file with a
//!   secret inside under any name (`holds_secret`, the file index's content rule); one the repo's or the user's
//!   layer ignores, or any layer marks `no-embed`, gets keyword rows and no vectors ([`Treat::Keyword`]); the rest embed.
//!   A commit of more than [`WIDE_FILES`] files keeps its list and the hunks of the first [`WIDE_KEEP`] files (`cut`).
//! - **Keys** (MP-29): a message's vector is keyed by the sha256 of its text, a hunk row's by that of its text without
//!   its path, so a cherry-pick or the same change elsewhere reuses the vector. The keys are held in each cache like a
//!   repo store's (holder `history:<id>`), and a commit no indexed ref reaches any more drops after [`GRACE_SECS`]; its
//!   keys no other commit uses are reported to go.
//! - **Symbols** (27c): for each changed file, the definitions of its before and after text (the file chunker's), each
//!   `added`, `changed` (a hunk's added or removed line in it) or `removed`.
//! - **Asked** ([`query`]): commits ranked by RRF over keyword, vector and path, filtered by path (following renames),
//!   symbol, author and time; one commit's view; what changed since a commit; `git log -L` capped at [`EXACT_CAP`].

pub mod graph;
mod query;
mod read;
mod store;
mod symbols;

use crate::clock;
use hrafn::rules::{Allow, Layer, RuleSet, Rules, Verdict};
use hrafn::state::SkipReason;
use hrafn::work::{After, Count, Found, Needs};
use hrafn::{KeyKind, StoreError, VectorCache};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use urdr::graph::search::BoxFuture;
use urdr::{Handle, Mode, Store, StoreSpec};

/// A commit touching more than this many files keeps its list, and only the first [`WIDE_KEEP`] files' hunks.
pub const WIDE_FILES: usize = 200;
pub const WIDE_KEEP: usize = 50;
/// How long a commit no indexed ref reaches stays (MP-29), in seconds.
pub const GRACE_SECS: i64 = 14 * 24 * 3600;
/// The most commits `git log -L` gives.
pub const EXACT_CAP: usize = 50;
/// Commits one git read takes.
const READ_BATCH: usize = 100;

/// How a file's hunks are kept (§11's rules).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Treat {
    /// Its name is listed; no hunks.
    Names,
    /// Keyword rows, no vectors.
    Keyword,
    /// Keyword rows and vectors.
    Embed,
}

impl Treat {
    pub fn as_str(self) -> &'static str {
        match self {
            Treat::Names => "names",
            Treat::Keyword => "keyword",
            Treat::Embed => "embed",
        }
    }

    fn code(self) -> i64 {
        match self {
            Treat::Names => 0,
            Treat::Keyword => 1,
            Treat::Embed => 2,
        }
    }

    fn of_code(c: i64) -> Treat {
        match c {
            0 => Treat::Names,
            1 => Treat::Keyword,
            _ => Treat::Embed,
        }
    }
}

/// §11's rules for the files of a commit: the built-in layer, the repo's `.drgnx/search.toml` as the checkout has it
/// now, the user's layer, the nested repositories and the deny-list.
#[derive(Clone)]
pub struct Filter {
    rules: Arc<Rules>,
    allow: Arc<Allow<'static>>,
}

impl Filter {
    /// The rules of the checkout REPO with the user's layer USER; ALLOW is the deny-list's say on a path.
    pub fn read(
        b: &saman::Blocking,
        repo: &Path,
        user: &RuleSet,
        allow: Arc<Allow<'static>>,
    ) -> std::io::Result<Filter> {
        use hrafn::Git;
        let repo_layer = hrafn::files::read_repo(b, repo)?;
        // a git that cannot list the nested repositories is an error of the read: their rules are not dropped quietly
        let nested = hrafn::GitCli.nested(b, repo)?;
        Ok(Filter {
            rules: Arc::new(Rules::new(
                &hrafn::rules::builtin_rules(),
                &repo_layer,
                user,
                &nested,
            )),
            allow,
        })
    }

    /// Whether the index may keep PATH as it has it: it goes to the models, or only its name and its text are listed. No for
    /// a file that is out, and for one that has no vectors (its row comes back with the next pass).
    pub fn keeps_row(&self, b: &saman::Blocking, path: &str) -> bool {
        use hrafn::rules::Admit;
        match self.rules.admit(b, path, &*self.allow) {
            Admit::Out => false,
            Admit::Unparsed => true,
            Admit::Parse { embed } => embed,
        }
    }

    /// How PATH's hunks are kept.
    pub fn treat(&self, b: &saman::Blocking, path: &str) -> Treat {
        let d = self.rules.decide(b, path, &*self.allow);
        match (d.verdict, d.layer) {
            (Verdict::Ignored, Layer::Builtin) => Treat::Names,
            (Verdict::Ignored, _) | (Verdict::NoEmbed, _) => Treat::Keyword,
            (Verdict::Index, _) => Treat::Embed,
        }
    }
}

/// What a [`History::sync`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SyncReport {
    /// Commits the refs gained since the last complete read (what `rev-list NEW --not OLD` listed).
    pub listed: usize,
    /// Commits read.
    pub read: usize,
    /// Commits dropped (gone longer than the grace).
    pub dropped: usize,
    /// The read stopped at its limit: more commits wait.
    pub more: bool,
    /// Keys no commit uses any more.
    pub removed_keys: Vec<(KeyKind, [u8; 32])>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub commits: u64,
    pub hunks: u64,
    /// Distinct vector keys.
    pub keys: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HunkHit {
    pub path: String,
    pub line_start: u32,
    pub line_end: u32,
    pub text: String,
}

/// One commit of an answer.
#[derive(Clone, Debug, PartialEq)]
pub struct CommitHit {
    pub sha: String,
    pub subject: String,
    /// Author time, seconds.
    pub time: i64,
    pub author: String,
    pub score: f64,
    /// The routes that found it: `keyword`, `vector`, `path`, `symbol`.
    pub routes: Vec<&'static str>,
    /// The hunk that matched best.
    pub hunk: Option<HunkHit>,
    /// A symbol's life: `added`, `changed` or `removed`.
    pub change: Option<String>,
    /// The file it touched, for a `path` or `symbol` question.
    pub path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileView {
    pub path: String,
    pub old_path: Option<String>,
    /// `A`, `M`, `D` or `R`.
    pub status: String,
    pub treat: Treat,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CommitView {
    pub sha: String,
    pub subject: String,
    pub body: String,
    pub author: String,
    pub time: i64,
    pub merge: bool,
    /// A wide commit: its hunks are of its first [`WIDE_KEEP`] files only.
    pub cut: bool,
    pub files: Vec<FileView>,
    pub hunks: Vec<HunkHit>,
}

/// A `commits` question; every field narrows it.
#[derive(Clone, Debug, Default)]
pub struct CommitsQuery {
    pub query: Option<String>,
    /// The commits that touched this file, through its renames.
    pub path: Option<String>,
    /// The life of a definition of this name.
    pub symbol: Option<String>,
    /// Part of the author's name, any case.
    pub author: Option<String>,
    /// Author time, seconds, inclusive.
    pub since: Option<i64>,
    pub until: Option<i64>,
    /// Only these shas.
    pub only: Option<HashSet<String>>,
    pub k: usize,
}

/// What [`History::changed_since`] asks about.
#[derive(Clone, Copy, Debug)]
pub enum Target<'a> {
    Path(&'a str),
    Symbol(&'a str),
}

/// What one round of the history's fill did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Backfill {
    /// Vectors written (from a source or found in the cache).
    pub embedded: usize,
    /// A window ended, also one that a source refused whole: the next round goes on with older messages.
    pub filled: bool,
    /// Keys are left and no source took them: why.
    pub waiting: Option<String>,
    /// Only the battery or the load rule kept a local source from them.
    pub held: bool,
    /// A cache's disk was saturated, and its chain was not asked ([`super::sources::Slot::saturated`]).
    pub slow: bool,
    /// The deny-list moved under a chain with work ([`super::sources::FillOutcome::ListMoved`]): the round ended there.
    pub list_moved: bool,
}

/// What a project's history index says of itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HistoryStatus {
    /// Whether messages get vectors (`search.history-vectors`).
    pub on: bool,
    pub commits: u64,
    /// Vectors the history wants: one for each distinct message with a text, for each model.
    pub needed: u64,
    /// Vectors still to make.
    pub missing: u64,
    /// Messages a source refused.
    pub refused: u64,
    /// Why they wait, in the words of the file index's state.
    pub waiting: Option<String>,
}

/// A message's embed text: the subject, then the body after a blank line; a message over the chunk budget is embedded
/// as its first piece of the one splitter ([`hrafn::chunk::split_text`]: its key is that piece's), while the store and
/// keyword search keep the whole message. A message under the budget is its own one piece, so its key is unchanged.
pub(crate) fn message_text(subject: &str, body: &str) -> String {
    let whole = if body.trim().is_empty() {
        subject.to_string()
    } else {
        format!("{subject}\n\n{}", body.trim())
    };
    match hrafn::chunk::split_text(&whole).first() {
        Some(first) if first.len() < whole.len() => first.to_string(),
        _ => whole,
    }
}

fn db(e: urdr::Error) -> villa::Error {
    villa::Error::io(format!("history: {e}"))
}

fn joined<T>(r: Result<villa::Result<T>, impl std::fmt::Display>) -> villa::Result<T> {
    r.map_err(|e| villa::Error::internal(format!("history: a blocking task ended: {e}")))?
}

/// One project's history index.
pub struct History {
    repo: PathBuf,
    holder: String,
    handle: Handle,
    /// The hub's parser set holder: each sync reads a commit's definitions with the set in use then.
    parsers: Arc<hrafn::chunk::Parsers>,
    /// The index's thread; taken by [`History::close`].
    store: std::sync::Mutex<Option<Store>>,
}

impl History {
    /// The history in DB (made, 0600, when there is none) of the repository whose checkout is REPO, reading the
    /// definitions of its commits with the set PARSERS holds.
    pub fn open(
        b: &saman::Blocking,
        db_path: &Path,
        repo: &Path,
        parsers: Arc<hrafn::chunk::Parsers>,
    ) -> villa::Result<History> {
        History::open_in(b, db_path, repo, parsers, &urdr::disk::Disks::default())
    }

    /// [`History::open`] on DISKS: the history's disk is the one pressure that tier 2 and the merges wait on, shared with
    /// the code store and the vector caches of the same disk.
    pub fn open_in(
        b: &saman::Blocking,
        db_path: &Path,
        repo: &Path,
        parsers: Arc<hrafn::chunk::Parsers>,
        disks: &urdr::disk::Disks,
    ) -> villa::Result<History> {
        use std::os::unix::fs::DirBuilderExt;
        if let Some(dir) = db_path.parent() {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .map_err(|e| villa::Error::io(format!("history: {}: {e}", dir.display())))?;
        }
        // one reader of its own: it opens a URI, so a read can attach a vector cache read-only
        let (store, handle) = Store::spawn_readers(
            b,
            StoreSpec {
                path: db_path.to_path_buf(),
                mode: Mode::ReadWrite { file_mode: 0o600 },
                must_exist: false,
                schema: Some(&store::SCHEMA_CHAIN),
            },
            disks,
            1,
        )
        .map_err(db)?;
        let stem = db_path
            .file_stem()
            .map_or_else(String::new, |s| s.to_string_lossy().into_owned());
        Ok(History {
            repo: repo.to_path_buf(),
            holder: holder_id(&stem),
            handle,
            parsers,
            store: std::sync::Mutex::new(Some(store)),
        })
    }

    /// A receiver of the history's disk pressure (the one state of every store on that disk), for the waits of tier 2.
    pub fn pressure_watch(&self) -> urdr::pressure::Watch {
        self.handle.pressure_watch()
    }

    /// The history's disk and the store that holds it ([`urdr::Handle::disk_view`]).
    pub fn disk_view(&self) -> Option<urdr::disk::DiskView> {
        self.handle.disk_view()
    }

    /// The index's thread ends (what is queued to it is written first) and is joined, on the blocking pool; the file is
    /// free when this returns (the hub's stop, and a project's end). A second call finds nothing to do.
    pub async fn close(&self) {
        let taken = saman::lock(&self.store).take();
        if let Some(store) = taken {
            annall::done(
                crate::clock::blocking(move |_b| store.shutdown()).await,
                "history",
            );
        }
    }

    /// The name it holds keys under in a vector cache.
    pub fn holder_id(&self) -> &str {
        &self.holder
    }

    async fn read<R: Send + 'static>(
        &self,
        f: impl FnOnce(&urdr::Connection) -> urdr::sql::Result<R> + Send + 'static,
    ) -> villa::Result<R> {
        self.handle.read(move |c| Ok(f(c)?)).await.map_err(db)
    }

    async fn write<R: Send + 'static>(
        &self,
        f: impl FnOnce(&urdr::Connection) -> urdr::sql::Result<R> + Send + 'static,
    ) -> villa::Result<R> {
        self.handle.write(move |c| Ok(f(c)?)).await.map_err(db)
    }

    /// Reads the commits the refs gained since the last complete read (at most LIMIT of them, newest first), marks the
    /// commits no ref reaches any more as gone from NOW (seconds), and drops those gone longer than [`GRACE_SECS`].
    pub async fn sync(
        &self,
        filter: &Filter,
        now: i64,
        limit: Option<usize>,
    ) -> villa::Result<SyncReport> {
        let repo = self.repo.clone();
        let refs = joined(clock::blocking(move |b| read::refs(b, &repo)).await)?;
        let tips: BTreeMap<String, String> = refs.into_iter().collect();
        let old = self.read(store::tips).await?;
        let shas = |m: &BTreeMap<String, String>| -> Vec<String> {
            let set: std::collections::BTreeSet<&String> = m.values().collect();
            set.into_iter().cloned().collect()
        };
        let (new, was) = (shas(&tips), shas(&old));
        let repo = self.repo.clone();
        let listed = {
            let (n, o) = (new.clone(), was.clone());
            joined(clock::blocking(move |b| read::rev_list(b, &repo, &n, &o)).await)?
        };
        let probe = listed.clone();
        let known = self.read(move |c| store::known(c, &probe)).await?;
        let (listed, mut todo): (usize, Vec<String>) = (
            listed.len(),
            listed.into_iter().filter(|s| !known.contains(s)).collect(),
        );
        let more = limit.is_some_and(|l| todo.len() > l);
        if let Some(l) = limit {
            todo.truncate(l);
        }
        let mut report = SyncReport {
            listed,
            more,
            ..SyncReport::default()
        };
        for batch in todo.chunks(READ_BATCH) {
            let (repo, batch, f) = (self.repo.clone(), batch.to_vec(), filter.clone());
            let set = self.parsers.current();
            let rows = joined(clock::blocking(move |b| rows_of(b, &set, &repo, &batch, &f)).await)?;
            report.read += rows.len();
            self.write(move |c| store::insert(c, &rows)).await?;
        }
        if !more && tips != old {
            let repo = self.repo.clone();
            let reach = joined(clock::blocking(move |b| read::reachable(b, &repo, &new)).await)?;
            let t = tips.clone();
            self.write(move |c| {
                store::mark_gone(c, &reach, now)?;
                store::set_tips(c, &t)
            })
            .await?;
        }
        let (dropped, removed) = self
            .write(move |c| store::drop_gone(c, now - GRACE_SECS))
            .await?;
        report.dropped = dropped;
        report.removed_keys = removed.into_iter().map(|k| (store::KIND, k)).collect();
        Ok(report)
    }

    /// How many commits the history has.
    pub async fn commit_count(&self) -> villa::Result<u64> {
        let n = self
            .read(|c| c.query_row("select count(*) from commits", [], |r| r.get::<_, i64>(0)))
            .await?;
        Ok(u64::try_from(n).unwrap_or(0))
    }

    pub async fn counts(&self) -> villa::Result<Counts> {
        let (commits, hunks, keys) = self.read(store::counts).await?;
        Ok(Counts {
            commits,
            hunks,
            keys,
        })
    }

    /// Whether the history has commit SHA (a full sha).
    pub async fn has_commit(&self, sha: &str) -> villa::Result<bool> {
        let s = vec![sha.to_string()];
        Ok(!self.read(move |c| store::known(c, &s)).await?.is_empty())
    }

    /// How many different messages the commits have: the vectors the history wants from each model.
    pub async fn messages(&self) -> villa::Result<u64> {
        let n = self
            .read(|c| {
                c.query_row(
                    concat!(
                        "select count(distinct msg_key) from commits where ",
                        store::has_text!()
                    ),
                    [],
                    |r| r.get::<_, i64>(0),
                )
            })
            .await?;
        Ok(u64::try_from(n).unwrap_or(0))
    }

    /// F on a reader's connection with CACHE's file attached as `vc`.
    async fn with_vectors<R: Send + 'static>(
        &self,
        cache: &VectorCache,
        f: impl FnOnce(&urdr::Connection) -> urdr::Result<R> + Send + 'static,
    ) -> Result<R, StoreError> {
        let path = cache.path().to_path_buf();
        Ok(self
            .handle
            .read(move |c| {
                hrafn::attach_vc(c, &path)?;
                f(c)
            })
            .await?)
    }

    /// The history's live key set reported to CACHE (the diff against what it last held there), the checkout its root.
    /// Sent even with no change: a report makes the holder live and refreshed again (one released while its checkout
    /// was away holds its keys again).
    pub async fn hold(&self, cache: &VectorCache, now_ms: i64) -> villa::Result<()> {
        let live = self.read(store::all_keys).await?;
        let io = |e: hrafn::StoreError| villa::Error::io(format!("history: {e}"));
        let held = cache.held(&self.holder, store::KIND).await.map_err(io)?;
        let added: Vec<[u8; 32]> = live.difference(&held).copied().collect();
        let removed: Vec<[u8; 32]> = held.difference(&live).copied().collect();
        cache
            .hold(
                &self.holder,
                &self.repo,
                store::KIND,
                &added,
                &removed,
                now_ms,
            )
            .await
            .map_err(io)
    }

    /// The paths it keeps hunks or definitions of.
    pub(crate) async fn kept_paths(&self) -> villa::Result<Vec<String>> {
        self.read(store::kept_paths).await
    }

    /// Of PATHS only the names stay (the deny-list names them now): their hunks and definitions go, in one transaction.
    /// Their vectors go with [`History::forget`].
    pub(crate) async fn names_only(&self, paths: Vec<String>) -> villa::Result<()> {
        self.write(move |c| store::names_only(c, &paths)).await
    }

    /// The hunks of PATHS stay for the search by word only (the settings keep these files from the models now). Their vectors
    /// go with [`History::forget`].
    pub(crate) async fn words_only(&self, paths: Vec<String>) -> villa::Result<()> {
        self.write(move |c| store::words_only(c, &paths)).await
    }

    /// Everything goes (the search is off): the next [`History::sync`] reads the refs from the start. The vectors go with
    /// [`History::forget`].
    pub(crate) async fn clear(&self) -> villa::Result<()> {
        self.write(store::clear).await
    }

    /// The keys CACHE has the history as a holder of and that nothing of it has any more, forgotten with their vectors
    /// ([`VectorCache::forget`]). How many vectors went.
    pub(crate) async fn forget(&self, cache: &VectorCache) -> villa::Result<u32> {
        let live = self.read(store::all_keys).await?;
        let io = |e: hrafn::StoreError| villa::Error::io(format!("history: {e}"));
        let held = cache.held(&self.holder, store::KIND).await.map_err(io)?;
        let gone: Vec<[u8; 32]> = held.difference(&live).copied().collect();
        cache
            .forget(&self.holder, store::KIND, &gone)
            .await
            .map_err(io)
    }

    /// The commits the question asks for, best first (newest first with no `query`; a symbol's life oldest first).
    /// QVEC: the query's vector and the cache of its fingerprint, for the vector route.
    pub async fn commits(
        &self,
        q: &CommitsQuery,
        qvec: Option<(&VectorCache, &[f32])>,
    ) -> villa::Result<Vec<CommitHit>> {
        query::commits(self, q, qvec).await
    }

    /// One commit: its message, files and hunks (only those that hold a word of QUERY when one is given and any does).
    /// None: the history has no commit SHA names (a full sha, or a prefix of four or more that names one commit).
    pub async fn commit(
        &self,
        sha: &str,
        query: Option<&str>,
    ) -> villa::Result<Option<CommitView>> {
        query::commit(self, sha, query).await
    }

    /// The commits after SINCE (a sha the history has: its descendants, by the parents, not by date) that touched the
    /// target, newest first.
    pub async fn changed_since(&self, t: Target<'_>, since: &str) -> villa::Result<Vec<String>> {
        query::changed_since(self, t, since).await
    }

    /// `git log -L :NAME:FILE` through the trusted git: the commits that changed NAME, newest first, at most
    /// [`EXACT_CAP`].
    pub async fn exact_symbol(&self, name: &str, file: &str) -> villa::Result<Vec<String>> {
        let (repo, name, file) = (self.repo.clone(), name.to_string(), file.to_string());
        joined(clock::blocking(move |b| read::line_log(b, &repo, &name, &file, EXACT_CAP)).await)
    }

    /// The commits the branch or tag NAME reaches (none for a name the repository lacks, or one that reads as an
    /// option).
    pub async fn reachable_from(&self, name: &str) -> villa::Result<HashSet<String>> {
        if name.is_empty() || name.starts_with('-') || name.contains(char::is_whitespace) {
            return Ok(HashSet::new());
        }
        let (repo, name) = (self.repo.clone(), vec![name.to_string()]);
        joined(clock::blocking(move |b| read::reachable(b, &repo, &name)).await)
    }

    /// The newest file a definition NAME was in (from its life), for `git log -L`.
    pub async fn symbol_file(&self, name: &str) -> villa::Result<Option<String>> {
        let n = name.to_string();
        Ok(self
            .read(move |c| store::symbol_life(c, &n))
            .await?
            .into_iter()
            .rev()
            .find(|(_, _, _, ch)| ch != "removed")
            .map(|(_, _, p, _)| p))
    }

    /// A commit's keys: its message's and its hunk rows'.
    pub async fn commit_keys(&self, sha: &str) -> villa::Result<Vec<[u8; 32]>> {
        let s = sha.to_string();
        self.read(move |c| store::commit_keys(c, &s)).await
    }

    /// Every commit's `(sha, key)` pairs, for a pack (`--history`).
    pub async fn pack_rows(&self) -> villa::Result<Vec<(String, KeyKind, [u8; 32])>> {
        let shas: Vec<String> = self
            .read(store::all_commits)
            .await?
            .into_iter()
            .map(|(s, _, _)| s)
            .collect();
        let mut out = Vec::new();
        for s in shas {
            for k in self.commit_keys(&s).await? {
                out.push((s.clone(), store::KIND, k));
            }
        }
        Ok(out)
    }
}

/// The holder name of the history in `<…>/STEM.db`.
pub fn holder_id(stem: &str) -> String {
    format!("history:{stem}")
}

/// `<state>/history/<id>.db`.
pub fn history_path(state: &Path, id: &str) -> PathBuf {
    state.join("history").join(format!("{id}.db"))
}

impl Needs for History {
    fn window<'a>(
        &'a self,
        cache: &'a VectorCache,
        after: &'a After,
        limit: u32,
    ) -> BoxFuture<'a, Result<Found, StoreError>> {
        Box::pin(async move {
            // the newest first: after nothing is after the greatest time there is
            let (time, sha) = match after {
                After::Commit { time, sha } => (*time, sha.clone()),
                _ => (i64::MAX, String::new()),
            };
            let (rows, last) = self
                .with_vectors(cache, move |c| {
                    Ok(store::window(c, time, &sha, limit as usize)?)
                })
                .await?;
            Ok(Found {
                items: rows
                    .into_iter()
                    .map(|(k, text)| (store::KIND, k, text))
                    .collect(),
                next: last.map(|(time, sha)| After::Commit { time, sha }),
                steps: 0,
            })
        })
    }

    fn count<'a>(&'a self, cache: &'a VectorCache) -> BoxFuture<'a, Result<Count, StoreError>> {
        Box::pin(self.with_vectors(cache, |c| {
            hrafn::work::count_keys(
                c,
                concat!(
                    "select distinct msg_key as key from commits where ",
                    store::has_text!()
                ),
                "vc.chunk_vec",
                store::KIND,
            )
        }))
    }

    fn refuse<'a>(
        &'a self,
        fp: &'a str,
        refused: &'a [(KeyKind, [u8; 32], SkipReason)],
        now: i64,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            let (fp, refused) = (fp.to_owned(), refused.to_vec());
            Ok(self
                .handle
                .write(move |c| {
                    for (kind, key, reason) in &refused {
                        hrafn::skip_key_row(c, &fp, *kind, key, *reason, now)?;
                    }
                    Ok(())
                })
                .await?)
        })
    }

    fn revive<'a>(&'a self, fp: &'a str, now: i64) -> BoxFuture<'a, Result<u32, StoreError>> {
        Box::pin(async move {
            let fp = fp.to_owned();
            Ok(self
                .handle
                .write(move |c| hrafn::revive_key_rows(c, &fp, now))
                .await?)
        })
    }

    fn version(&self) -> urdr::Version {
        self.handle.version()
    }
}

/// Whether the file F of commit C holds a secret ([`hrafn::files::secret_content`], the rule the file index applies):
/// in the text of its hunks (the diff's prefix dropped, so a removed line counts as the added one does), in its text at
/// the commit, or in its text at the first parent (the commit that removes a secret shows it only there). One rule for
/// the files and the history; the hunks alone would miss a secret that the diff shows in part, and the texts alone a
/// file too big to read ([`read::show`] gives none).
fn holds_secret(b: &saman::Blocking, repo: &Path, c: &read::RawCommit, f: &read::RawFile) -> bool {
    let diff: String = f
        .hunks
        .iter()
        .flat_map(|h| &h.lines)
        .map(|l| format!("{}\n", l.get(1..).unwrap_or_default()))
        .collect();
    if hrafn::files::secret_content(diff.as_bytes()) {
        return true;
    }
    let before_path = f.old_path.as_deref().unwrap_or(&f.path);
    let after = (f.status != "D")
        .then(|| read::show(b, repo, &c.sha, &f.path))
        .flatten();
    let before = c
        .parents
        .first()
        .filter(|_| f.status != "A")
        .and_then(|p| read::show(b, repo, p, before_path));
    [after, before]
        .iter()
        .flatten()
        .any(|t| hrafn::files::secret_content(t.as_bytes()))
}

/// The rows of the commits SHAS of REPO (blocking: runs git).
fn rows_of(
    b: &saman::Blocking,
    set: &hrafn::chunk::ParserSet,
    repo: &Path,
    shas: &[String],
    filter: &Filter,
) -> villa::Result<Vec<store::CommitRows>> {
    let raws = read::commits(b, repo, shas)?;
    let mut out = Vec::with_capacity(raws.len());
    for c in raws {
        // a file that was renamed keeps the word on its old name: its hunks hold the old file's lines
        let mut treats: Vec<Treat> = (c.files.iter())
            .map(|f| match &f.old_path {
                Some(old) if filter.treat(b, old) == Treat::Names => Treat::Names,
                _ => filter.treat(b, &f.path),
            })
            .collect();
        let cut = c.files.len() > WIDE_FILES;
        let keep = if cut { WIDE_KEEP } else { c.files.len() };
        // the files index's content rule, for the files whose hunks are read: a secret inside, under any name, keeps
        // the file's name and no hunk
        for (i, f) in c.files.iter().enumerate().take(keep) {
            if treats[i] != Treat::Names
                && !f.binary
                && !f.hunks.is_empty()
                && holds_secret(b, repo, &c, f)
            {
                treats[i] = Treat::Names;
            }
        }
        let mut hunks = Vec::new();
        let mut syms = Vec::new();
        for (i, f) in c.files.iter().enumerate().take(keep) {
            let treat = treats[i];
            if treat == Treat::Names || f.binary {
                continue;
            }
            for h in &f.hunks {
                for piece in h.lines.chunks(read::HUNK_LINES) {
                    let rows: String = piece.iter().map(|l| format!("{l}\n")).collect();
                    // every row's text goes through the chunker's one splitter: a long line (a minified file, a data
                    // blob) is cut under the budget, so no hunk row is over the model's tokens
                    for text in hrafn::chunk::split_text(&rows) {
                        if text.trim().is_empty() {
                            continue;
                        }
                        let key = (treat == Treat::Embed).then(|| hrafn::chunk_key(text));
                        hunks.push((
                            f.path.clone(),
                            h.line_start,
                            h.line_end,
                            text.to_string(),
                            key,
                        ));
                    }
                }
            }
            if c.parents.len() <= 1 {
                syms.extend(symbols::of_file(b, set, repo, &c, f));
            }
        }
        out.push(store::CommitRows {
            msg_key: hrafn::chunk_key(&message_text(&c.subject, &c.body)),
            files: c
                .files
                .iter()
                .zip(&treats)
                .map(|(f, t)| {
                    (
                        f.path.clone(),
                        f.old_path.clone(),
                        f.status.clone(),
                        t.code(),
                    )
                })
                .collect(),
            merge: c.parents.len() > 1,
            cut,
            hunks,
            syms,
            sha: c.sha,
            parents: c.parents,
            time: c.time,
            author: c.author,
            subject: c.subject,
            body: c.body,
        });
    }
    Ok(out)
}

//! The index: tier 1 (chunks, FTS rows and symbols, rebuilt for the files whose blob changed) and the store side of
//! tier 2 (which content keys a fingerprint's cache still lacks, and the store's live key set, reported to the cache).
//!
//! Vectors are keyed by content ([`crate::chunk_key`]) and live in the machine-wide cache ([`VectorCache`], one file per
//! fingerprint), so a file that comes back to an earlier content, or another repo with the same text, finds its vector
//! there; the store keeps keys only. A path has a vector too ([`crate::path_key`], the cache's `path_vec`): tier 1
//! keeps the base's `path_key` rows with its file rows, so a move embeds the new path's key and no chunk. After a
//! refresh the hub reports the store's live key set to each cache ([`hold`]), which keeps it from the collection.

use crate::cache::VectorCache;
use crate::chunk::{
    BUDGET, CHUNKER_VERSION, PARSE_VERSION, ParserSet, chunk_file_why, embed_text_and_key,
};
use crate::files::Listed;
use crate::memo;
use crate::snapshot::{Applied, Change, Content, content_ids};
use crate::state::{Cause, Pass};
use crate::store::{ChunkIn, CodeStore, FileRow, KeyKind, RefIn, StoreError, SymbolIn, path_text};
use crate::tree::View;
use crate::unread::{Found, Unread};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::UNIX_EPOCH;

/// How tier 1 reads a listed file's bytes (the hub's reads go through `eitri`). It runs on a blocking thread of saman's
/// `FS` class and gets that thread's token: a batch's files are read in one hop ([`read_all`]).
pub type ReadFile = Arc<dyn Fn(&saman::Blocking, &str) -> io::Result<Vec<u8>> + Send + Sync>;

/// F as a [`ReadFile`] (the closure's types inferred from the bound).
pub fn read_with(
    f: impl Fn(&saman::Blocking, &str) -> io::Result<Vec<u8>> + Send + Sync + 'static,
) -> ReadFile {
    Arc::new(f)
}

/// PATHS read with READ in one hop on saman's `FS` class, in their order.
async fn read_all(
    read: &ReadFile,
    paths: Vec<String>,
) -> Result<Vec<io::Result<Vec<u8>>>, StoreError> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let read = Arc::clone(read);
    Ok(saman::blocking::FS
        .run("hrafn-tier1-read", move |b| {
            paths.iter().map(|p| read(b, p)).collect()
        })
        .await?)
}

/// Files rebuilt in one transaction.
const FILE_BATCH: usize = 64;
/// ... and the bytes of the files one transaction holds, at most (a single larger file is a batch of its own), so a
/// batch stays inside the transition budget.
pub const BATCH_BYTES: usize = 1 << 20;

pub(crate) const META_CHUNKER: &str = "chunker_version";
/// The parse whose symbols (and later references) the stored rows hold ([`PARSE_VERSION`]).
pub(crate) const META_PARSE: &str = "parse_version";
/// The language stamp the stored rows were parsed under ([`crate::chunk::ParserSet::stamp`]): a pack changed or a grammar
/// was built since.
pub(crate) const META_LANGS: &str = "lang_stamp";
/// The [`refused`] files, as JSON.
pub(crate) const META_REFUSED: &str = "refused";
/// The commit the index was last built from (the pass that named one wrote it).
pub const META_BUILT_FROM: &str = "built_from";

/// What one tier-1 pass did. `keys_missing` counts, over the models given, the content keys each still lacks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Refresh {
    pub files_changed: u32,
    pub chunks_written: u32,
    pub keys_missing: u32,
    /// The transactions the pass's files were written in (each bounded in files and in bytes).
    pub batches: u32,
}

/// How far behind the index is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lag {
    pub model: Option<String>,
    /// The chunks that are embedded at all (the live set a model's coverage is judged against).
    pub chunks_total: u32,
    pub chunks_behind: u32,
    pub files_behind: u32,
    pub dirty_files: u32,
    pub built_from: String,
    /// The worktree view's differing files (its rows, tombstones too); none in the base view.
    pub differing_files: Option<u32>,
}

/// Whether each indexed file's chunks in the base were written with no vectors wanted.
fn known_flags(c: &Connection) -> urdr::Result<HashMap<String, bool>> {
    let mut q = c.prepare("select path, generated from file where tree = 0")?;
    let rows = q
        .query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)))?
        .collect::<Result<HashMap<String, bool>, _>>()?;
    Ok(rows)
}

/// Each indexed file's blob in the base.
pub(crate) fn known_blobs(c: &Connection) -> urdr::Result<HashMap<String, String>> {
    let mut q = c.prepare("select path, blob from file where tree = 0")?;
    let rows = q
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<HashMap<String, String>, _>>()?;
    Ok(rows)
}

/// [`known_blobs`] for the pass: a row whose parse is owed (a save wrote it) has no blob here, so the pass writes it again
/// with its chunks, symbols and references.
fn known_parsed(c: &Connection) -> urdr::Result<HashMap<String, String>> {
    let mut q = c.prepare(
        "select path, case when owed = 1 then '' else blob end from file where tree = 0",
    )?;
    let rows = q
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<HashMap<String, String>, _>>()?;
    Ok(rows)
}

pub(crate) fn now_secs() -> i64 {
    stund::wall()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// SQL that holds when the key KEY (an SQL expression) of KIND (`0` chunk, `1` path) is not skipped for the attached
/// cache's fingerprint (`vc.meta`): a skip in force is a `key_state` row whose `next_try` is none (never again) or still
/// ahead (`state::revive_keys` sets it to 0 when it comes). One lookup by the primary key.
macro_rules! not_skipped {
    ($key:literal, $kind:literal) => {
        concat!(
            " and not exists (select 1 from key_state ks where ks.fp = (select value from vc.meta where key = 'fingerprint')",
            " and ks.kind = ",
            $kind,
            " and ks.key = ",
            $key,
            " and coalesce(ks.next_try, 1) > 0)"
        )
    };
}
pub(crate) use not_skipped;

/// The distinct embeddable chunk keys the attached cache (`vc`) has no vector for, its skipped keys aside.
const MISSING_KEYS: &str = concat!(
    "select count(distinct c.key) from chunk c where c.embed = 1 and not exists
     (select 1 from vc.chunk_vec v where v.key = c.key)",
    not_skipped!("c.key", "0")
);

/// One file's rows, chunked off the store thread.
pub(crate) struct Built {
    /// Written over content the pair already has (its embed flag moved with a rule).
    pub(crate) force: bool,
    pub(crate) row: FileRow,
    pub(crate) chunks: Vec<ChunkIn>,
    pub(crate) symbols: Vec<SymbolIn>,
    pub(crate) refs: Vec<RefIn>,
    /// The n-gram index's grams of the bytes (a file listed unparsed is not indexed: its bytes are not read).
    pub(crate) grams: Option<crate::ngram::Grams>,
    /// Why the file's grammar could not cut it, so it reads as text.
    pub(crate) refused: Option<String>,
}

/// The most files the store names as ones that read as text.
const REFUSED_MOST: usize = 200;

/// The base files that read as text because their grammar could not cut them, each with why, in path order: what the
/// last passes found. It is what `search status` says.
pub fn refused(c: &rusqlite::Connection) -> urdr::Result<BTreeMap<String, String>> {
    Ok(urdr::meta(c, META_REFUSED)?
        .and_then(|v| serde_json::from_str(&v).ok())
        .unwrap_or_default())
}

/// A listed file's `file` row.
pub(crate) fn row_of(l: &Listed) -> FileRow {
    FileRow {
        path: l.path.clone(),
        blob: Some(l.blob.clone()),
        class: l.class.as_str().into(),
        lang: l.lang.as_str().into(),
        // no vectors wanted (generated, or a `no-embed` rule): one flag, so a rule's change rebuilds the file
        generated: l.generated || !l.embed,
        size: l.size,
        indexed_at: now_secs(),
        parsed: l.parsed,
    }
}

/// A file of a batch before it is cut.
enum Next<'a> {
    Reuse(FileRow),
    Cut(&'a Listed, Vec<u8>),
}

/// Every future of ALL at once on this task, their answers in the order they were given.
async fn all<F: std::future::Future>(all: Vec<F>) -> Vec<F::Output> {
    let mut left: Vec<_> = all.into_iter().map(|f| Some(Box::pin(f))).collect();
    let mut done: Vec<Option<F::Output>> = left.iter().map(|_| None).collect();
    std::future::poll_fn(|cx| {
        let mut waits = false;
        for (f, out) in left.iter_mut().zip(&mut done) {
            let Some(running) = f else { continue };
            match running.as_mut().poll(cx) {
                Poll::Ready(v) => {
                    *out = Some(v);
                    *f = None;
                }
                Poll::Pending => waits = true,
            }
        }
        if waits {
            Poll::Pending
        } else {
            Poll::Ready(())
        }
    })
    .await;
    done.into_iter().flatten().collect()
}

/// A file read for tier 1: its rows chunked, or its row alone when its content is stored already.
enum Pending {
    Built(Built),
    Reuse(FileRow),
}

/// L's rows from BYTES: its chunks, symbols and references, none for a file listed unparsed (its bytes are not looked
/// at).
pub(crate) fn build(b: &saman::Blocking, set: &ParserSet, l: &Listed, bytes: &[u8]) -> Built {
    build_with(b, set, l, bytes, BUDGET)
}

/// [`build`] with a chunk budget of BUDGET non-whitespace characters, then every chunk that is embedded fitted to the
/// model's tokens (`tokens.rs`): a file with a chunk over the limit is chunked again with half the budget, until each
/// fits (or the budget is [`MIN_BUDGET`] characters, which fits any limit). Each chunking runs on the `CPU` class (a
/// parse may ask a parser worker); an error is the class's.
pub(crate) async fn build_fitted(
    set: &std::sync::Arc<ParserSet>,
    l: &Listed,
    bytes: &[u8],
    counter: Option<&dyn crate::tokens::TokenCount>,
) -> Result<Built, StoreError> {
    let limit = counter.map_or(crate::tokens::DEFAULT_LIMIT, |c| c.limit());
    let mut budget = BUDGET;
    let (l, bytes) = (
        std::sync::Arc::new(l.clone()),
        std::sync::Arc::<[u8]>::from(bytes),
    );
    loop {
        let (set, l, bytes) = (set.clone(), l.clone(), bytes.clone());
        let b = saman::blocking::CPU
            .run("hrafn-chunk", move |t| {
                build_with(t, &set, &l, &bytes, budget)
            })
            .await?;
        if budget <= crate::tokens::MIN_BUDGET {
            return Ok(b);
        }
        let mut all = true;
        for c in b.chunks.iter().filter(|c| c.embed) {
            let fits = crate::tokens::fits(&c.embed_text, limit, counter).await;
            if !fits.map_err(|held| StoreError::Held(held.to_string()))? {
                all = false;
                break;
            }
        }
        if all {
            return Ok(b);
        }
        budget /= 2;
    }
}

/// A chunk of a text that no store holds, with the key its vector is stored under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unstored {
    pub line_start: u32,
    pub line_end: u32,
    pub symbol: Option<String>,
    pub class: &'static str,
    pub embed_text: String,
    pub key: [u8; 32],
}

/// The chunks of BYTES as the file PATH that would be embedded, cut and keyed as tier 1 cuts the file: a chunk that the
/// text did not change has the key of the stored one, so its vector is in the cache.
pub async fn unstored_chunks(
    set: &Arc<ParserSet>,
    path: &str,
    bytes: &[u8],
    counter: Option<&dyn crate::tokens::TokenCount>,
) -> Result<Vec<Unstored>, StoreError> {
    let (lang, class) = set.kinds().classify(path, bytes);
    let listed = Listed {
        path: path.to_owned(),
        blob: String::new(),
        class,
        lang,
        generated: false,
        embed: true,
        size: bytes.len() as u64,
        digest: None,
        parsed: true,
    };
    let built = build_fitted(set, &listed, bytes, counter).await?;
    Ok(built
        .chunks
        .into_iter()
        .filter(|c| c.embed)
        .map(|c| Unstored {
            line_start: c.line_start,
            line_end: c.line_end,
            symbol: c.symbol,
            class: class.as_str(),
            embed_text: c.embed_text,
            key: c.key,
        })
        .collect())
}

fn build_with(
    b: &saman::Blocking,
    set: &ParserSet,
    l: &Listed,
    bytes: &[u8],
    budget: usize,
) -> Built {
    let ((chunks, symbols, refs), refused) = if l.parsed {
        let text = String::from_utf8_lossy(bytes);
        chunk_file_why(
            b,
            set,
            &l.path,
            l.lang,
            l.generated || !l.embed,
            &text,
            budget,
        )
    } else {
        Default::default()
    };
    Built {
        refused,
        force: false,
        grams: l.parsed.then(|| crate::ngram::build_all(bytes)),
        row: row_of(l),
        refs: refs
            .into_iter()
            .map(|r| RefIn {
                name: r.name,
                n: r.n,
                lines: r.lines,
            })
            .collect(),
        chunks: chunks
            .into_iter()
            .map(|c| {
                // the stored text is the one the key is of, and what tier 2 sends
                let (_, key) = embed_text_and_key(&c);
                ChunkIn {
                    start: c.start,
                    end: c.end,
                    line_start: c.line_start,
                    line_end: c.line_end,
                    symbol: c.symbol,
                    key,
                    embed: c.embed,
                    embed_text: c.embed_text,
                    symbols: c.fts.symbols,
                    doc: c.fts.doc,
                    body: c.fts.body,
                }
            })
            .collect(),
        symbols: symbols
            .into_iter()
            .map(|s| SymbolIn {
                name: s.name,
                kind: s.kind,
                start: s.start,
                end: s.end,
                chunk: s.chunk as usize,
                definer: s.definer,
                doc1: s.doc1,
                line_start: s.line_start,
                line_end: s.line_end,
                sig: s.sig,
            })
            .collect(),
    }
}

/// A listed file's chunks and symbols as tier 1 writes them (what a worktree's overlay writes too).
pub fn built(
    b2: &saman::Blocking,
    set: &ParserSet,
    l: &Listed,
    bytes: &[u8],
) -> (Vec<ChunkIn>, Vec<SymbolIn>) {
    let b = build(b2, set, l, bytes);
    (b.chunks, b.symbols)
}

/// [`built`] with the file's references.
pub fn built_refs(
    b2: &saman::Blocking,
    set: &ParserSet,
    l: &Listed,
    bytes: &[u8],
) -> (Vec<ChunkIn>, Vec<SymbolIn>, Vec<RefIn>) {
    let b = build(b2, set, l, bytes);
    (b.chunks, b.symbols, b.refs)
}

/// Tier 1: rows rebuilt only for the files of `listed` whose blob changed (all of them after a chunker change), and
/// dropped for the files no longer listed; one transaction per batch of files. `read` gives a listed file's bytes
/// ([`ReadFile`]); a file that is not there any more is dropped, one that is there and cannot be read keeps its rows and is
/// named ([`crate::unread`]). `caches` are
/// those of the fingerprints tier 2 fills, for `keys_missing`. This is [`crate::state::apply`] with a pass of no
/// cause of its own (a startup's, now, with no commit), which the hub's passes name.
///
/// Every write is by content: a file's base row is replaced, its content is chunked only when no row (another path's,
/// a worktree's) has its parse key already (`FileRow::parse_key`: the blob, its language and its no-embed flag), so a
/// rename or a branch switch parses nothing, and the key the row named before is swept only when no row still names
/// it. A chunker change clears every worktree's rows first (they re-seed), so all content is written by the new one.
/// Each batch's transaction holds whole files: their rows, content and path keys.
///
/// The writes run with a page cache of [`TIER1_CACHE_KIB`]: a file's references go into the name index all over it, and
/// the default cache (2 MB) made that index most of tier 1's cost of references. The cache size is put back after,
/// and the pages let go, so an idle store holds no more than before.
pub async fn refresh(
    store: &CodeStore,
    listed: &[Listed],
    read: &ReadFile,
    caches: &[&VectorCache],
) -> Result<Refresh, StoreError> {
    let pass = Pass {
        cause: Cause::Startup,
        head: None,
        at: now_secs().saturating_mul(1000),
        mark: u64::MAX,
        served: crate::state::ticket(store).await?,
    };
    crate::state::apply(store, Ok(listed.to_vec()), read, caches, &pass).await
}

/// [`refresh`] as PASS, and the paths whose rows it wrote (a file read and chunked, or a stored pair reused; not a file
/// gone), in the listing's order. A rebuild (a new chunker, parse or grammar) names none: every file is written, and
/// that is the backlog's, not an edit's.
pub(crate) async fn pass(
    store: &CodeStore,
    found: &Found,
    read: &ReadFile,
    caches: &[&VectorCache],
    pass: &Pass,
) -> Result<(Refresh, Vec<String>), StoreError> {
    let before = store.pass_cache(TIER1_CACHE_KIB).await?;
    let set = store.parsers().current();
    // a fetched pack's worker is stopped once at the pass's end, not after each of its files
    let _at_work = set.at_work();
    let out = refresh_files(store, found, read, caches, pass).await;
    // the pass has ended, well or not: its parse workers end with it (the call does not wait for them)
    set.rest();
    store.pass_cache_end(before).await?;
    out
}

/// Whether the store's rows were parsed under another language stamp than this process's
/// ([`crate::chunk::ParserSet::stamp`] of the store's set now): a grammar was built or removed, or a pack changed,
/// since. Tier 1 then runs although no file changed. A store never built is not stale: its first pass runs anyway.
pub async fn langs_stale(store: &CodeStore) -> Result<bool, StoreError> {
    let stamp = store.parsers().current().stamp().to_owned();
    let langs = store.handle().read(|c| urdr::meta(c, META_LANGS)).await?;
    Ok(langs.is_some_and(|l| l != stamp))
}

/// The page cache tier 1 writes with, in KiB.
pub const TIER1_CACHE_KIB: u32 = 64 * 1024;

/// CHANGED in batches of whole files, each at most [`FILE_BATCH`] files and [`BATCH_BYTES`] bytes (a file over the bytes
/// is a batch of its own), so a transaction stays short.
fn batches_of<'a, 'b>(changed: &'b [&'a Listed]) -> Vec<&'b [&'a Listed]> {
    let mut out = Vec::new();
    let (mut from, mut bytes) = (0, 0usize);
    for (i, l) in changed.iter().enumerate() {
        let size = usize::try_from(l.size).unwrap_or(usize::MAX);
        if i > from && (i - from >= FILE_BATCH || bytes.saturating_add(size) > BATCH_BYTES) {
            out.push(&changed[from..i]);
            (from, bytes) = (i, 0);
        }
        bytes = bytes.saturating_add(size);
    }
    if from < changed.len() {
        out.push(&changed[from..]);
    }
    out
}

async fn refresh_files(
    store: &CodeStore,
    found: &Found,
    read: &ReadFile,
    caches: &[&VectorCache],
    pass: &Pass,
) -> Result<(Refresh, Vec<String>), StoreError> {
    let listed = found.files.as_slice();
    // the files that are there and cannot be read: those of the listing, and those whose read fails in this pass
    let mut unread = found.unread.clone();
    // the pass parses with one set, and stamps its rows with that set's stamp
    let set = store.parsers().current();
    let stamp = set.stamp().to_owned();
    // the pass is `Building` from its first transaction on: a kill from here on resumes it at the next open
    store
        .apply(vec![Change::BeginPass(pass.clone())])
        .await?
        .outcomes()?;
    let (known, flags, chunker, parse, langs, dirty, was_refused) = store
        .work()
        .read(move |c| {
            Ok((
                known_parsed(c)?,
                known_flags(c)?,
                urdr::meta(c, META_CHUNKER)?,
                urdr::meta(c, META_PARSE)?,
                urdr::meta(c, META_LANGS)?,
                crate::state::dirty_causes(c)?,
                refused(c)?,
            ))
        })
        .await?;
    // a file an edit changed is fresh after its pass: its dirty row's cause says, else the pass's
    let edited = |p: &str| dirty.get(p).copied().unwrap_or(pass.cause) == Cause::Edit;
    let stamp_of = |p: &str| edited(p).then_some(pass.at);
    // a new parse rebuilds like a new chunker; the chunks' keys stay, so the vectors do too
    let rebuild = chunker.as_deref() != Some(CHUNKER_VERSION.to_string().as_str())
        || parse.as_deref() != Some(PARSE_VERSION.to_string().as_str())
        || langs.as_deref() != Some(stamp.as_str());
    let mut names: HashSet<&str> = listed.iter().map(|l| l.path.as_str()).collect();
    // a file that cannot be read keeps its rows, but not over a rebuild: nothing can make them with the new chunker, and
    // the store must not hold rows of the old one
    if !rebuild {
        names.extend(found.unread.iter().map(|u| u.0.as_str()));
    }
    let mut gone: Vec<String> = known
        .keys()
        .filter(|p| !names.contains(p.as_str()))
        .cloned()
        .collect();
    // a file whose embed flag moved (a `no-embed` rule came or went) is written again, though its blob is the same
    let flipped = |l: &Listed| {
        flags
            .get(&l.path)
            .is_some_and(|g| *g != (l.generated || !l.embed))
    };
    // the files of this pass that their grammar could not cut
    let now_refused = Mutex::new(Vec::<(String, String)>::new());
    let counter = store.token_count();
    let built = async |l: &Listed, bytes: &[u8]| {
        let mut b = build_fitted(&set, l, bytes, counter.as_deref()).await?;
        b.force = flipped(l);
        if let Some(why) = &b.refused {
            saman::lock(&now_refused).push((l.path.clone(), why.clone()));
        }
        Ok::<_, StoreError>(b)
    };
    let changed: Vec<&Listed> = listed
        .iter()
        .filter(|l| rebuild || known.get(&l.path) != Some(&l.blob) || flipped(l))
        .collect();
    let mut out = Refresh::default();
    if rebuild {
        store.apply(vec![Change::ClearTrees]).await?.outcomes()?;
    }
    // a pair a worktree already stores is neither read nor chunked again (unless the chunker changed)
    let stored: HashSet<String> = if rebuild {
        HashSet::new()
    } else {
        let keys: Vec<(String, String)> = changed
            .iter()
            .filter(|l| !flipped(l))
            .filter_map(|l| Some((l.path.clone(), row_of(l).parse_key()?)))
            .collect();
        store
            .work()
            .read(move |c| {
                let mut out = HashSet::new();
                for (p, k) in keys {
                    if !content_ids(c, &k)?.is_empty() {
                        out.insert(p);
                    }
                }
                Ok(out)
            })
            .await?
    };
    // the files that are not cut now ([`StoreError::Held`]), each with why: the pass goes on with the others
    let mut held: Vec<(String, String)> = Vec::new();
    // the files whose bytes read now are not the ones their listing hashed: written since, so left for the next pass
    let mut moved: Vec<String> = Vec::new();
    // L's bytes, when the listing hashed these (none: written since it listed them)
    let take = |l: &Listed, bytes: Vec<u8>| -> Option<Vec<u8>> {
        let same = l
            .digest
            .is_none_or(|d| <[u8; 32]>::from(Sha256::digest(&bytes)) == d);
        same.then_some(bytes)
    };
    for batch in batches_of(&changed) {
        let mut pending = Vec::with_capacity(batch.len());
        let mut marks: Vec<(String, Cause)> = Vec::new();
        // the batch's files to read, in one hop: neither a reused pair nor a file listed unparsed
        let to_read: Vec<&Listed> = batch
            .iter()
            .copied()
            .filter(|l| !stored.contains(&l.path) && l.parsed)
            .collect();
        let mut bytes_of = read_all(read, to_read.iter().map(|l| l.path.clone()).collect())
            .await?
            .into_iter();
        // the batch in its own order: a row that is there, or a file to cut
        let mut next: Vec<Next> = Vec::with_capacity(batch.len());
        for l in batch {
            if stored.contains(&l.path) {
                next.push(Next::Reuse(row_of(l)));
                continue;
            }
            // a file listed unparsed is its row alone: nothing of it is read
            if !l.parsed {
                next.push(Next::Cut(l, Vec::new()));
                continue;
            }
            let got = bytes_of
                .next()
                .unwrap_or_else(|| Err(io::Error::other("a batch read gave fewer files")));
            match got.map(|b| take(l, b)) {
                Ok(Some(bytes)) => next.push(Next::Cut(l, bytes)),
                Ok(None) => {
                    let cause = dirty.get(&l.path).copied().unwrap_or(pass.cause);
                    marks.push((l.path.clone(), cause));
                }
                Err(e) => match Unread::of_io(&e) {
                    Some(why) => {
                        unread.push((l.path.clone(), why));
                        if rebuild {
                            gone.push(l.path.clone());
                        }
                    }
                    None if known.contains_key(&l.path) => gone.push(l.path.clone()),
                    None => {}
                },
            }
        }
        // as many files at once as the set has workers: the answers come back in the order of the files
        let mut next = next.into_iter().peekable();
        while next.peek().is_some() {
            let wave: Vec<_> = next
                .by_ref()
                .take(set.at_once())
                .map(|n| async {
                    match n {
                        Next::Reuse(row) => Ok(Pending::Reuse(row)),
                        Next::Cut(l, bytes) => built(l, &bytes)
                            .await
                            .map(Pending::Built)
                            .map_err(|e| (l.path.clone(), e)),
                    }
                })
                .collect();
            for made in all(wave).await {
                match made {
                    Ok(p) => pending.push(p),
                    Err((path, StoreError::Held(why))) => held.push((path, why)),
                    Err((_, e)) => return Err(e),
                }
            }
        }
        let stamps: HashMap<String, Option<i64>> = batch
            .iter()
            .map(|l| (l.path.clone(), stamp_of(&l.path)))
            .collect();
        // one batch of whole files; a reused pair swept since it was looked up refuses it: that file is read and
        // chunked after all, and the batch applied again
        loop {
            // a row a save wrote after this pass listed the tree is the save's
            let mut changes = vec![Change::Guard { mark: pass.mark }];
            changes.extend(base_changes(&pending, rebuild, &stamps));
            changes.extend(marks.iter().map(|(p, cause)| Change::Dirty {
                path: p.clone(),
                cause: *cause,
                at: pass.at,
            }));
            let missed = match store.apply(changes).await? {
                Applied::Published { .. } => {
                    out.batches += 1;
                    out.files_changed += pending.len() as u32;
                    out.chunks_written += pending
                        .iter()
                        .map(|p| match p {
                            Pending::Built(b) => b.chunks.len() as u32,
                            Pending::Reuse(_) => 0,
                        })
                        .sum::<u32>();
                    moved.extend(marks.iter().map(|m| m.0.clone()));
                    break;
                }
                Applied::NeedsContent(missed) => missed,
            };
            pending.retain(|p| match p {
                Pending::Reuse(row) => !missed.contains(&row.path),
                Pending::Built(_) => true,
            });
            let again: Vec<&Listed> = batch
                .iter()
                .copied()
                .filter(|l| missed.contains(&l.path))
                .collect();
            let read_again = read_all(read, again.iter().map(|l| l.path.clone()).collect()).await?;
            for (l, got) in again.into_iter().zip(read_again) {
                match got.map(|b| take(l, b)) {
                    Ok(Some(bytes)) => match built(l, &bytes).await {
                        Ok(b) => pending.push(Pending::Built(b)),
                        Err(StoreError::Held(why)) => held.push((l.path.clone(), why)),
                        Err(e) => return Err(e),
                    },
                    Ok(None) => {
                        let cause = dirty.get(&l.path).copied().unwrap_or(pass.cause);
                        marks.push((l.path.clone(), cause));
                    }
                    Err(e) => match Unread::of_io(&e) {
                        Some(why) => unread.push((l.path.clone(), why)),
                        None => gone.push(l.path.clone()),
                    },
                }
            }
        }
    }
    // a held file stays dirty, and the pass stays unended (`Building`): the next event runs it again
    let marks: Vec<Change> = held
        .iter()
        .map(|(p, _)| Change::Dirty {
            path: p.clone(),
            cause: dirty.get(p).copied().unwrap_or(pass.cause),
            at: pass.at,
        })
        .collect();
    // on a rebuild the new stamps say that every base row is new: a held file keeps no old one
    if rebuild {
        gone.extend(held.iter().map(|(p, _)| p.clone()));
    }
    let named: Vec<String> = if rebuild {
        Vec::new()
    } else {
        let skip: HashSet<&str> = gone
            .iter()
            .chain(&moved)
            .chain(unread.iter().map(|u| &u.0))
            .map(String::as_str)
            .collect();
        changed
            .iter()
            .filter(|l| !skip.contains(l.path.as_str()))
            .map(|l| l.path.clone())
            .collect()
    };
    out.files_changed += gone.len() as u32;
    let (p, head) = (pass.clone(), pass.head.clone());
    // the last batch: the gone files, those that cannot be read, the rebuild's stamps, the commit, and the dirty rows the
    // pass served
    let mut last: Vec<Change> = gone
        .iter()
        .map(|p| Change::Remove {
            view: View::Base,
            path: p.clone(),
        })
        .collect();
    last.push(Change::PathKeys(Some(gone.clone())));
    last.push(Change::Unreads {
        view: View::Base,
        scope: None,
        found: unread,
        at: pass.at,
        mark: pass.mark,
    });
    let mut files = was_refused.clone();
    if rebuild {
        files.clear();
    } else {
        for p in changed.iter().map(|l| &l.path).chain(&gone) {
            files.remove(p);
        }
    }
    for (p, why) in saman::lock(&now_refused).drain(..) {
        if files.len() < REFUSED_MOST {
            files.insert(p, why);
        }
    }
    if files != was_refused {
        last.push(Change::Meta {
            key: META_REFUSED.to_string(),
            value: serde_json::to_string(&files).unwrap_or_default(),
        });
    }
    // a held file stays dirty and is built by a later pass: it does not make every pass build all again
    if rebuild {
        last.push(Change::PathKeys(None));
        for (k, v) in [
            (META_CHUNKER, CHUNKER_VERSION.to_string()),
            (META_PARSE, PARSE_VERSION.to_string()),
            (META_LANGS, stamp),
        ] {
            last.push(Change::Meta {
                key: k.to_string(),
                value: v,
            });
        }
    }
    if let Some(h) = head.filter(|_| held.is_empty()) {
        last.push(Change::Meta {
            key: META_BUILT_FROM.to_string(),
            value: h,
        });
    }
    if held.is_empty() {
        last.push(Change::EndPass(p));
    }
    last.extend(marks);
    store.apply(last).await?.outcomes()?;
    if let Some((path, why)) = held.first() {
        return Err(StoreError::Held(format!(
            "{} file(s), the first {path}: {why}",
            held.len()
        )));
    }
    for cache in caches {
        let n: i64 = store
            .attach_cache(cache.path(), |c| {
                Ok(c.query_row(MISSING_KEYS, [], |r| r.get(0))?)
            })
            .await?;
        out.keys_missing = out
            .keys_missing
            .saturating_add(u32::try_from(n).unwrap_or(u32::MAX));
    }
    Ok((out, named))
}

/// Up to `limit` keys CACHE lacks of PATHS' files alone, in PATHS' order (each file's chunks, then its path key and,
/// with DIRS, its directories'): a query's dirty set (Hrafn Task 34), with nothing of the rest of the store.
pub async fn missing_of(
    store: &CodeStore,
    cache: &VectorCache,
    limit: u32,
    dirs: bool,
    paths: &[String],
) -> Result<Vec<(KeyKind, [u8; 32], String)>, StoreError> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    Ok(window_of(store, cache, limit, dirs, paths, 0, false)
        .await?
        .items)
}

/// Up to `limit` keys CACHE lacks, with the text to embed: [`missing_with`], with directories when
/// [`crate::query::DIR_WEIGHT`] gives them a part in the score.
pub async fn missing(
    store: &CodeStore,
    cache: &VectorCache,
    limit: u32,
) -> Result<Vec<(KeyKind, [u8; 32], String)>, StoreError> {
    missing_with(store, cache, limit, crate::query::DIR_WEIGHT > 0.0).await
}

/// [`missing`], the chunks of the paths in ORDER first (see [`missing_ordered`]).
pub async fn missing_first(
    store: &CodeStore,
    cache: &VectorCache,
    limit: u32,
    order: &[String],
) -> Result<Vec<(KeyKind, [u8; 32], String)>, StoreError> {
    missing_ordered(store, cache, limit, crate::query::DIR_WEIGHT > 0.0, order).await
}

/// STORE's live key set (the distinct keys of its chunks that want vectors, and its `path_key` rows) reported to CACHE
/// as the diff against what the cache last recorded for it, with ROOT its checkout and NOW (milliseconds) the time.
pub async fn hold(
    store: &CodeStore,
    cache: &VectorCache,
    root: &std::path::Path,
    now: i64,
) -> Result<(), StoreError> {
    let id = store.holder_id();
    for (kind, live, held) in key_sets(store, cache).await? {
        let added: Vec<[u8; 32]> = live.difference(&held).copied().collect();
        let removed: Vec<[u8; 32]> = held.difference(&live).copied().collect();
        cache.hold(&id, root, kind, &added, &removed, now).await?;
    }
    Ok(())
}

/// The keys CACHE has STORE as a holder of and that no content of STORE has any more, forgotten with their vectors
/// ([`VectorCache::forget`]): for content that went because it may not be kept. How many vectors went.
pub async fn forget(store: &CodeStore, cache: &VectorCache) -> Result<u32, StoreError> {
    let id = store.holder_id();
    let mut n = 0;
    for (kind, live, held) in key_sets(store, cache).await? {
        let gone: Vec<[u8; 32]> = held.difference(&live).copied().collect();
        n += cache.forget(&id, kind, &gone).await?;
    }
    Ok(n)
}

/// A set of vector keys.
type Keys = HashSet<[u8; 32]>;

/// Of each kind, the keys STORE's content has now and the keys CACHE has it as a holder of.
async fn key_sets(
    store: &CodeStore,
    cache: &VectorCache,
) -> Result<[(KeyKind, Keys, Keys); 2], StoreError> {
    let held_of = store.holder_id();
    store
        .attach_cache(cache.path(), move |c| {
            let keys = |sql: &'static str, p: &[&dyn rusqlite::ToSql]| -> urdr::Result<Keys> {
                let mut st = c.prepare(sql)?;
                let rows = st.query_map(p, |r| r.get::<_, Vec<u8>>(0))?;
                let mut out = HashSet::new();
                for k in rows {
                    if let Ok(k) = <[u8; 32]>::try_from(k?.as_slice()) {
                        out.insert(k);
                    }
                }
                Ok(out)
            };
            let held = "select key from vc.held where holder = ?1 and kind = ?2";
            Ok([
                (
                    KeyKind::Chunk,
                    keys("select distinct key from chunk where embed = 1", &[])?,
                    keys(held, &[&held_of, &KeyKind::Chunk.as_i64()])?,
                ),
                (
                    KeyKind::Path,
                    keys("select key from path_key", &[])?,
                    keys(held, &[&held_of, &KeyKind::Path.as_i64()])?,
                ),
            ])
        })
        .await
}

/// Up to `limit` keys CACHE lacks, with the text to embed: the chunk keys in chunk order, each file's path key after its
/// chunks' (and, with DIRS, its directories' keys after it), then the path keys of files whose chunks have vectors.
pub async fn missing_with(
    store: &CodeStore,
    cache: &VectorCache,
    limit: u32,
    dirs: bool,
) -> Result<Vec<(KeyKind, [u8; 32], String)>, StoreError> {
    missing_ordered(store, cache, limit, dirs, &[]).await
}

/// [`missing_with`], the chunks of the paths in ORDER (open and recently edited files first, then by recency) before
/// the rest, which come in chunk order (MP-14).
pub async fn missing_ordered(
    store: &CodeStore,
    cache: &VectorCache,
    limit: u32,
    dirs: bool,
    order: &[String],
) -> Result<Vec<(KeyKind, [u8; 32], String)>, StoreError> {
    Ok(missing_window(store, cache, limit, dirs, order, 0)
        .await?
        .items)
}

/// What [`missing_window`] found.
#[derive(Debug, Default)]
pub struct Window {
    /// The keys, as [`missing_ordered`] gives them.
    pub items: Vec<(KeyKind, [u8; 32], String)>,
    /// The id of the last chunk of the rest (not of ORDER's paths) among ITEMS: the next window starts after it.
    pub last_id: Option<i64>,
    /// The work the scan of the rest cost (SQLite's VM steps): a window after a cursor costs the window, not the index.
    pub steps: u64,
}

/// [`missing_ordered`] with the rest of the chunks (those not of ORDER's paths) read from the chunk id AFTER on, so a
/// filler that keeps `last_id` pays for its window and not for every chunk before it (the scan from the start grew
/// with the index: 52 ms at the first batch, 550 ms at 7,000 vectors).
pub async fn missing_window(
    store: &CodeStore,
    cache: &VectorCache,
    limit: u32,
    dirs: bool,
    order: &[String],
    after: i64,
) -> Result<Window, StoreError> {
    window_of(store, cache, limit, dirs, order, after, true).await
}

/// [`missing_window`]; without WITH_REST, ORDER's paths alone ([`missing_of`]).
async fn window_of(
    store: &CodeStore,
    cache: &VectorCache,
    limit: u32,
    dirs: bool,
    order: &[String],
    after: i64,
    with_rest: bool,
) -> Result<Window, StoreError> {
    let limit = limit as usize;
    let order: Vec<String> = order.to_vec();
    // the named files alone are what a question asks before it answers: it does not wait behind the index's own reads
    let reads = if with_rest {
        store.work()
    } else {
        store.handle()
    };
    reads
        .read_with(Some(cache.path().to_path_buf()), move |c| {
            type Row = (Vec<u8>, String, String);
            let mut chunks: Vec<Row> = Vec::new();
            if !order.is_empty() {
                let mut by_path = c.prepare(concat!(
                    // (`+c.embed` keeps the planner on the path index; a key's first chunk is found by the key
                    // index, not by grouping every chunk of the store once per path)
                    "select c.key, c.embed_text, f.path from file f cross join chunk c on c.parse = f.parse
                     where f.tree = 0 and f.path = ?1 and +c.embed = 1
                       and not exists (select 1 from chunk d where d.embed = 1 and d.key = c.key and d.id < c.id)
                       and not exists (select 1 from vc.chunk_vec v where v.key = c.key)",
                    not_skipped!("c.key", "0"),
                    " order by c.id"
                ))?;
                let mut visited: HashSet<&str> = HashSet::new();
                for p in &order {
                    if chunks.len() >= limit {
                        break;
                    }
                    if !visited.insert(p.as_str()) {
                        continue;
                    }
                    let rows = by_path
                        .query_map(params![p], |r| {
                            Ok((
                                r.get::<_, Vec<u8>>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, String>(2)?,
                            ))
                        })?
                        .collect::<Result<Vec<Row>, _>>()?;
                    chunks.extend(rows);
                }
                chunks.truncate(limit);
            }
            let mut q = c.prepare(concat!(
                // (`not indexed`: the chunks in id order from the cursor, stopping at the limit; the planner's
                // choice, the `embed` index, reads every missing chunk and sorts them)
                "select c.key, c.embed_text,
                        coalesce((select min(f.path) from file f where f.parse = c.parse), ''), c.id
                 from chunk c not indexed
                 where c.embed = 1 and c.id > ?2
                   and not exists (select 1 from vc.chunk_vec v where v.key = c.key)
                   and not exists (select 1 from chunk d where d.embed = 1 and d.key = c.key and d.id < c.id)",
                not_skipped!("c.key", "0"),
                " order by c.id limit ?1"
            ))?;
            let first = chunks.len();
            // without the rest, the scan reads no row (a limit of 0)
            let scan = if with_rest { (limit + first) as i64 } else { 0 };
            let rest = q
                .query_map(params![scan, after], |r| {
                    Ok((
                        r.get::<_, Vec<u8>>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let steps = u64::try_from(q.get_status(rusqlite::StatementStatus::VmStep)).unwrap_or(0);
            let seen: HashSet<Vec<u8>> = chunks.iter().map(|(k, _, _)| k.clone()).collect();
            // the id of each chunk of the rest, by its place in CHUNKS
            let mut ids: Vec<Option<i64>> = vec![None; first];
            for (k, t, p, id) in rest {
                if !seen.contains(&k) {
                    chunks.push((k, t, p));
                    ids.push(Some(id));
                }
            }
            chunks.truncate(limit);
            ids.truncate(chunks.len());
            let mut last_id: Option<i64> = None;
            let mut lacks = c.prepare(concat!(
                "select p.key from path_key p where p.path = ?1
                   and not exists (select 1 from vc.path_vec v where v.key = p.key)",
                not_skipped!("p.key", "1")
            ))?;
            let mut out: Vec<(KeyKind, [u8; 32], String)> = Vec::new();
            let mut offered: HashSet<String> = HashSet::new();
            // PATH's key, and with DIRS its directories', when the cache lacks them
            let mut path_rows = |path: &str,
                                 out: &mut Vec<(KeyKind, [u8; 32], String)>|
             -> urdr::Result<()> {
                let mut names = vec![path.to_string()];
                if dirs {
                    names.extend(path.match_indices('/').map(|(i, _)| path[..=i].to_string()));
                }
                for p in names {
                    if out.len() >= limit || !offered.insert(p.clone()) {
                        continue;
                    }
                    let key: Option<Vec<u8>> = lacks.query_row([&p], |r| r.get(0)).optional()?;
                    if let Some(k) = key.and_then(|k| <[u8; 32]>::try_from(k.as_slice()).ok()) {
                        let text = path_text(&p);
                        out.push((KeyKind::Path, k, text));
                    }
                }
                Ok(())
            };
            for (i, (k, text, path)) in chunks.iter().enumerate() {
                if out.len() >= limit {
                    break;
                }
                if let Ok(k) = <[u8; 32]>::try_from(k.as_slice()) {
                    out.push((KeyKind::Chunk, k, text.clone()));
                    last_id = ids[i].or(last_id);
                }
                // a file's path key follows its last chunk key here
                if chunks.get(i + 1).is_none_or(|(_, _, next)| next != path) {
                    path_rows(path, &mut out)?;
                }
            }
            if with_rest && out.len() < limit {
                // the path keys of files whose chunks are embedded (a move, a copy, a file without chunks)
                let mut rest = c.prepare(concat!(
                    "select p.path, p.key from path_key p
                     where (?1 or substr(p.path, -1) != '/')
                       and not exists (select 1 from vc.path_vec v where v.key = p.key)",
                    not_skipped!("p.key", "1"),
                    " order by p.path"
                ))?;
                let rows = rest.query_map(params![dirs], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
                })?;
                for row in rows {
                    let (p, k) = row?;
                    if out.len() >= limit {
                        break;
                    }
                    if offered.contains(&p) {
                        continue;
                    }
                    if let Ok(k) = <[u8; 32]>::try_from(k.as_slice()) {
                        let text = path_text(&p);
                        out.push((KeyKind::Path, k, text));
                    }
                }
            }
            Ok(Window {
                items: out,
                last_id,
                steps,
            })
        })
        .await
        .map_err(StoreError::from)
}

/// One batch of base writes as the one writer's changes: each file's row with its content (the writer moves every tree
/// first, so the old content a tree now names is not swept), its edit stamp (STAMPS: the pass's time for a file an edit
/// changed), and the batch's path keys.
fn base_changes(
    pending: &[Pending],
    rebuild: bool,
    stamps: &HashMap<String, Option<i64>>,
) -> Vec<Change> {
    let mut out = Vec::with_capacity(pending.len() + 1);
    let mut written = Vec::with_capacity(pending.len());
    for p in pending {
        let (row, content, force) = match p {
            Pending::Reuse(row) => (row.clone(), None, false),
            Pending::Built(b) => (
                b.row.clone(),
                Some(Content {
                    chunks: b.chunks.clone(),
                    symbols: b.symbols.clone(),
                    refs: b.refs.clone(),
                    grams: b.grams.clone(),
                }),
                rebuild || b.force,
            ),
        };
        written.push(row.path.clone());
        out.push(Change::Put {
            view: View::Base,
            edit_at: Some(stamps.get(&row.path).copied().flatten()),
            row,
            content,
            force,
        });
    }
    out.push(Change::PathKeys(Some(written)));
    out
}

/// Drops every file row and chunk (with their FTS rows, symbols and references), the worktrees' too, so the next [`refresh`]
/// builds everything again and the trees re-seed. The vectors stay: their keys are content, so the new chunks find
/// them.
pub async fn reset(store: &CodeStore) -> Result<(), StoreError> {
    store.apply(vec![Change::Reset]).await?.outcomes().map(drop)
}

/// The queries `lag` asks on every answer: one pass over the chunks that is a pass over an index (the chunk rows hold
/// their text, so a scan of the table reads the whole store: 100 ms of every query at 50,000 chunks). They count the
/// base's content only (a chunk the base's row of its path names), probing `file` by its key per chunk.
pub const LAG_TOTAL_SQL: &str =
    "select count(*) from file f cross join chunk c on c.parse = f.parse
     where f.tree = 0 and c.embed = 1";
/// What a worktree view (?1 the tree) adds to the base's total, over the tree's rows only: its rows' chunks are added and
/// the base chunks of the paths it shadows taken away; then the tree's row count.
pub const LAG_TREE_SQL: &str = "select coalesce(sum(n.sign * n.total), 0),
       (select count(*) from file where tree = ?1)
     from (
       select 1 as sign,
         (select count(*) from chunk c where c.parse = t.parse and c.embed = 1) as total
       from file t where t.tree = ?1 and t.blob is not null
       union all
       select -1,
         (select count(*) from chunk c where c.parse = b.parse and c.embed = 1)
       from file t join file b on b.tree = 0 and b.path = t.path where t.tree = ?1) n";
/// The embeddable chunks that a view sees (?1 its tree, 0 the base), each with its file: what has to have a vector.
pub const LAG_KEYS_SQL: &str =
    "select f.path, c.key from file f cross join chunk c on c.parse = f.parse
     where f.tree = 0 and c.embed = 1
       and not exists (select 1 from file t where t.tree = ?1 and ?1 > 0 and t.path = f.path)
     union all
     select f.path, c.key from file f cross join chunk c on c.parse = f.parse
     where f.tree = ?1 and ?1 > 0 and f.blob is not null and c.embed = 1";
/// The keys that the attached cache has a vector for, read from its index of the times alone: one look into the table for
/// each chunk was 0.7 s for 30,000 chunks in a cache of 190,000 vectors, and 5 s with a cold disk; this is 20 ms.
pub const LAG_HELD_SQL: &str = "select key from vc.chunk_vec";
/// The chunk keys that a source refused for the attached cache's model ([`not_skipped!`] is the same rule for one key).
const LAG_SKIPPED_SQL: &str = "select ks.key from key_state ks
     where ks.fp = (select value from vc.meta where key = 'fingerprint')
       and ks.kind = 0 and coalesce(ks.next_try, 1) > 0";

/// How far behind VIEW's index is for CACHE's fingerprint (none: no model fills tier 2, so nothing is behind on
/// vectors). The counts are kept until the store or the cache changes (`memo.rs`): a query between two writes counts
/// nothing again.
pub async fn lag(
    store: &CodeStore,
    cache: Option<&VectorCache>,
    view: View,
) -> Result<Lag, StoreError> {
    let model = cache.map(|c| c.fp_hex().to_string());
    let memo = store.memo();
    // before the read begins: what it sees is never older than this
    let now = store.now(cache);
    let path = cache.map(|c| c.path().to_path_buf());
    Ok(store
        .handle()
        .read_with(path, move |c| {
            let key = (model.clone(), view);
            let kept = memo::lock(&memo).counts(&key, now);
            let n = match kept {
                Some(n) => n,
                None => {
                    let n = lag_counts(c, model.is_some(), view)?;
                    memo::lock(&memo).put_counts(key, now, n);
                    n
                }
            };
            Ok(Lag {
                chunks_total: n.chunks_total,
                chunks_behind: n.chunks_behind,
                files_behind: n.files_behind,
                dirty_files: count(c, "select count(*) from dirty")?,
                built_from: urdr::meta(c, META_BUILT_FROM)?.unwrap_or_default(),
                differing_files: n.differing_files,
                model,
            })
        })
        .await?)
}

/// What lags in VIEW's rows, for an answer that asked for no vectors: the changed files that wait and how many files
/// differ. It counts no chunks (`chunks_total` is 0): that is a pass over an index of the whole store after each write, and
/// with a cold disk it was seconds of a question that has no use for the number.
pub async fn rows_lag(store: &CodeStore, view: View) -> Result<Lag, StoreError> {
    Ok(store
        .handle()
        .read(move |c| {
            let differing = "select count(*) from file where tree = ?1";
            Ok(Lag {
                dirty_files: count(c, "select count(*) from dirty")?,
                built_from: urdr::meta(c, META_BUILT_FROM)?.unwrap_or_default(),
                differing_files: match view {
                    View::Base => None,
                    View::Tree(t) => Some(c.query_row(differing, [t.0], |r| r.get(0))?),
                },
                ..Lag::default()
            })
        })
        .await?)
}

/// The count SQL answers, as a `u32`.
fn count(c: &Connection, sql: &str) -> urdr::Result<u32> {
    let n: i64 = c.query_row(sql, [], |r| r.get(0))?;
    Ok(u32::try_from(n).unwrap_or(u32::MAX))
}

/// The counts of VIEW; WITH_MODEL, a cache is attached as `vc`, and what lacks a vector there is counted too.
fn lag_counts(c: &Connection, with_model: bool, view: View) -> urdr::Result<memo::Counts> {
    // what the rows of a worktree add to the base's total, and how many they are
    let delta: Option<(i64, i64)> = match view {
        View::Base => None,
        View::Tree(t) => Some(c.query_row(LAG_TREE_SQL, [t.0], |r| Ok((r.get(0)?, r.get(1)?)))?),
    };
    let (chunks_total, chunks_behind, files_behind) = if with_model {
        // the chunks are read one by one here, so nothing counts them a second time
        behind(c, view)?
    } else {
        let more = delta.map_or(0, |(more, _)| more);
        let total = i64::from(count(c, LAG_TOTAL_SQL)?) + more;
        // with no model nothing is behind
        (u32::try_from(total.max(0)).unwrap_or(u32::MAX), 0, 0)
    };
    let differing_files = delta.map(|(_, rows)| u32::try_from(rows).unwrap_or(u32::MAX));
    Ok(memo::Counts {
        chunks_total,
        chunks_behind,
        files_behind,
        differing_files,
    })
}

/// The content key in R's column AT, read in place; none for a value that is no key.
fn key_of(r: &rusqlite::Row, at: usize) -> rusqlite::Result<Option<[u8; 32]>> {
    Ok(<[u8; 32]>::try_from(r.get_ref(at)?.as_blob()?).ok())
}

/// Takes the chunk keys that ROWS give out of LACKING; ends when none is left.
fn strike(lacking: &mut memo::Keys, mut rows: rusqlite::Rows<'_>) -> urdr::Result<()> {
    while !lacking.is_empty()
        && let Some(r) = rows.next()?
    {
        if let Some(key) = key_of(r, 0)? {
            lacking.remove(&key);
        }
    }
    Ok(())
}

/// How many chunks VIEW has, how many of them have no vector in the attached cache, those that a source refused aside, and
/// how many files these are of.
fn behind(c: &Connection, view: View) -> urdr::Result<(u32, u32, u32)> {
    // the chunks in the order of the view's files, each with its file's number
    let mut chunks: Vec<(u32, [u8; 32])> = Vec::new();
    let mut lacking = memo::Keys::new();
    {
        let mut st = c.prepare(LAG_KEYS_SQL)?;
        let mut rows = st.query([view.tree()])?;
        let (mut file, mut path) = (0, String::new());
        while let Some(r) = rows.next()? {
            let of = r.get_ref(0)?.as_str().map_err(rusqlite::Error::from)?;
            if path != of {
                file += 1;
                of.clone_into(&mut path);
            }
            if let Some(key) = key_of(r, 1)? {
                chunks.push((file, key));
                lacking.insert(key);
            }
        }
    }
    let total = u32::try_from(chunks.len()).unwrap_or(u32::MAX);
    strike(&mut lacking, c.prepare(LAG_HELD_SQL)?.query([])?)?;
    strike(&mut lacking, c.prepare(LAG_SKIPPED_SQL)?.query([])?)?;
    let (mut count, mut files, mut last) = (0u32, 0u32, 0u32);
    for (file, _) in chunks.iter().filter(|(_, key)| lacking.contains(key)) {
        count = count.saturating_add(1);
        if *file != last {
            (files, last) = (files.saturating_add(1), *file);
        }
    }
    Ok((total, count, files))
}

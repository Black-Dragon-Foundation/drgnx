//! The parser set: everything a parse depends on, built once and never changed. The built-in kinds' grammars (a
//! [`skald::registry::Grammars`] the set's maker loaded) with their compiled queries, and the fetched packs with their
//! workers. It is shared as an `Arc<ParserSet>`; a new install makes a new set and [`Parsers::replace`] swaps it in. A
//! call that took the old set finishes on it, and the old set drops (its workers end, its libraries close) when the last
//! holder lets go.
//!
//! Nothing here is process-wide: the compiled queries are memos of an immutable value (the set), so one can never be
//! stale. A grammar or query that did not build is final for the set, and says why ([`Unavailable`]), once per set.

use super::engine::Spec;
use super::folds::FoldQuery;
use super::pool::Pool;
use super::refs;
use super::registry::Kinds;
use super::worker::{AtWork, Fetched, FetchedPack, Init, Launch, Started, WorkerSpec};
use crate::files::Lang;
use skald::registry::{Grammars, Loaded, Missing, MissingWhy};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};
use tree_sitter::{Language, Query};

/// Which of a pack's query files did not compile against its grammar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueryFile {
    Chunks,
    Folds,
}

impl QueryFile {
    fn name(self) -> &'static str {
        match self {
            QueryFile::Chunks => "chunks.scm",
            QueryFile::Folds => "folds.scm",
        }
    }
}

/// Why a pack reads as text: typed, never free text alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unavailable {
    /// Its grammar is not in the lock, has no file, a wrong hash, did not load or is below the ABI floor.
    Grammar(Missing),
    /// One of its query files did not compile against the grammar.
    Query { file: QueryFile, error: String },
    /// A fetched pack's worker reads as text (see [`super::worker::DeadWhy`]).
    Worker(String),
}

impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unavailable::Grammar(m) => write!(f, "its grammar is not built: {}", m.why),
            Unavailable::Query { file, error } => {
                write!(f, "its {} does not build: {error}", file.name())
            }
            Unavailable::Worker(e) => write!(f, "{e}: its files read as text"),
        }
    }
}

/// One built-in kind's grammar and the queries compiled against it.
struct Slot {
    /// `chunks.scm`, with the pack's doc rules.
    spec: OnceLock<Result<Spec, String>>,
    /// `tags.scm`, reference patterns only.
    refs: OnceLock<Option<Query>>,
    /// `folds.scm`.
    folds: OnceLock<Result<FoldQuery, String>>,
    /// Last, so it drops after the queries that point into its library.
    grammar: Result<Arc<Loaded>, Missing>,
}

/// Everything a parse depends on, built once and never changed.
pub struct ParserSet {
    /// The kinds of the snapshot of the languages that this set is made of.
    kinds: Arc<Kinds>,
    /// By [`Kind`]'s number. Field order is drop order: the queries and workers go before the grammars they point into.
    slots: Vec<Slot>,
    fetched: Vec<Arc<FetchedPack>>,
    /// The built-in kinds' parse workers; none: this process parses (a tool, a test).
    pool: Option<Arc<Pool>>,
    said: Mutex<BTreeMap<String, Unavailable>>,
    stamp: String,
    version: u64,
}

/// The stack of the thread on which this process parses a text that a parse worker read: not smaller than the
/// worker's, so a text that the worker lived through cannot overflow here.
const PARSE_STACK: usize = 64 << 20;

/// WORK on a thread with [`PARSE_STACK`]; none when the thread did not start or did not end well.
pub(crate) fn on_parse_stack<T: Send + 'static>(
    b: &saman::Blocking,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let thread =
        saman::spawn_thread_with_stack("grammar-parse", Some(PARSE_STACK), move |_| work());
    saman::join(b, thread.ok()?).ok()
}

/// A launcher for a set with no fetched pack: it has nothing to start.
struct NoLaunch;

impl Launch for NoLaunch {
    fn start(&self, _b: &saman::Blocking, _: &WorkerSpec) -> Result<Started, String> {
        Err("no worker launcher".into())
    }
}

impl ParserSet {
    /// The set of GRAMMARS (loaded by the caller) and the FETCHED packs, whose workers LAUNCH starts on first use.
    pub fn build(grammars: Grammars, fetched: Vec<Fetched>, launch: Arc<dyn Launch>) -> ParserSet {
        ParserSet::build_of(Kinds::opened().clone(), grammars, fetched, launch)
    }

    /// [`ParserSet::build`] with the languages KINDS, so that the set has the texts and the parsers of one snapshot.
    pub fn build_of(
        kinds: Arc<Kinds>,
        grammars: Grammars,
        fetched: Vec<Fetched>,
        launch: Arc<dyn Launch>,
    ) -> ParserSet {
        let slots: Vec<Slot> = kinds
            .langs()
            .iter()
            .map(|k| Slot {
                spec: OnceLock::new(),
                refs: OnceLock::new(),
                folds: OnceLock::new(),
                // a foreign language never takes a parser here, also when it names a grammar of ours
                grammar: match kinds.languages().runs_here(kinds.pack_name(k)) {
                    true => grammars.get(kinds.grammar_name(k)),
                    false => Err(Missing {
                        name: kinds.grammar_name(k).to_owned(),
                        why: MissingWhy::NotShipped,
                    }),
                },
            })
            .collect();
        let fetched: Vec<Arc<FetchedPack>> = fetched
            .into_iter()
            .map(|f| Arc::new(FetchedPack::new(f, launch.clone())))
            .collect();
        let (stamp, version) = stamp_of(&kinds, &slots, &fetched);
        ParserSet {
            kinds,
            slots,
            fetched,
            pool: None,
            said: Mutex::new(BTreeMap::new()),
            stamp,
            version,
        }
    }

    /// The set with a parse worker for each built-in grammar, started by LAUNCH on first use: then this process parses
    /// no file for the chunks, the folds, inline values or a structural search.
    pub fn isolate(mut self, launch: Arc<dyn Launch>) -> ParserSet {
        let kinds = &self.kinds;
        let inline = kinds.inline_lists();
        let packs = kinds
            .langs()
            .iter()
            .zip(&self.slots)
            .map(|(k, slot)| {
                let loaded = slot.grammar.as_ref().ok()?;
                let tags = kinds.tags_source(*k);
                let f = Fetched {
                    spec: WorkerSpec {
                        pack: kinds.pack_name(k).to_owned(),
                        lib: loaded.path().to_owned(),
                        grammar: kinds.grammar_name(k).to_owned(),
                        sha256: loaded.sha256().to_owned(),
                    },
                    init: Init {
                        chunks_scm: kinds.source(*k).1.to_owned(),
                        tags_scm: (!tags.is_empty()).then(|| tags.to_owned()),
                        docs: kinds.docs(*k),
                        inline: Some(inline.clone()),
                        sigil: Some(kinds.sigil(*k)),
                        folds_scm: Some(kinds.folds_source(*k).to_owned()),
                        builtin: Some(k.as_str().to_owned()),
                        helpers: kinds.helpers(*k).to_vec(),
                        colours: None,
                    },
                    extensions: Vec::new(),
                };
                Some(f)
            })
            .collect();
        self.pool = Some(Arc::new(Pool::new(packs, launch)));
        self
    }

    /// STEP on a parse worker of the built-in kind LANG; none when this process parses it itself.
    pub fn with_worker<T>(
        &self,
        b: &saman::Blocking,
        lang: Lang,
        step: impl FnOnce(&FetchedPack) -> T,
    ) -> Option<T> {
        let kind = self.kinds.langs().iter().position(|l| *l == lang)?;
        self.pool.as_ref()?.with(b, kind, step)
    }

    /// Whether a parse worker reads TEXT of LANG and lives (task bl-x2trc); SHAPE asks also for a tree shaped like
    /// code. This process parses a text of an action only after a yes. A set with no workers (a tool, a test) has
    /// nothing to ask. `Err` says why not.
    pub(crate) fn probe(
        &self,
        b: &saman::Blocking,
        lang: Lang,
        text: &str,
        shape: bool,
    ) -> Result<(), String> {
        match self.with_worker(b, lang, |w| w.probe(b, text, shape)) {
            None | Some(Ok(())) => Ok(()),
            Some(Err(e)) => Err(e.to_string()),
        }
    }

    /// TEXT's tree in LANG, parsed here, for a set with no workers; none for the hub's set, whose grammars read a
    /// text in their own processes.
    pub fn tree_without_workers(&self, lang: Lang, text: &str) -> Option<tree_sitter::Tree> {
        if self.pool.is_some() {
            return None;
        }
        let language = crate::structural::language(self, lang)?;
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(&language).ok()?;
        parser.parse(text, None)
    }

    /// The workers of the built-in kind LANG with its number in them, for a caller that asks them after this call.
    pub(crate) fn workers(&self, lang: Lang) -> Option<(Arc<Pool>, usize)> {
        let kind = self.kinds.langs().iter().position(|l| *l == lang)?;
        Some((self.pool.clone()?, kind))
    }

    /// The most files that may be cut at once: one with no workers.
    pub(crate) fn at_once(&self) -> usize {
        self.pool.as_ref().map_or(1, |p| p.at_once())
    }

    /// Ends the parse workers that are at rest: what had work for them has ended.
    pub(crate) fn rest(&self) {
        if let Some(pool) = &self.pool {
            pool.rest();
        }
    }

    /// The set of GRAMMARS and no fetched pack (the doctor's, a tool's, a test's).
    pub fn of_grammars(grammars: Grammars) -> ParserSet {
        ParserSet::build(grammars, Vec::new(), Arc::new(NoLaunch))
    }

    /// No grammar at all: every file reads as text (a store opened by a tool that never parses, or a test).
    pub fn text_only() -> ParserSet {
        ParserSet::build(Grammars::default(), Vec::new(), Arc::new(NoLaunch))
    }

    /// A string that changes when a pack, a grammar's library or the set of fetched packs does: what the index stores
    /// as the language stamp, so it parses a project's files again then.
    pub fn stamp(&self) -> &str {
        &self.stamp
    }

    /// The first 8 bytes of the stamp's hash: a content key, the same in every process for the same files.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// LANG's slot; none for a language that no built-in grammar reads.
    fn slot(&self, lang: Lang) -> Option<&Slot> {
        let i = self.kinds.langs().iter().position(|l| *l == lang)?;
        self.slots.get(i)
    }

    /// The kinds of the snapshot of the languages that this set is made of.
    pub fn kinds(&self) -> &Arc<Kinds> {
        &self.kinds
    }

    /// KIND's grammar, or none: the file then reads as text. The first miss of a pack is said.
    pub(super) fn language(&self, k: Lang) -> Option<&Language> {
        match &self.slot(k)?.grammar {
            Ok(l) => Some(l.language()),
            Err(m) => {
                self.say(self.kinds.pack_name(&k), Unavailable::Grammar(m.clone()));
                None
            }
        }
    }

    /// The loaded grammar called NAME (`rust`, `c-sharp`), kept open by the holder of the `Arc`.
    pub(crate) fn loaded(&self, name: &str) -> Option<Arc<Loaded>> {
        let k = self
            .kinds
            .langs()
            .iter()
            .find(|k| self.kinds.grammar_name(k) == name)?;
        self.slot(*k)?.grammar.as_ref().ok().cloned()
    }

    /// KIND's chunking rules; none while its grammar or its `chunks.scm` is not there.
    pub(super) fn spec(&self, k: Lang) -> Option<&Spec> {
        let language = self.language(k)?;
        match self
            .slot(k)?
            .spec
            .get_or_init(|| self.kinds.build_with(k, language))
        {
            Ok(s) => Some(s),
            Err(e) => {
                self.say(
                    self.kinds.pack_name(&k),
                    Unavailable::Query {
                        file: QueryFile::Chunks,
                        error: e.clone(),
                    },
                );
                None
            }
        }
    }

    /// KIND's reference query, when it has one that built.
    pub(super) fn refs(&self, k: Lang) -> Option<&Query> {
        let language = self.language(k)?;
        self.slot(k)?
            .refs
            .get_or_init(|| refs::compile_tags(language, self.kinds.tags_source(k)))
            .as_ref()
    }

    /// KIND's fold query, when it built (a pack whose `folds.scm` does not compile is said once and folds by indentation).
    pub(super) fn folds(&self, k: Lang) -> Option<&FoldQuery> {
        let language = self.language(k)?;
        match self.slot(k)?.folds.get_or_init(|| {
            FoldQuery::folds(language, self.kinds.folds_source(k)).map_err(|e| e.to_string())
        }) {
            Ok(q) => Some(q),
            Err(e) => {
                self.say(
                    self.kinds.pack_name(&k),
                    Unavailable::Query {
                        file: QueryFile::Folds,
                        error: e.clone(),
                    },
                );
                None
            }
        }
    }

    /// The fetched pack whose files have PATH's extension.
    pub fn claims(&self, path: &str) -> Option<&FetchedPack> {
        let ext = path.rsplit('/').next()?.rsplit_once('.')?.1;
        let found = self.fetched.iter().find(|p| p.has_extension(ext));
        found.map(Arc::as_ref)
    }

    /// For a caller with many files: the fetched packs' workers do not stand still after each one while the answer
    /// lives.
    pub fn at_work(&self) -> AtWork {
        AtWork::on(&self.fetched)
    }

    /// The fetched pack called NAME.
    pub fn fetched(&self, name: &str) -> Option<&FetchedPack> {
        let found = self.fetched.iter().find(|p| p.pack() == name);
        found.map(Arc::as_ref)
    }

    /// PACK reads as text, WHY: said once per pack in this set, to the log.
    pub fn say(&self, pack: &str, why: Unavailable) {
        let mut said = saman::lock(&self.said);
        if !said.contains_key(pack) {
            tracing::warn!("{pack} reads as text: {why}");
            said.insert(pack.to_owned(), why);
        }
    }

    /// The packs said so far, with why: a test reads it.
    pub fn said(&self) -> Vec<(String, Unavailable)> {
        saman::lock(&self.said)
            .iter()
            .map(|(p, w)| (p.clone(), w.clone()))
            .collect()
    }

    /// Each built-in pack with whether its grammar is built here (else what is missing): what the doctor lists.
    pub fn packs(&self) -> Vec<(&str, Result<(), Missing>)> {
        self.kinds
            .langs()
            .iter()
            .zip(&self.slots)
            .map(|(k, slot)| {
                (
                    self.kinds.pack_name(k),
                    slot.grammar.as_ref().map(|_| ()).map_err(Clone::clone),
                )
            })
            .collect()
    }

    /// Every pack of this set that reads as text, and why: the built-in kinds (a grammar that is not built, a query that
    /// does not compile) in their order, then the fetched packs whose worker is dead. What the doctor lists. It waits for
    /// each fetched pack's turn, as a request does.
    pub fn unavailable(&self, b: &saman::Blocking) -> Vec<(String, Unavailable)> {
        let mut out = Vec::new();
        for (&k, slot) in self.kinds.langs().iter().zip(&self.slots) {
            let pack = self.kinds.pack_name(&k).to_owned();
            let language = match &slot.grammar {
                Ok(l) => l.language(),
                Err(m) => {
                    out.push((pack, Unavailable::Grammar(m.clone())));
                    continue;
                }
            };
            if let Err(e) = slot.spec.get_or_init(|| self.kinds.build_with(k, language)) {
                out.push((
                    pack.clone(),
                    Unavailable::Query {
                        file: QueryFile::Chunks,
                        error: e.clone(),
                    },
                ));
            }
            if let Err(e) = slot.folds.get_or_init(|| {
                FoldQuery::folds(language, self.kinds.folds_source(k)).map_err(|e| e.to_string())
            }) {
                out.push((
                    pack,
                    Unavailable::Query {
                        file: QueryFile::Folds,
                        error: e.clone(),
                    },
                ));
            }
        }
        for p in &self.fetched {
            if let Some(why) = p.dead(b) {
                out.push((p.pack().to_owned(), Unavailable::Worker(why)));
            }
        }
        out
    }

    /// Why the language PACK shows no colour, as its page says it: one of its queries, the colour query too, does not
    /// compile. None for a language with no such fault, and for one that is not ours: nothing of it runs here, and the
    /// build of its own parser says what failed ([`Languages::runs_here`]).
    pub fn query_fault(&self, b: &saman::Blocking, pack: &str) -> Option<String> {
        let languages = self.kinds.languages();
        if languages.get(pack).is_some() && !languages.runs_here(pack) {
            return None;
        }
        let refused = self.unavailable(b).into_iter().find_map(|(name, why)| {
            (name == pack && matches!(why, Unavailable::Query { .. })).then(|| why.to_string())
        });
        refused.or_else(|| {
            let k = *self
                .kinds
                .langs()
                .iter()
                .find(|k| self.kinds.pack_name(k) == pack)?;
            let source = self.kinds.highlights_source(pack)?;
            tree_sitter::Query::new(self.language(k)?, source)
                .err()
                .map(|e| format!("its highlights.scm does not build: {e}"))
        })
    }

    /// Every built-in kind's `chunks.scm` and `folds.scm` compiled (a test checks each against its grammar): the pack
    /// and the first query that did not, or none.
    pub fn check_queries(&self) -> Vec<(&str, Result<(), String>)> {
        self.kinds
            .langs()
            .iter()
            .zip(&self.slots)
            .map(|(k, slot)| {
                let r = match self.language(*k) {
                    None => Err("its grammar is not built".to_owned()),
                    Some(language) => {
                        let spec = slot
                            .spec
                            .get_or_init(|| self.kinds.build_with(*k, language))
                            .as_ref()
                            .map(|_| ())
                            .map_err(Clone::clone);
                        let folds = slot
                            .folds
                            .get_or_init(|| {
                                FoldQuery::folds(language, self.kinds.folds_source(*k))
                                    .map_err(|e| e.to_string())
                            })
                            .as_ref()
                            .map(|_| ())
                            .map_err(Clone::clone);
                        spec.and(folds)
                    }
                };
                (self.kinds.pack_name(k), r)
            })
            .collect()
    }
}

/// The language stamp of the SLOTS' grammars and the FETCHED packs, and its first 8 bytes as a number.
fn stamp_of(kinds: &Kinds, slots: &[Slot], fetched: &[Arc<FetchedPack>]) -> (String, u64) {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(crate::files::LANG_RULES.to_le_bytes());
    for (k, slot) in kinds.langs().iter().zip(slots) {
        let (manifest, chunks) = kinds.source(*k);
        for part in [kinds.pack_name(k), manifest, chunks, kinds.tags_source(*k)] {
            h.update(part.as_bytes());
            h.update([0]);
        }
        match &slot.grammar {
            Ok(l) => {
                h.update([1]);
                h.update(l.sha256().as_bytes());
            }
            Err(_) => h.update([0]),
        }
    }
    let fetched_part = fetched
        .iter()
        .map(|p| format!("{}={}", p.pack(), p.digest()))
        .collect::<Vec<_>>()
        .join(";");
    h.update(fetched_part.as_bytes());
    let digest = h.finalize();
    let version = u64::from_be_bytes(digest[..8].try_into().expect("a hash is 32 bytes"));
    (digest.iter().map(|b| format!("{b:02x}")).collect(), version)
}

/// The two stamps of a [`Parsers::replace`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replaced {
    pub before: String,
    pub after: String,
}

impl Replaced {
    /// Whether the new set parses differently (its stamp moved).
    pub fn moved(&self) -> bool {
        self.before != self.after
    }
}

/// The owner's holder: the set in use now. Held by the hub's search owner and by each store, never in a static.
pub struct Parsers(Mutex<Arc<ParserSet>>);

impl Parsers {
    pub fn new(first: ParserSet) -> Parsers {
        Parsers(Mutex::new(Arc::new(first)))
    }

    /// A holder of the text-only set.
    pub fn text_only() -> Parsers {
        Parsers::new(ParserSet::text_only())
    }

    /// The set in use now: one lock and an `Arc` clone.
    pub fn current(&self) -> Arc<ParserSet> {
        saman::lock(&self.0).clone()
    }

    /// NEXT is the set from now on; the one before drops when its last holder lets go.
    pub fn replace(&self, next: ParserSet) -> Replaced {
        let next = Arc::new(next);
        let after = next.stamp.clone();
        let old = std::mem::replace(&mut *saman::lock(&self.0), next);
        Replaced {
            before: old.stamp.clone(),
            after,
        }
    }
}

/// The set the tests' lock and grammars folder name (`DRGNX_PACK_LOCK` and `DRGNX_PACK_GRAMMARS`: how a test run points
/// at libraries built beforehand, `test/packs/hub-grammars.sh`), text-only when they are not set. Tests only.
#[cfg(test)]
pub(crate) fn set_from_env(b: &saman::Blocking) -> ParserSet {
    let (Some(lock), Some(grammars)) = (
        stig::var_os("DRGNX_PACK_LOCK"),
        stig::var_os("DRGNX_PACK_GRAMMARS"),
    ) else {
        return ParserSet::text_only();
    };
    let grammars = Grammars::load_lock(
        b,
        std::path::Path::new(&lock),
        std::path::Path::new(&grammars),
    )
    .unwrap_or_default();
    ParserSet::of_grammars(grammars)
}

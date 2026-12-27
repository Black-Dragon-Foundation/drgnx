//! Tier 2's sources: where the vectors of the keys a repo is missing come from, as a chain per fingerprint (Hrafn
//! redesign §7.2, MP-14, MP-15).
//!
//! - **A [`Source`]** answers keys with vectors ([`Source::lookup`]: keys only, never a text) or embeds texts
//!   ([`Source::embed`]). Its kind says which: [`SourceKind::Lookup`] sources are asked for keys and never receive a text;
//!   an embedder receives texts only when it [may send text](Source::may_send_text) (the built-in model, a local engine,
//!   a remote that is on this machine or marked trusted). Every source in a chain sits behind a guard that refuses an
//!   `embed` for one that may not, so the rule holds whatever the chain does.
//! - **A [`SourceChain`]** is one fingerprint's: per batch the cache first (a vector that arrived meanwhile), then the
//!   lookup sources, then the keys still missing go to the first embedder that answers. A source that fails is marked down
//!   ([`crate::chain::Chain`], the entity embedder's backoff: 1, 5 and 30 minutes, then 6 hours, per source) and the
//!   **same** batch goes to the next. While every source is down and none is due, [`SourceChain::step`] reads no store
//!   rows.
//! - **A batch that fails is cut in halves** (F6) until the one text the source breaks on is found: the source fills the
//!   rest and stays up, and the key comes back from [`SourceChain::take_skipped`] for the store's `key_state`
//!   (`hrafn::state::skip_key`), where it is not missing again until its retry (never, for a text over the model's
//!   tokens). [`SourceChain::step`] records them itself.
//! - **The deny-list** ([`Sends`]). Before each request of a chain, with keys or with texts, a look says whether the list that
//!   the project's rows hold to is still in force. When it is not, nothing goes out, the batch and the next window are
//!   dropped, and the pass starts again from the store when the project has followed the list.
//! - **A pass** ([`run_pass`]) steps the main fingerprints' chains; the built-in model's chain (its own fingerprint, so
//!   its own vectors) steps only when no main chain had work (MP-15). On battery the local sources (the built-in model,
//!   the local engine) wait unless `index now` or `search.battery-engine` says otherwise, and on a busy machine
//!   ([`super::host::busy`]) unless `index now`; remote sources never do.

use super::DocEmbedder;
use super::project::REQUEST_KEYS;
use super::send::{Gate, Held};
use crate::chain::{Chain, Change, Health};
use hrafn::state::SkipReason;
use hrafn::work::{Cursor, Files, Needs};
use hrafn::{CodeStore, KeyKind, QuantRow, StoreError, VectorCache};
use hrafn_embed::fingerprint::{Fingerprint, Identity};
use norn::deny::{DenyList, SharedDeny};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use stund::Instant;
use urdr::graph::search::{BoxFuture, EmbedError};

pub use hrafn::work::Item;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    /// This machine's vector cache (the chain asks it itself, first).
    Cache,
    /// A remote that answers keys with vectors and never receives text.
    Lookup,
    /// A server that embeds the texts it is sent.
    Embed,
    /// The llama.cpp engine the hub manages.
    LocalEngine,
    /// The built-in model.
    Builtin,
}

impl SourceKind {
    pub fn name(self) -> &'static str {
        match self {
            SourceKind::Cache => "cache",
            SourceKind::Lookup => "lookup",
            SourceKind::Embed => "embed",
            SourceKind::LocalEngine => "engine",
            SourceKind::Builtin => "builtin",
        }
    }

    /// Runs on this machine's own hardware (battery matters).
    pub fn local(self) -> bool {
        matches!(self, SourceKind::LocalEngine | SourceKind::Builtin)
    }

    fn rank(self) -> u8 {
        match self {
            SourceKind::Cache => 0,
            SourceKind::Lookup => 1,
            SourceKind::Embed => 2,
            SourceKind::LocalEngine => 3,
            SourceKind::Builtin => 4,
        }
    }
}

pub trait Source: Send + Sync {
    /// A provider id, or `cache` / `builtin`.
    fn id(&self) -> &str;
    fn kind(&self) -> SourceKind;
    /// What its last [`probe`](Self::probe) proved of its model; none before the first answer.
    fn identity(&self) -> Option<Identity>;
    /// Whether it may be sent document text: an embedder on this machine or marked trusted, the local engine, the
    /// built-in model. Never a lookup source.
    fn may_send_text(&self) -> bool;
    /// The most keys one request carries.
    fn max_batch(&self) -> usize;
    /// The vectors it holds for KEYS (none for a key it lacks), by key alone.
    fn lookup<'a>(
        &'a self,
        kind: KeyKind,
        keys: &'a [[u8; 32]],
        gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Option<QuantRow>>, EmbedError>>;
    /// Vectors for ITEMS' texts, in order. OVERRIDING (`index now`) lets a local source run on battery. GATE is asked
    /// directly before each request that carries them ([`super::send`]).
    fn embed<'a>(
        &'a self,
        items: &'a [Item],
        overriding: bool,
        gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>>;
    /// [`Source::embed`], which also says whether the failure can be a text's.
    fn embed_marked<'a>(
        &'a self,
        items: &'a [Item],
        overriding: bool,
        gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, Failed>> {
        Box::pin(async move { Ok(self.embed(items, overriding, gate).await?) })
    }
    /// The vector of ITEM, the chain's control text: a new one under its own key, so that a source that keeps vectors by
    /// key has to embed it.
    fn control<'a>(
        &'a self,
        item: &'a [Item],
        overriding: bool,
        gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        self.embed(item, overriding, gate)
    }
    /// Asks it what its model is now.
    fn probe(&self) -> BoxFuture<'_, Result<Identity, EmbedError>>;
    /// Why it waits now (a game or a job uses its GPU); none while it works.
    fn holding(&self) -> Option<String> {
        None
    }
}

/// A request for vectors that failed.
pub struct Failed {
    pub error: EmbedError,
    /// Where the error was made it is known that no text is the cause: no connection, a refused login, a spent quota,
    /// no deny-list.
    pub not_the_text: bool,
}

impl Failed {
    /// A failure that is no text's.
    pub fn certain(error: EmbedError) -> Failed {
        Failed {
            error,
            not_the_text: true,
        }
    }
}

impl From<Failed> for EmbedError {
    fn from(failed: Failed) -> EmbedError {
        failed.error
    }
}

impl From<EmbedError> for Failed {
    fn from(error: EmbedError) -> Failed {
        Failed {
            error,
            not_the_text: false,
        }
    }
}

/// A source behind the text rule: an `embed` for a source that may not be sent text fails here, before the source.
struct Guarded(Arc<dyn Source>);

impl Source for Guarded {
    fn id(&self) -> &str {
        self.0.id()
    }
    fn kind(&self) -> SourceKind {
        self.0.kind()
    }
    fn identity(&self) -> Option<Identity> {
        self.0.identity()
    }
    fn may_send_text(&self) -> bool {
        self.0.may_send_text() && !matches!(self.0.kind(), SourceKind::Lookup | SourceKind::Cache)
    }
    fn max_batch(&self) -> usize {
        self.0.max_batch()
    }
    fn lookup<'a>(
        &'a self,
        kind: KeyKind,
        keys: &'a [[u8; 32]],
        gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Option<QuantRow>>, EmbedError>> {
        self.0.lookup(kind, keys, gate)
    }
    fn embed<'a>(
        &'a self,
        items: &'a [Item],
        overriding: bool,
        gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        if !self.may_send_text() {
            let why = format!("{} may not be sent text", self.id());
            return Box::pin(async move { Err(EmbedError(why)) });
        }
        self.0.embed(items, overriding, gate)
    }
    fn embed_marked<'a>(
        &'a self,
        items: &'a [Item],
        overriding: bool,
        gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, Failed>> {
        if !self.may_send_text() {
            let refused = self.embed(items, overriding, gate);
            return Box::pin(async move { refused.await.map_err(Failed::certain) });
        }
        self.0.embed_marked(items, overriding, gate)
    }
    fn control<'a>(
        &'a self,
        item: &'a [Item],
        overriding: bool,
        gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        if !self.may_send_text() {
            return self.embed(item, overriding, gate);
        }
        self.0.control(item, overriding, gate)
    }
    fn probe(&self) -> BoxFuture<'_, Result<Identity, EmbedError>> {
        self.0.probe()
    }
    fn holding(&self) -> Option<String> {
        self.0.holding()
    }
}

/// Whether a project's texts and keys may go to a source now. The project's rows were made under one deny-list, and only while
/// that one is in force may something of them leave: a file that the user keeps out since then is still in the rows, in a
/// batch that waits and in a step that runs, until the project has followed the new list.
pub struct Sends {
    deny: SharedDeny,
    /// The list that the project's rows hold to.
    judged: Mutex<Arc<DenyList>>,
}

impl Sends {
    /// The door of a project whose rows hold to JUDGED, a list of DENY.
    pub fn new(deny: SharedDeny, judged: Arc<DenyList>) -> Sends {
        Sends {
            deny,
            judged: Mutex::new(judged),
        }
    }

    /// The list that the project's rows hold to.
    pub fn judged(&self) -> Arc<DenyList> {
        saman::lock(&self.judged).clone()
    }

    /// The project's rows hold to LIST too, which names no file of it that the list before did not. True when it is another
    /// list: what was refused under the one before can go now.
    pub fn follow(&self, list: Arc<DenyList>) -> bool {
        let mut judged = saman::lock(&self.judged);
        let other = !Arc::ptr_eq(&judged, &list);
        *judged = list;
        other
    }

    /// An error while nothing may go out ([`Gate::may`] asks it): nothing that was sent can be taken back.
    pub(super) async fn may(&self) -> Result<(), Held> {
        let judged = self.judged();
        if judged.bypassed().is_some() {
            return Err(Held(
                "the user bypasses a problem of the deny-list".to_owned(),
            ));
        }
        let stands = self.deny.stands(&judged).await;
        stands.map_err(|why| Held(why.to_string()))
    }
}

/// Why a request to a source gave no vectors.
enum NoVectors {
    Held(Held),
    Source(String),
}

/// What a [`SourceChain::fill`] did with a batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FillOutcome {
    /// N chunk vectors were filled, the last by FROM (a source id, or `cache`); path vectors ride along.
    Filled { n: usize, from: String },
    /// Keys are left and no source could take them (down, not due, held or not allowed text).
    AllDown,
    /// The deny-list that the keys were read under is not in force any more ([`Sends`]): the rest of the batch went to no
    /// source, and no source is at fault. The keys are read again once the project has followed the list.
    ListMoved,
    /// The batch was empty.
    Nothing,
}

/// One source of a chain, as `search/status` shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainEntry {
    pub id: String,
    pub kind: &'static str,
    /// `answering`, `down`, `held` (battery) or `no text` (a remote not allowed text).
    pub state: &'static str,
    pub why: Option<String>,
}

/// One fingerprint's chain of sources, in the order cache, lookup, embed, engine, built-in.
pub struct SourceChain {
    fp: Fingerprint,
    sources: Vec<Arc<dyn Source>>,
    sends: Arc<Sends>,
    setting: Option<Arc<AtomicBool>>,
    health: Chain,
    hold_local: bool,
    overriding: bool,
    why: Option<String>,
    /// The keys a source refused alone since the last [`take_skipped`](Self::take_skipped), and why.
    skipped: Vec<(KeyKind, [u8; 32], SkipReason)>,
}

/// The most texts of one batch that are held against a source's model when it answered no text of the user's: the
/// texts of a window of two, one bad one in each half.
const BAD_WITH_NO_ANSWER: usize = 2;

/// Why a source's failure on one text is: over the model's tokens when its error says so, else the text broke it.
fn reason_of(why: &str) -> SkipReason {
    if why.starts_with(super::engine::TOO_LONG) {
        SkipReason::TooLong
    } else {
        SkipReason::Poison
    }
}

/// What a source did with a batch, split when it failed.
struct Split {
    /// The vectors of the items it answered, by their place in the batch.
    good: Vec<(usize, Vec<f32>)>,
    /// The items it refused alone, with why.
    bad: Vec<(usize, SkipReason)>,
    /// Why the source is down, when it answered a part and then no control text: the items in neither list are left.
    down: Option<String>,
}

impl Split {
    fn whole(good: Vec<Vec<f32>>) -> Split {
        Split {
            good: good.into_iter().enumerate().collect(),
            bad: Vec::new(),
            down: None,
        }
    }
}

impl SourceChain {
    /// The chain of FP over SOURCES, which are asked only while SENDS lets something out.
    pub fn new(fp: Fingerprint, sources: Vec<Arc<dyn Source>>, sends: Arc<Sends>) -> SourceChain {
        let mut c = SourceChain {
            fp,
            sources: Vec::new(),
            sends,
            setting: None,
            health: Chain::default(),
            hold_local: false,
            overriding: false,
            why: None,
            skipped: Vec::new(),
        };
        c.sync(sources);
        c
    }

    /// The gate that goes with each request of this chain ([`super::send`]).
    fn gate(&self) -> Gate {
        let gate = Gate::of_project(self.sends.clone());
        match &self.setting {
            Some(setting) => gate.also(setting.clone()),
            None => gate,
        }
    }

    /// The texts that are filled from now on are the history's: SETTING has to allow them too. None: the files'.
    pub fn set_setting(&mut self, setting: Option<Arc<AtomicBool>>) {
        self.setting = setting;
    }

    /// Whether a failure can be one of the gate: then it says nothing of the source or of a text.
    async fn still_may(&self) -> Result<(), NoVectors> {
        self.gate().may().await.map(drop).map_err(NoVectors::Held)
    }

    /// The chain's sources are SOURCES now; one already known keeps its backoff.
    pub fn sync(&mut self, sources: Vec<Arc<dyn Source>>) {
        let mut guarded: Vec<Arc<dyn Source>> = sources
            .into_iter()
            .map(|s| Arc::new(Guarded(s)) as Arc<dyn Source>)
            .collect();
        guarded.sort_by_key(|s| s.kind().rank());
        let ids: Vec<String> = guarded.iter().map(|s| s.id().to_owned()).collect();
        self.health.sync(&ids);
        self.sources = guarded;
    }

    pub fn fingerprint(&self) -> Fingerprint {
        self.fp
    }

    /// The built-in model's chain: its own fingerprint, filled only while the main chains idle.
    pub fn is_builtin(&self) -> bool {
        self.sources.iter().any(|s| s.kind() == SourceKind::Builtin)
    }

    /// The battery rule: HOLD_LOCAL keeps the local sources waiting, unless OVERRIDING (`index now`).
    pub fn set_gates(&mut self, hold_local: bool, overriding: bool) {
        self.hold_local = hold_local;
        self.overriding = overriding;
        // a dropped history step leaves none behind
        self.setting = None;
    }

    /// Why the last fill ended with keys left.
    pub fn why(&self) -> Option<&str> {
        self.why.as_deref()
    }

    /// The keys the fills since the last call found a source refusing alone (to record as skipped, by whoever holds
    /// the store), and why.
    pub fn take_skipped(&mut self) -> Vec<(KeyKind, [u8; 32], SkipReason)> {
        std::mem::take(&mut self.skipped)
    }

    /// Whether S answers a short fixed text now: it is up, and a failure can be a text's.
    async fn control_answers(&self, s: &Arc<dyn Source>) -> bool {
        // no two alike: a server that has the text's vector answers it with no model running
        static SENT: AtomicU64 = AtomicU64::new(0);
        let n = SENT.fetch_add(1, Ordering::Relaxed);
        let text = format!("control {} {n}", wall_ms());
        let control = [(KeyKind::Chunk, hrafn::chunk_key(&text), text)];
        let answer = s.control(&control, self.overriding, &self.gate()).await;
        answer.is_ok_and(|v| v.len() == 1)
    }

    /// BATCH to S, cut in halves while it fails (F6): one text a source breaks on is that text's failure, and the others
    /// are filled by the same source. Both halves of a cut that fail before it answered anything in this batch can be a
    /// bad text in each, or a source that is down: the control text says which. The source has failed (an error, the
    /// caller marks it down) when it does not answer it, or when more than [`BAD_WITH_NO_ANSWER`] texts of the batch
    /// fail alone and no text of the user is answered. A half that fails because a text is over the model's tokens is
    /// never the source's failure; a failure that is known to be no text's ([`Failed`]) is the source's at once.
    ///
    /// A text is held against the model (poison) only on this proof, in this order: the source answers a control text,
    /// and the text, sent alone once more, fails again. The source may end at it then; its restart says whether it is
    /// down. A source that does not answer the control records nothing. At most one control text for each batch.
    ///
    /// Each request asks [`Sends`] first: a long batch can be cut many times, and the list can move meanwhile.
    async fn embed_split(&self, s: &Arc<dyn Source>, batch: &[Item]) -> Result<Split, NoVectors> {
        let miscounted =
            |got: usize, of: usize| Err(NoVectors::Source(format!("{got} vectors for {of} texts")));
        let gate = self.gate();
        let first = match s.embed_marked(batch, self.overriding, &gate).await {
            Ok(v) if v.len() == batch.len() => {
                return Ok(Split::whole(v));
            }
            Ok(v) => return miscounted(v.len(), batch.len()),
            Err(f) if f.not_the_text => return Err(NoVectors::Source(f.error.0)),
            Err(f) => {
                self.still_may().await?;
                f.error.0
            }
        };
        let (mut good, mut bad) = (Vec::new(), Vec::new());
        let mut answered = false;
        // the control text's answer, asked once for the batch
        let mut control: Option<bool> = None;
        let mut pending: Vec<(usize, usize, String)> = vec![(0, batch.len(), first.clone())];
        while let Some((a, b, why)) = pending.pop() {
            if b - a == 1 {
                bad.push((a, reason_of(&why)));
                let broke = bad.iter().filter(|(_, why)| *why == SkipReason::Poison);
                if !answered && broke.count() > BAD_WITH_NO_ANSWER {
                    return Err(NoVectors::Source(first));
                }
                continue;
            }
            let mid = a + (b - a) / 2;
            let mut failed = Vec::new();
            for (x, y) in [(a, mid), (mid, b)] {
                // no fault of these texts: written down as one, they would never get a vector
                match s.embed_marked(&batch[x..y], self.overriding, &gate).await {
                    Ok(v) if v.len() == y - x => {
                        answered = true;
                        good.extend(v.into_iter().enumerate().map(|(i, v)| (x + i, v)));
                    }
                    Ok(v) => return miscounted(v.len(), y - x),
                    // no fault of these texts: written down as one, they would never get a vector
                    Err(f) if f.not_the_text => return Err(NoVectors::Source(f.error.0)),
                    Err(f) => {
                        self.still_may().await?;
                        failed.push((x, y, f.error.0));
                    }
                }
            }
            let texts = failed
                .iter()
                .all(|(_, _, w)| reason_of(w) == SkipReason::TooLong);
            if failed.len() == 2 && !answered && !texts && control.is_none() {
                let answers = self.control_answers(s).await;
                self.still_may().await?;
                if !answers {
                    return Err(NoVectors::Source(first));
                }
                control = Some(answers);
            }
            pending.extend(failed);
        }
        let mut down = None;
        if bad.iter().any(|(_, why)| *why == SkipReason::Poison) {
            let answers = match control {
                Some(answers) => answers,
                None => self.control_answers(s).await,
            };
            self.still_may().await?;
            if answers {
                let mut proved = Vec::new();
                for (i, why) in bad {
                    if why != SkipReason::Poison {
                        proved.push((i, why));
                        continue;
                    }
                    match s.embed_marked(&batch[i..=i], self.overriding, &gate).await {
                        Ok(v) if v.len() == 1 => good.extend(v.into_iter().map(|v| (i, v))),
                        Ok(v) => return miscounted(v.len(), 1),
                        Err(f) if f.not_the_text => return Err(NoVectors::Source(f.error.0)),
                        Err(f) => {
                            self.still_may().await?;
                            proved.push((i, reason_of(&f.error.0)));
                        }
                    }
                }
                bad = proved;
            } else {
                bad.retain(|(_, why)| *why != SkipReason::Poison);
                if good.is_empty() && bad.is_empty() {
                    return Err(NoVectors::Source(first));
                }
                down = Some(first);
            }
        }
        // in the batch's order, not in that of the cuts
        good.sort_by_key(|(i, _)| *i);
        bad.sort_by_key(|(i, _)| *i);
        Ok(Split { good, bad, down })
    }

    /// The most keys a request to the chain's embedders carries.
    pub fn batch(&self) -> usize {
        self.sources
            .iter()
            .filter(|s| s.may_send_text())
            .map(|s| s.max_batch())
            .max()
            .unwrap_or(REQUEST_KEYS as usize)
            .max(1)
    }

    fn due(&self, id: &str, now: Instant) -> bool {
        match self.health.entries().iter().find(|(m, _)| m == id) {
            Some((_, Health::Down { until, .. })) => until.passed(now),
            _ => true,
        }
    }

    /// Whether S may be asked at NOW: it states this fingerprint, its backoff is over, and the battery rule (unless
    /// IGNORING_HOLD) lets it run.
    fn eligible(&self, s: &Arc<dyn Source>, now: Instant, ignoring_hold: bool) -> bool {
        if s.identity().is_some_and(|i| i.fp != self.fp) || !self.due(s.id(), now) {
            return false;
        }
        ignoring_hold || self.overriding || !(self.hold_local && s.kind().local())
    }

    /// Whether some source could take a batch at NOW.
    pub fn ready(&self, now: Instant) -> bool {
        self.sources.iter().any(|s| {
            (s.kind() == SourceKind::Lookup || s.may_send_text()) && self.eligible(s, now, false)
        })
    }

    /// Whether only the battery rule keeps a source from taking a batch at NOW.
    pub fn blocked_by_hold(&self, now: Instant) -> bool {
        !self.ready(now)
            && self
                .sources
                .iter()
                .any(|s| s.kind().local() && s.may_send_text() && self.eligible(s, now, true))
    }

    /// How long until a down source is asked again (none: none is down).
    pub fn next_due(&self, now: Instant) -> Option<Duration> {
        self.health
            .entries()
            .iter()
            .filter_map(|(_, h)| match h {
                Health::Down { until, .. } => Some(until.remaining(now)),
                Health::Answering => None,
            })
            .min()
    }

    /// The cache and each source with its state, for `search/status`.
    pub fn status(&self) -> Vec<ChainEntry> {
        let mut out = vec![ChainEntry {
            id: "cache".into(),
            kind: SourceKind::Cache.name(),
            state: "answering",
            why: None,
        }];
        for s in &self.sources {
            let (state, why) = match self.health.entries().iter().find(|(m, _)| m == s.id()) {
                Some((_, Health::Down { why, .. })) => ("down", Some(why.clone())),
                _ if s.holding().is_some() => ("held", s.holding()),
                _ if self.hold_local && !self.overriding && s.kind().local() => ("held", None),
                _ if s.kind() != SourceKind::Lookup && !s.may_send_text() => ("no text", None),
                _ => ("answering", None),
            };
            out.push(ChainEntry {
                id: s.id().to_owned(),
                kind: s.kind().name(),
                state,
                why,
            });
        }
        out
    }

    fn failed(&mut self, id: &str, why: String, now: Instant) {
        if let Some(Change::Down { .. }) = self.health.fail(id, &why, now) {
            tracing::warn!("search: source {id} is down: {why}");
        }
        self.why = Some(format!("{id}: {why}"));
    }

    fn answered(&mut self, id: &str) {
        if let Some(Change::Up { .. }) = self.health.answered(id) {
            tracing::info!("search: source {id} answers again");
        }
    }

    /// A fill ends because nothing may leave the project now ([`Sends`]).
    fn list_moved(&mut self, held: Held) -> FillOutcome {
        self.why = Some(held.0);
        FillOutcome::ListMoved
    }

    /// What a fill of BATCH did, LEFT its keys not filled and REFUSED the chunk keys a source refused alone (out of LEFT,
    /// not filled).
    fn outcome(batch: &[Item], left: &[Item], refused: usize, from: String) -> FillOutcome {
        let chunks = |v: &[Item]| v.iter().filter(|(k, _, _)| *k == KeyKind::Chunk).count();
        if left.len() < batch.len() {
            FillOutcome::Filled {
                n: (chunks(batch) - chunks(left)).saturating_sub(refused),
                from,
            }
        } else if left.is_empty() {
            FillOutcome::Nothing
        } else {
            FillOutcome::AllDown
        }
    }

    /// Fills BATCH at NOW: the cache, the lookup sources, then the first embedder that answers; a source that fails is
    /// marked down and the same keys go to the next. Vectors are written to CACHE.
    pub async fn fill(&mut self, cache: &VectorCache, batch: &[Item], now: Instant) -> FillOutcome {
        self.why = None;
        let mut left: Vec<Item> = batch.to_vec();
        let mut from = String::new();
        let mut refused = 0usize;
        let keys_of = |left: &[Item], kind: KeyKind| -> Vec<[u8; 32]> {
            left.iter()
                .filter(|(k, _, _)| *k == kind)
                .map(|(_, key, _)| *key)
                .collect()
        };
        // 1. the cache: a vector that arrived since the keys were read
        for kind in [KeyKind::Chunk, KeyKind::Path] {
            let keys = keys_of(&left, kind);
            if keys.is_empty() {
                continue;
            }
            match cache.has(kind, &keys).await {
                Ok(has) => {
                    let hit: HashSet<[u8; 32]> = keys
                        .iter()
                        .zip(has)
                        .filter(|(_, h)| *h)
                        .map(|(k, _)| *k)
                        .collect();
                    if !hit.is_empty() {
                        left.retain(|(k, key, _)| !(*k == kind && hit.contains(key)));
                        from = "cache".into();
                    }
                }
                Err(e) => {
                    self.why = Some(e.to_string());
                    return Self::outcome(batch, &left, refused, from);
                }
            }
        }
        // 2. the lookup sources: keys only
        let lookups: Vec<Arc<dyn Source>> = self
            .sources
            .iter()
            .filter(|s| s.kind() == SourceKind::Lookup)
            .cloned()
            .collect();
        for s in lookups {
            if left.is_empty() {
                break;
            }
            if !self.eligible(&s, now, false) {
                continue;
            }
            let mut ok = true;
            for kind in [KeyKind::Chunk, KeyKind::Path] {
                let keys = keys_of(&left, kind);
                if keys.is_empty() {
                    continue;
                }
                // a key says which text a file has, to whoever has the same text
                match s.lookup(kind, &keys, &self.gate()).await {
                    Ok(rows) if rows.len() == keys.len() => {
                        let found: Vec<QuantRow> = rows.into_iter().flatten().collect();
                        if found.is_empty() {
                            continue;
                        }
                        if let Err(e) = cache.put_quantized(kind, &found).await {
                            self.why = Some(e.to_string());
                            return Self::outcome(batch, &left, refused, from);
                        }
                        let got: HashSet<[u8; 32]> = found.iter().map(|r| r.key).collect();
                        left.retain(|(k, key, _)| !(*k == kind && got.contains(key)));
                        from = s.id().to_owned();
                    }
                    Ok(rows) => {
                        let why = format!("{} rows for {} keys", rows.len(), keys.len());
                        self.failed(s.id(), why, now);
                        ok = false;
                        break;
                    }
                    Err(e) => {
                        if let Err(held) = self.gate().may().await {
                            return self.list_moved(held);
                        }
                        self.failed(s.id(), e.0, now);
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                self.answered(s.id());
            }
        }
        // 3. the first embedder that answers; its failure sends the same keys on
        let mut tried: HashSet<String> = HashSet::new();
        'embedders: while !left.is_empty() {
            let Some(s) = self
                .sources
                .iter()
                .find(|s| {
                    s.may_send_text() && !tried.contains(s.id()) && self.eligible(s, now, false)
                })
                .cloned()
            else {
                break;
            };
            tried.insert(s.id().to_owned());
            let Some(dims) = s.identity().map(|i| i.record.dims as usize) else {
                self.failed(s.id(), "has not stated its model yet".into(), now);
                continue;
            };
            while !left.is_empty() {
                let n = left.len().min(s.max_batch().max(1));
                match self.embed_split(&s, &left[..n]).await {
                    Ok(Split {
                        good: vectors,
                        bad: refusals,
                        down,
                    }) => {
                        // the fingerprint says how long a vector is: another length writes nothing of the batch
                        if let Some((_, v)) = vectors.iter().find(|(_, v)| v.len() != dims) {
                            let why = format!("{} dims, the fingerprint says {dims}", v.len());
                            self.failed(s.id(), why, now);
                            continue 'embedders;
                        }
                        for kind in [KeyKind::Chunk, KeyKind::Path] {
                            let rows: Vec<([u8; 32], Vec<f32>)> = vectors
                                .iter()
                                .filter(|(i, _)| left[*i].0 == kind)
                                .map(|(i, v)| (left[*i].1, v.clone()))
                                .collect();
                            if rows.is_empty() {
                                continue;
                            }
                            if let Err(e) = cache.put(kind, dims as u32, &rows).await {
                                // the cache failed, not the source: nothing is marked down
                                self.why = Some(e.to_string());
                                return Self::outcome(batch, &left, refused, from);
                            }
                        }
                        refused += refusals
                            .iter()
                            .filter(|(i, _)| left[*i].0 == KeyKind::Chunk)
                            .count();
                        self.skipped.extend(
                            refusals
                                .iter()
                                .map(|(i, why)| (left[*i].0, left[*i].1, *why)),
                        );
                        if !vectors.is_empty() {
                            from = s.id().to_owned();
                        }
                        // only what has a vector or a refusal is done: the rest goes to the next source
                        let done: HashSet<usize> = vectors
                            .iter()
                            .map(|(i, _)| *i)
                            .chain(refusals.iter().map(|(i, _)| *i))
                            .collect();
                        let mut at = 0..;
                        left.retain(|_| at.next().is_none_or(|i| i >= n || !done.contains(&i)));
                        match down {
                            Some(why) => {
                                self.failed(s.id(), why, now);
                                continue 'embedders;
                            }
                            None => self.answered(s.id()),
                        }
                    }
                    Err(NoVectors::Held(held)) => return self.list_moved(held),
                    Err(NoVectors::Source(why)) => {
                        // a request that the gate refused is no failure of the source
                        if let Err(held) = self.gate().may().await {
                            return self.list_moved(held);
                        }
                        self.failed(s.id(), why, now);
                        continue 'embedders;
                    }
                }
            }
        }
        Self::outcome(batch, &left, refused, from)
    }

    /// Fills a fresh edit's BATCH (Hrafn Task 36) as [`fill`](Self::fill) does, past the battery rule: an edit's few keys
    /// go on battery too (the local sources are asked as for `index now`); only the backlog waits. The chain's gates are
    /// as before after it; a caller that may drop the fill midway uses a chain of its own.
    pub async fn fill_fresh(
        &mut self,
        cache: &VectorCache,
        batch: &[Item],
        now: Instant,
    ) -> FillOutcome {
        let was = self.overriding;
        self.overriding = true;
        let out = self.fill(cache, batch, now).await;
        self.overriding = was;
        out
    }

    /// One step: while no source can take a batch, no store row is read (AllDown); else the next keys of OF that the
    /// CACHE lacks, from CURSOR, are read, counted in READS, and filled.
    pub async fn step(
        &mut self,
        of: &dyn Needs,
        cursor: &mut Cursor,
        cache: &VectorCache,
        now: Instant,
        reads: &mut usize,
    ) -> Result<FillOutcome, StoreError> {
        self.step_with(of, cursor, cache, now, reads, &|| {}).await
    }

    /// [`step`](Self::step), calling ON_WORK once keys are found and before they are filled (tier 2 is `Running`
    /// while a request is in flight).
    pub async fn step_with(
        &mut self,
        of: &dyn Needs,
        cursor: &mut Cursor,
        cache: &VectorCache,
        now: Instant,
        reads: &mut usize,
        on_work: &(dyn Fn() + Sync),
    ) -> Result<FillOutcome, StoreError> {
        if !self.ready(now) {
            cursor.restart();
            return Ok(FillOutcome::AllDown);
        }
        *reads += 1;
        let limit = self.batch() as u32;
        let keys = cursor.next(of, cache, limit, wall_ms()).await?;
        if keys.is_empty() {
            return Ok(FillOutcome::Nothing);
        }
        on_work();
        // the next window is read while this one is filled, so the engine never waits on the store
        let (out, next) = tokio::join!(
            self.fill(cache, &keys, now),
            cursor.look_ahead(of, cache, limit)
        );
        // (the refused keys are out of the next window too: it skips this batch's keys)
        self.record_skipped(of, cache).await?;
        match (&out, next) {
            (FillOutcome::Filled { .. }, Ok(next)) => cursor.keep(next, &keys),
            _ => cursor.restart(),
        }
        Ok(out)
    }

    /// The keys a source refused alone since the last call are the owner's to keep (`key_state`, for CACHE's
    /// fingerprint): every fill's caller that holds the owner calls this after it.
    pub async fn record_skipped(
        &mut self,
        of: &dyn Needs,
        cache: &VectorCache,
    ) -> Result<(), StoreError> {
        let refused = self.take_skipped();
        if refused.is_empty() {
            return Ok(());
        }
        of.refuse(cache.fp_hex(), &refused, wall_ms()).await
    }
}

/// The hub's wall clock in milliseconds (the times of `key_state`).
fn wall_ms() -> i64 {
    (crate::clock::wall_secs() * 1000.0) as i64
}

/// A chain with the cache its vectors go to, and its place in the files and in the history.
pub struct Slot {
    pub chain: SourceChain,
    pub cache: Arc<VectorCache>,
    pub files: Cursor,
    pub history: Cursor,
}

impl Slot {
    pub fn new(chain: SourceChain, cache: Arc<VectorCache>) -> Slot {
        Slot {
            chain,
            cache,
            files: Cursor::default(),
            history: Cursor::default(),
        }
    }

    /// Whether the cache's disk takes no more now. Its chain is not asked then, in the middle of a pass too: the pass ends,
    /// and tier 2 waits at its gates, which say why. Nothing waits here, so the user's pause or stop is heard at once.
    pub fn saturated(&self) -> bool {
        urdr::pressure::holds(&[self.cache.pressure()], true, crate::clock::now()).is_some()
    }
}

/// What one [`run_pass`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PassOutcome {
    /// Chunk vectors filled.
    pub chunks: usize,
    /// Something was filled: the next pass goes on at once.
    pub filled: bool,
    /// Nothing was filled and only the battery rule kept a local source from it.
    pub held: bool,
    /// Nothing was filled and every source of a chain with work is down (why).
    pub down: Option<String>,
    /// A cache's disk was saturated, and its chain was not asked ([`Slot::saturated`]).
    pub slow: bool,
    /// The deny-list moved under a chain with work ([`FillOutcome::ListMoved`]): the pass ended there.
    pub list_moved: bool,
}

/// One pass over SLOTS at NOW: the main fingerprints' chains step; the built-in model's chain steps only when no main
/// chain filled anything (MP-15), so it never holds the main source back.
pub async fn run_pass(
    slots: &mut [Slot],
    store: &CodeStore,
    order: &[String],
    now: Instant,
    reads: &mut usize,
) -> Result<PassOutcome, StoreError> {
    run_pass_with(slots, store, order, now, reads, &|| {}).await
}

/// [`run_pass`], calling ON_WORK before each chain's request.
pub async fn run_pass_with(
    slots: &mut [Slot],
    store: &CodeStore,
    order: &[String],
    now: Instant,
    reads: &mut usize,
    on_work: &(dyn Fn() + Sync),
) -> Result<PassOutcome, StoreError> {
    let mut out = PassOutcome::default();
    let (mut held, mut down) = (false, None);
    for builtin in [false, true] {
        if builtin && out.filled {
            break;
        }
        for slot in slots.iter_mut().filter(|s| s.chain.is_builtin() == builtin) {
            if slot.saturated() {
                out.slow = true;
                continue;
            }
            let files = Files { store, order };
            match slot
                .chain
                .step_with(&files, &mut slot.files, &slot.cache, now, reads, on_work)
                .await?
            {
                FillOutcome::Filled { n, .. } => {
                    out.filled = true;
                    out.chunks += n;
                }
                FillOutcome::AllDown => {
                    if slot.chain.blocked_by_hold(now) {
                        held = true;
                    } else if down.is_none() {
                        down = Some(slot.chain.why().unwrap_or("no source answers").to_owned());
                    }
                }
                FillOutcome::ListMoved => {
                    out.list_moved = true;
                    return Ok(out);
                }
                FillOutcome::Nothing => {}
            }
        }
    }
    if !out.filled {
        out.held = held;
        out.down = down;
    }
    Ok(out)
}

/// Adapts a [`DocEmbedder`] (a TEI or Ollama provider, or the built-in worker) to a [`Source`].
pub struct DocSource {
    inner: Arc<dyn DocEmbedder>,
    id: String,
    kind: SourceKind,
    trusted: bool,
}

impl DocSource {
    pub fn new(inner: Arc<dyn DocEmbedder>) -> DocSource {
        DocSource {
            id: inner.source_id(),
            kind: inner.source_kind(),
            trusted: inner.trusted(),
            inner,
        }
    }
}

impl Source for DocSource {
    fn id(&self) -> &str {
        &self.id
    }
    fn kind(&self) -> SourceKind {
        self.kind
    }
    fn identity(&self) -> Option<Identity> {
        self.inner.identity()
    }
    fn may_send_text(&self) -> bool {
        match self.kind {
            SourceKind::Embed => self.trusted,
            SourceKind::LocalEngine | SourceKind::Builtin => true,
            SourceKind::Lookup | SourceKind::Cache => false,
        }
    }
    /// Eight keys a request, as before the chain (the built-in model's batch; a server's number comes with Wave 9).
    fn max_batch(&self) -> usize {
        self.inner.max_batch()
    }
    fn lookup<'a>(
        &'a self,
        _kind: KeyKind,
        _keys: &'a [[u8; 32]],
        _gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Option<QuantRow>>, EmbedError>> {
        Box::pin(async { Err(EmbedError("an embedder answers no lookups".into())) })
    }
    fn embed<'a>(
        &'a self,
        items: &'a [Item],
        overriding: bool,
        gate: &'a Gate,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, EmbedError>> {
        Box::pin(async move {
            let texts: Vec<String> = items.iter().map(|(_, _, t)| t.clone()).collect();
            self.inner.embed_docs(&texts, overriding, gate).await
        })
    }
    fn probe(&self) -> BoxFuture<'_, Result<Identity, EmbedError>> {
        self.inner.probe()
    }
    fn holding(&self) -> Option<String> {
        self.inner.holding()
    }
}

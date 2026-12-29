//! A query's fresh step: the keys of the files edited since their last index, embedded before the vector list is read
//! ([`Project::embed_dirty`]), and what it says when it leaves some without a vector (a source that is down, the limit).

use super::*;

/// What a query's fresh step did ([`Project::embed_dirty`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FreshEmbed {
    /// Keys of the dirty set embedded and written to the cache.
    pub embedded: usize,
    /// Keys of the dirty set still without a vector (tier 2 fills them).
    pub left: usize,
    /// Why some are left: none when none are.
    pub why: Option<FreshWhy>,
}

/// Why a query's fresh step left keys without a vector.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FreshWhy {
    /// No source of the cache's model answered: the last reason (a probe's error, or that none answered in time).
    SourceDown(String),
    /// The time limit ran out first.
    Timeout,
    /// Nothing may be sent under the deny-list as it is ([`Wait::DenyList`]).
    DenyList,
}

/// The chunk keys of ITEMS.
fn chunks(items: &[Item]) -> usize {
    items
        .iter()
        .filter(|(k, _, _)| *k == hrafn::KeyKind::Chunk)
        .count()
}

/// What a fresh step has done so far, for the question that started it.
#[derive(Default)]
struct Progress {
    embedded: usize,
    why: Option<FreshWhy>,
}

/// The fresh step over ITEMS, in the batches of CHAIN, to its end: a question's limit decides how long the question
/// waits, never whether a request that was sent finishes. What it embeds is in CACHE for every later question (a key
/// that has its vector is no longer fresh, so none is sent again). It is the one step of its cache (`fresh_flights`)
/// until it ends.
async fn flight(
    inner: Arc<Inner>,
    cache: Arc<VectorCache>,
    mut chain: SourceChain,
    items: Vec<Item>,
    down: Option<String>,
    progress: Arc<Mutex<Progress>>,
    done: watch::Sender<bool>,
) {
    let batch = chain.batch();
    for part in items.chunks(batch) {
        let filled = chain.fill(&cache, part, clock::now()).await;
        let files = hrafn::work::Files {
            store: &inner.store,
            order: &[],
        };
        if let Err(e) = chain.record_skipped(&files, &cache).await {
            tracing::warn!("search: a fresh step could not record its skipped keys: {e}");
            break;
        }
        match filled {
            FillOutcome::Filled { n, .. } => {
                // the counts are of chunks: a part's path keys are not
                saman::lock(&progress).embedded += n.min(chunks(part));
            }
            FillOutcome::AllDown => {
                saman::lock(&progress).why =
                    Some(FreshWhy::SourceDown(down.unwrap_or_else(|| {
                        "every source is down, held or not due".to_string()
                    })));
                break;
            }
            // these texts were read under the list before: the next question reads them again
            FillOutcome::ListMoved => {
                saman::lock(&progress).why = Some(FreshWhy::DenyList);
                break;
            }
            FillOutcome::Nothing => break,
        }
    }
    saman::lock(&inner.fresh_flights).remove(cache.fp_hex());
    done.send_replace(true);
}

impl Project {
    /// Before a query's vector list (Hrafn Task 34): the keys CACHE lacks of the files edited since their last index
    /// (the dirty set), embedded by CACHE's chain, the question waiting for it within WITHIN; what does not fit is left
    /// to tier 2 and counted.
    ///
    /// The chain is one of its own over the sources that state CACHE's fingerprint, past the battery rule (a fresh
    /// edit's few keys go on battery too). The step is bounded in keys ([`FRESH_QUERY_KEYS`]: a worktree that differs
    /// from the base in thousands of files is tier 2's) and runs as a task of the project, so a request in flight when
    /// the question gives up is not dropped: it ends and its vectors are kept. One step runs for a cache at a time: a
    /// question that finds one waits for it, and starts none.
    pub async fn embed_dirty(
        &self,
        cache: &Arc<VectorCache>,
        within: Duration,
    ) -> Result<FreshEmbed, ProjectError> {
        let paths = self.inner.fresh_paths(cache).await?;
        if paths.is_empty() {
            return Ok(FreshEmbed::default());
        }
        let deadline = clock::now() + within;
        let mut items = self.inner.fresh_items(cache, &paths).await?;
        let mut out = FreshEmbed {
            embedded: 0,
            left: chunks(&items),
            why: None,
        };
        if items.is_empty() {
            return Ok(out);
        }
        let key = cache.fp_hex().to_string();
        // a step of this cache runs: this question waits for it
        let running = saman::lock(&self.inner.fresh_flights).get(&key).cloned();
        let (mut wait, progress) = match running {
            Some(rx) => (rx, None),
            None => match self.begin_fresh(cache, &mut items, deadline).await? {
                Ok(started) => started,
                Err(why) => {
                    out.why = Some(why);
                    return Ok(out);
                }
            },
        };
        let rest = deadline.saturating_duration_since(clock::now());
        // the wait is only a bound: the step's own flag says whether it ended
        match clock::timeout(rest, wait.wait_for(|d| *d)).await {
            Ok(_) | Err(_) => {}
        }
        let ended = *wait.borrow();
        if let Some(p) = &progress {
            let p = saman::lock(p);
            out.embedded = p.embedded;
            out.left = out.left.saturating_sub(p.embedded);
            out.why = p.why.clone();
        } else if ended {
            // another question's step ended: what it filled is not left
            let now = self.inner.fresh_items(cache, &paths).await?;
            out.left = chunks(&now);
        }
        if !ended && out.left > 0 && out.why.is_none() {
            out.why = Some(FreshWhy::Timeout);
        }
        // nothing is left (only path keys were dirty): no reason is owed
        if out.left == 0 {
            out.why = None;
        }
        Ok(out)
    }

    /// The step of CACHE over the first [`FRESH_QUERY_KEYS`] of ITEMS, started as a task of the project: its receiver
    /// (true at its end) and what it has done. The reason why none can start (no source states the model now) otherwise.
    async fn begin_fresh(
        &self,
        cache: &Arc<VectorCache>,
        items: &mut Vec<Item>,
        deadline: stund::Instant,
    ) -> Result<Result<(watch::Receiver<bool>, Option<Arc<Mutex<Progress>>>), FreshWhy>, ProjectError>
    {
        if self.inner.deny_bypassed() {
            return Ok(Err(FreshWhy::DenyList));
        }
        let mut sources = Vec::new();
        let mut fp = None;
        // the last probe that failed: a source that is down is a reason, never just skipped
        let mut down: Option<String> = None;
        for s in self.inner.sources() {
            // a probe is within the limit too: a server that does not answer never holds the query
            let rest = deadline.saturating_duration_since(clock::now());
            let id = match s.identity() {
                Some(id) => id,
                // timer: deadline — the query's own limit; a source that does not answer never holds the query
                None => match clock::timeout(rest, s.probe()).await {
                    Ok(Ok(id)) => id,
                    Ok(Err(e)) => {
                        down = Some(format!("{}: {}", s.id(), e.0));
                        continue;
                    }
                    Err(_) => {
                        down = Some(format!("{}: no answer within the limit", s.id()));
                        continue;
                    }
                },
            };
            if id.fp.hex() == cache.fp_hex() {
                fp = Some(id.fp);
                sources.push(s);
            }
        }
        let Some(fp) = fp else {
            return Ok(Err(FreshWhy::SourceDown(down.unwrap_or_else(|| {
                "no source states this model now".to_string()
            }))));
        };
        let mut chain = SourceChain::new(fp, sources, self.inner.sends.clone());
        chain.set_gates(false, true);
        let (done, ends) = watch::channel(false);
        {
            // the step of this cache is the first one registered: a question that came in while this one probed has it
            let mut flights = saman::lock(&self.inner.fresh_flights);
            if let Some(running) = flights.get(cache.fp_hex()) {
                return Ok(Ok((running.clone(), None)));
            }
            flights.insert(cache.fp_hex().to_string(), ends.clone());
        }
        items.truncate(FRESH_QUERY_KEYS);
        let progress = Arc::new(Mutex::new(Progress::default()));
        let task = flight(
            self.inner.clone(),
            cache.clone(),
            chain,
            std::mem::take(items),
            down,
            progress.clone(),
            done,
        );
        let caller = format!("overlay {}", self.inner.id);
        self.own_task(clock::spawn(
            "search:fresh",
            super::super::engine::as_caller(caller, task),
        ));
        Ok(Ok((ends, Some(progress))))
    }
}

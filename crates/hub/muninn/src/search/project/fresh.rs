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
}

impl Project {
    /// Before a query's vector list (Hrafn Task 34): the keys CACHE lacks of the files edited since their last index
    /// (the dirty set), embedded by CACHE's chain within WITHIN; what does not fit is left to tier 2 and counted.
    ///
    /// The chain is one of its own over the sources that state CACHE's fingerprint, past the battery rule (a fresh
    /// edit's few keys go on battery too); a request still in flight at the limit is dropped, and its keys counted left.
    pub async fn embed_dirty(
        &self,
        cache: &VectorCache,
        within: Duration,
    ) -> Result<FreshEmbed, ProjectError> {
        let paths = self.inner.fresh_paths(cache).await?;
        if paths.is_empty() {
            return Ok(FreshEmbed::default());
        }
        let deadline = clock::now() + within;
        let items = self.inner.fresh_items(cache, &paths).await?;
        let chunks = |items: &[Item]| {
            items
                .iter()
                .filter(|(k, _, _)| *k == hrafn::KeyKind::Chunk)
                .count()
        };
        let mut out = FreshEmbed {
            embedded: 0,
            left: chunks(&items),
            why: None,
        };
        if items.is_empty() {
            return Ok(out);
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
            out.why =
                Some(FreshWhy::SourceDown(down.unwrap_or_else(|| {
                    "no source states this model now".to_string()
                })));
            return Ok(out);
        };
        let mut chain = SourceChain::new(fp, sources);
        chain.set_gates(false, true);
        let batch = chain.batch();
        for part in items.chunks(batch) {
            let rest = deadline.saturating_duration_since(clock::now());
            if rest.is_zero() {
                out.why = Some(FreshWhy::Timeout);
                break;
            }
            let filled = clock::timeout(rest, chain.fill(cache, part, clock::now())).await;
            chain.record_skipped(&self.inner.store, cache).await?;
            match filled {
                Ok(FillOutcome::Filled { n, .. }) => {
                    // the counts are of chunks: a part's path keys are not
                    let n = n.min(chunks(part));
                    out.embedded += n;
                    out.left = out.left.saturating_sub(n);
                }
                Ok(FillOutcome::AllDown) => {
                    out.why = Some(FreshWhy::SourceDown(down.unwrap_or_else(|| {
                        "every source is down, held or not due".to_string()
                    })));
                    break;
                }
                Ok(FillOutcome::Nothing) => break,
                Err(_) => {
                    out.why = Some(FreshWhy::Timeout);
                    break;
                }
            }
        }
        // nothing is left (only path keys were dirty): no reason is owed
        if out.left == 0 {
            out.why = None;
        }
        // fresh is per cache: what this one now has is no longer fresh for it, and still is for the others
        Ok(out)
    }
}

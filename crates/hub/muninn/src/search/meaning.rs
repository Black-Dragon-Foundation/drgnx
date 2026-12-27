//! Meaning search over the texts that are not on disk (MCP plan §0 point 10): the one owner of the overlay texts'
//! vectors in memory and of the steps that make them.
//!
//! A query [ranks](Meaning::rank) with the vectors that the shared cache and this memory have, and waits for none. What
//! is missing goes to one [step](Meaning::queue) for each project, which embeds it in small batches through the engine's
//! document requests: the engine answers a query's own request before them. A vector goes when no overlay path wants it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use hrafn::aside::{Asides, Body, Source};
use hrafn::cache::{QuantRow, VectorCache};
use hrafn::chunk::ParserSet;
use hrafn::{KeyKind, StoreError, TokenCount};
use hrafn_embed::fingerprint::Fingerprint;

use super::DocEmbedder;
use super::mem_rank::{Plan, Text, plan};
use super::mem_vectors::{Key, MemVectors, Owner, Put};
use super::send::Gate;

/// The most bytes of overlay vectors the hub holds.
pub const MEMORY_LIMIT: usize = 64 * 1024 * 1024;

/// The chunks in one request of a step: small, so the engine's holds act between requests.
const BATCH: usize = 8;

/// The model of this machine that ranks a query, and how its texts are cut.
pub struct By<'a> {
    pub fp: Fingerprint,
    pub set: &'a Arc<ParserSet>,
    pub counter: Option<&'a dyn TokenCount>,
    pub cache: &'a VectorCache,
}

/// The chunks a step still has to embed, by project and model. A step runs exactly while its entry is here.
type Queues = HashMap<(PathBuf, Fingerprint), VecDeque<(Key, String)>>;

#[derive(Debug)]
struct State {
    vectors: MemVectors,
    queues: Queues,
}

/// The vectors and the steps.
#[derive(Debug)]
pub struct Meaning {
    state: Mutex<State>,
}

/// The entry of a step in the queues: it goes when the step ends, also when the step is dropped before its end.
struct Entry {
    of: Arc<Meaning>,
    at: (PathBuf, Fingerprint),
    ended: bool,
}

impl Drop for Entry {
    fn drop(&mut self) {
        if !self.ended {
            saman::lock(&self.of.state).queues.remove(&self.at);
        }
    }
}

impl Meaning {
    pub fn new(limit: usize) -> Meaning {
        Meaning {
            state: Mutex::new(State {
                vectors: MemVectors::new(limit),
                queues: Queues::new(),
            }),
        }
    }

    /// What a ranked query takes from OWNER's ASIDES; BY: none when the query has no vectors of a model of this
    /// machine, and then no text is read for them.
    pub async fn rank(
        &self,
        owner: &Owner,
        asides: &Asides,
        by: Option<By<'_>>,
    ) -> Result<Plan, StoreError> {
        let mut texts = Vec::new();
        for a in asides.iter() {
            let text = match (&a.body, a.source, &by) {
                (Body::Gone, _, _) => Text::Gone,
                (Body::Text(bytes), Source::Overlay, Some(by)) => {
                    match hrafn::index::unstored_chunks(by.set, &a.path, bytes, by.counter).await {
                        Ok(chunks) => Text::Overlay(chunks),
                        // no text goes to the tokenizer now: the question is answered, this file with no vector
                        Err(StoreError::Held(_)) => Text::Unsaved,
                        Err(e) => return Err(e),
                    }
                }
                // the editor's unsaved text gets no vector
                (Body::Text(_), _, _) => Text::Unsaved,
            };
            texts.push((a.path.clone(), text));
        }
        let Some(by) = by else {
            return Ok(plan(texts, |_| None));
        };
        let keys: Vec<Key> = texts
            .iter()
            .flat_map(|(_, t)| match t {
                Text::Overlay(chunks) => chunks.as_slice(),
                _ => &[],
            })
            .map(|c| c.key)
            .collect();
        let cached: HashMap<Key, QuantRow> = by
            .cache
            .get(KeyKind::Chunk, &keys)
            .await?
            .into_iter()
            .map(|row| (row.key, row))
            .collect();
        let mut state = saman::lock(&self.state);
        let held: HashSet<&str> = texts.iter().map(|(p, _)| p.as_str()).collect();
        state
            .vectors
            .retain(|o, path| o != owner || held.contains(path));
        for (path, text) in &texts {
            let wanted: Vec<Key> = match text {
                Text::Overlay(chunks) => chunks
                    .iter()
                    .map(|c| c.key)
                    .filter(|k| !cached.contains_key(k))
                    .collect(),
                _ => Vec::new(),
            };
            state.vectors.want(owner, path, by.fp, &wanted);
        }
        let mut out = plan(texts, |k| {
            cached
                .get(k)
                .or_else(|| state.vectors.get(by.fp, k))
                .cloned()
        });
        // at the limit the file is named, and the engine is not asked for what cannot be kept
        if state.vectors.full() {
            out.missing.clear();
        }
        Ok(out)
    }

    /// Queues MISSING (the chunks of PROJECT that have no vector of FP). A step to run when none runs for them.
    pub fn queue(
        self: &Arc<Self>,
        project: &Path,
        fp: Fingerprint,
        missing: Vec<(Key, String)>,
        embed: Arc<dyn DocEmbedder>,
        gate: Gate,
    ) -> Option<impl Future<Output = ()> + Send + use<>> {
        if missing.is_empty() {
            return None;
        }
        let at = (project.to_owned(), fp);
        let mut state = saman::lock(&self.state);
        let new = !state.queues.contains_key(&at);
        let queue = state.queues.entry(at.clone()).or_default();
        let mut queued: HashSet<Key> = queue.iter().map(|(k, _)| *k).collect();
        queue.extend(missing.into_iter().filter(|(k, _)| queued.insert(*k)));
        drop(state);
        new.then(|| {
            let entry = Entry {
                of: self.clone(),
                at,
                ended: false,
            };
            step(entry, embed, gate)
        })
    }

    /// The overlays that hold or want a vector.
    pub fn owners(&self) -> Vec<Owner> {
        saman::lock(&self.state).vectors.owners()
    }

    /// Keeps only what KEEP holds for.
    pub fn retain(&self, keep: impl Fn(&Owner, &str) -> bool) {
        saman::lock(&self.state).vectors.retain(keep);
    }

    /// The bytes of the vectors held.
    pub fn used(&self) -> usize {
        saman::lock(&self.state).vectors.used()
    }
}

/// Embeds ENTRY's queue, batch by batch, until nothing is left that an overlay wants.
async fn step(mut entry: Entry, embed: Arc<dyn DocEmbedder>, gate: Gate) {
    let fp = entry.at.1;
    loop {
        let batch: Vec<(Key, String)> = {
            let mut state = saman::lock(&entry.of.state);
            let State { vectors, queues } = &mut *state;
            let mut batch = Vec::new();
            if let Some(queue) = queues.get_mut(&entry.at) {
                while batch.len() < BATCH {
                    let Some((key, text)) = queue.pop_front() else {
                        break;
                    };
                    if vectors.wanted(fp, &key) && vectors.get(fp, &key).is_none() {
                        batch.push((key, text));
                    }
                }
            }
            if batch.is_empty() {
                // under the same lock as the look, so that a query's new chunks start a step of their own
                queues.remove(&entry.at);
                entry.ended = true;
                return;
            }
            batch
        };
        let (keys, texts): (Vec<Key>, Vec<String>) = batch.into_iter().unzip();
        let vectors = match embed.embed_docs(&texts, false, &gate).await {
            Ok(v) => v,
            Err(e) => {
                // the next query queues them again
                tracing::debug!("search: the overlay texts got no vectors: {}", e.0);
                return;
            }
        };
        let mut state = saman::lock(&entry.of.state);
        for (key, v) in keys.into_iter().zip(vectors) {
            if state.vectors.put(fp, hrafn::cache::quant_row(key, &v)) == Put::Full {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests;

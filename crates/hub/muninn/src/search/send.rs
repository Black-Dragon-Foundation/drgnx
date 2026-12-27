//! What a text needs to leave the hub: a [`Permit`], which only a [`Gate`] makes and one request uses up.
//!
//! - **One rule.** Every request that carries text, or the keys of texts, asks its gate directly before it is written
//!   to its peer: the engine's `/v1/embeddings`, `/tokenize` and `/v1/rerank`, a vector server's `/v1/lookup` and
//!   `/v1/embed`, an embedding provider's request, the built-in model's line. Whoever holds a request that waits (the
//!   engine's queue, a GPU hold, a restart, a connect, a model's load) asks after the wait, never before it.
//! - **The gate travels with the text** as an argument. No task-local holds it: a send that forgot to set one would go
//!   out with no look.
//! - **Text of a project's files** has the project's gate ([`Gate::of_project`]): its deny-list, and for the history
//!   also the setting `search.history-vectors`.
//! - **Every other text** names its reason ([`NotOfFiles`]). `search::send::tests` counts each use in the source and
//!   fails on a new one.
//!
//! The last look is the one [`Gate::may`] makes. After it the request is written at once; what the peer does with a text
//! that it has is not the hub's to stop.

use super::sources::Sends;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Why a text that is no project file's text may leave with no look at a project's deny-list. A new variant, and a new
/// use of one, needs its reason here and its line in the test's table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotOfFiles {
    /// What a user or an agent asks. It is their own words, typed now.
    Question,
    /// A fixed text of the product: the engine's self-check, a provider's probe and ping, the reranker's install check.
    Fixed,
    /// The texts `drgnx embed serve` receives. The sender asked its own list before it sent them; this machine has the
    /// text and no path, so no list of its own can judge it.
    Served,
    /// **An open gap, not a reason** (task search-sends owns it). Work records and memory notes go by the urdr
    /// `Embedder` trait, which carries no gate. The hub's indexer (`crate::embed`) judges each record by its source's path
    /// and looks once before it asks; a batch that then waits (the search process, the engine's queue) is not asked about
    /// again, so a list that changes during that wait does not stop it.
    Records,
    /// `drgnx search eval`, run by hand over a corpus that its caller names.
    Eval,
}

/// Nothing may leave now, and why. It is no fault of the peer or of the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held(pub String);

/// The leave of one request to carry its text out. Only [`Gate::may`] makes one; the function that writes the request
/// takes it by value.
#[must_use]
pub struct Permit(());

/// What a text's sender asks before each request. Cheap to clone: it goes with the text through every queue.
#[derive(Clone)]
pub struct Gate(Kind);

#[derive(Clone)]
enum Kind {
    Project {
        sends: Arc<Sends>,
        /// `search.history-vectors`, for the history's texts.
        setting: Option<Arc<AtomicBool>>,
    },
    NotOfFiles(NotOfFiles),
}

impl Gate {
    /// The gate of the texts of the project whose rows hold to SENDS' list.
    pub fn of_project(sends: Arc<Sends>) -> Gate {
        Gate(Kind::Project {
            sends,
            setting: None,
        })
    }

    /// This gate for the history's texts, which SETTING also has to allow.
    pub fn also(self, setting: Arc<AtomicBool>) -> Gate {
        match self.0 {
            Kind::Project { sends, .. } => Gate(Kind::Project {
                sends,
                setting: Some(setting),
            }),
            other => Gate(other),
        }
    }

    pub fn not_of_files(why: NotOfFiles) -> Gate {
        Gate(Kind::NotOfFiles(why))
    }

    /// A permit for one request, by a look made now. Ask it after every wait, directly before the write.
    pub async fn may(&self) -> Result<Permit, Held> {
        if let Kind::Project { sends, setting } = &self.0 {
            if setting.as_ref().is_some_and(|s| !s.load(Ordering::Acquire)) {
                return Err(Held("`search.history-vectors` is off".to_owned()));
            }
            sends.may().await?;
        }
        Ok(Permit(()))
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    /// Every use of [`super::NotOfFiles`] in a hub crate's source, per file. A new one is a send with no look at any
    /// list: give its reason at the variant first, then count it here.
    const USES: &[(&str, &str, usize)] = &[
        ("muninn/src/embed.rs", "Fixed", 2),
        ("muninn/src/embed.rs", "Question", 1),
        ("muninn/src/embed.rs", "Records", 1),
        ("muninn/src/embed_direct.rs", "Eval", 1),
        ("muninn/src/embed_serve.rs", "Served", 1),
        ("muninn/src/eval_cli.rs", "Eval", 1),
        ("muninn/src/search/engine.rs", "Fixed", 3),
        ("muninn/src/search/engine.rs", "Question", 1),
        ("muninn/src/search/engine.rs", "Records", 1),
        ("muninn/src/search/engine/reranker.rs", "Fixed", 1),
        ("muninn/src/search/engine_pool.rs", "Records", 1),
        ("muninn/src/search/worker.rs", "Question", 1),
        ("muninn/src/search/worker.rs", "Records", 1),
    ];

    fn sources(b: &saman::Blocking, dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in eitri::fs::read_dir(b, dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if path.is_dir() {
                sources(b, &path, out);
            } else if name.ends_with(".rs") && !name.ends_with("tests.rs") {
                out.push(path);
            }
        }
    }

    #[test]
    fn every_send_that_is_not_of_files_is_counted() {
        saman::entry(|b| {
            let hub = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
            let mut files = Vec::new();
            for krate in eitri::fs::read_dir(b, &hub).unwrap() {
                let src = krate.unwrap().path().join("src");
                if src.is_dir() {
                    sources(b, &src, &mut files);
                }
            }
            assert!(files.len() > 100, "the source was not read");
            let mut found = Vec::new();
            for file in files {
                let at = file.strip_prefix(&hub).unwrap().display().to_string();
                // this file defines it
                if at == "muninn/src/search/send.rs" {
                    continue;
                }
                let text = eitri::fs::read_to_string(b, &file).unwrap();
                for why in ["Question", "Fixed", "Served", "Records", "Eval"] {
                    let n = text.matches(&format!("NotOfFiles::{why}")).count();
                    if n > 0 {
                        found.push((at.clone(), why, n));
                    }
                }
            }
            found.sort();
            let mut uses: Vec<(String, &str, usize)> = USES
                .iter()
                .map(|(at, why, n)| (at.to_string(), *why, *n))
                .collect();
            uses.sort();
            assert_eq!(found, uses);
        })
        .unwrap();
    }
}

//! The texts of the last answers ([`crate::host::texts`]), so that a question does not get a text again that did not change.
//!
//! A text is found by the hash of its bytes only, and which texts a path has is asked anew for each question: what is kept
//! here can be missing, never old. Each asker keeps the texts of its last answer, and all of them no more than a limit: a
//! text that is larger than the limit is searched as every other one, and never kept.
//!
//! The texts go with what lets the search have them: all of them when the deny-list changes ([`HeldTexts::clear`]), and the
//! ones of a project when it ends ([`TextsOf`]). An answer that was on its way then is read, and nothing of it is kept.

use super::mem_vectors::OVERLAY_BYTES;
use crate::host::texts::{HeldBody, HeldText, TextHash};
use hrafn::aside::{Body, Overlaid};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The most bytes of all the texts that are kept.
pub(super) const KEPT_LIMIT: usize = 16 << 20;

/// Who asks: a session for its overlay in a worktree, or anybody for the editor's texts there (no session).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Asker {
    /// The project of the worktree, by its id.
    project: String,
    session: Option<String>,
    root: PathBuf,
}

impl Asker {
    pub(super) fn overlay(project: &str, session: &str, root: &Path) -> Asker {
        Asker {
            project: project.to_owned(),
            session: Some(session.to_owned()),
            root: root.to_path_buf(),
        }
    }

    pub(super) fn editor(project: &str, root: &Path) -> Asker {
        Asker {
            project: project.to_owned(),
            session: None,
            root: root.to_path_buf(),
        }
    }
}

type Texts = Vec<(TextHash, Arc<[u8]>)>;

/// What is kept.
#[derive(Default)]
struct Kept {
    /// The texts of each asker, the one that asked last at the end.
    of: Vec<(Asker, Texts)>,
    /// What [`OVERLAY_BYTES`] counts of the texts; none before the first of them.
    counted: Option<draugr::heap::Held>,
    /// How often all of them went ([`HeldTexts::clear`]).
    cleared: u64,
}

pub(super) struct HeldTexts {
    limit: usize,
    kept: Mutex<Kept>,
}

/// The kept texts of one open project: they go with it.
pub(super) struct TextsOf {
    of: Arc<HeldTexts>,
    project: String,
}

impl Drop for TextsOf {
    fn drop(&mut self) {
        let mut kept = saman::lock(&self.of.kept);
        kept.of.retain(|(a, _)| a.project != self.project);
        kept.count();
    }
}

impl Kept {
    fn count(&mut self) {
        let bytes = self
            .of
            .iter()
            .flat_map(|(_, texts)| texts.iter())
            .map(|(_, t)| t.len())
            .sum();
        match &mut self.counted {
            Some(held) => held.resize(bytes),
            None => self.counted = Some(OVERLAY_BYTES.hold(bytes)),
        }
    }
}

/// One question of an asker: the texts that it knows, which it has until its answer is read.
pub(super) struct Question<'a> {
    of: &'a HeldTexts,
    asker: Asker,
    knows: Texts,
    /// [`Kept::cleared`] when it was asked.
    cleared: u64,
}

impl HeldTexts {
    pub(super) fn new(limit: usize) -> HeldTexts {
        HeldTexts {
            limit,
            kept: Mutex::default(),
        }
    }

    /// The question of ASKER.
    pub(super) fn ask(&self, asker: Asker) -> Question<'_> {
        let kept = saman::lock(&self.kept);
        let knows = kept.of.iter().find(|(a, _)| *a == asker);
        Question {
            knows: knows.map(|(_, texts)| texts.clone()).unwrap_or_default(),
            cleared: kept.cleared,
            of: self,
            asker,
        }
    }

    /// What lives as long as PROJECT is open, and takes its kept texts with it.
    pub(super) fn texts_of(self: &Arc<Self>, project: &str) -> TextsOf {
        TextsOf {
            of: self.clone(),
            project: project.to_owned(),
        }
    }

    /// Keeps nothing: a list that moved can deny the file of a kept text.
    pub(super) fn clear(&self) {
        let mut kept = saman::lock(&self.kept);
        kept.of.clear();
        kept.cleared += 1;
        kept.count();
    }

    /// The texts of ASKER, who asked after CLEARED clears, are TEXTS now, while its project is OPEN. The askers that asked
    /// longest ago lose theirs when all of them pass the limit.
    fn keep(&self, asker: Asker, cleared: u64, mut texts: Texts, open: impl FnOnce() -> bool) {
        // one text that is too large takes no other one's place
        texts.retain(|(_, text)| text.len() <= self.limit);
        let mut kept = saman::lock(&self.kept);
        // under the lock: a project says that it ends before its texts go, so none can come after them
        if kept.cleared != cleared || !open() {
            return;
        }
        let list = &mut kept.of;
        list.retain(|(a, _)| *a != asker);
        if !texts.is_empty() {
            list.push((asker, texts));
        }
        let bytes = |texts: &Texts| texts.iter().map(|(_, t)| t.len()).sum::<usize>();
        let mut all: usize = list.iter().map(|(_, texts)| bytes(texts)).sum();
        while all > self.limit {
            let (_, first) = list.remove(0);
            all -= bytes(&first);
        }
        kept.count();
    }
}

impl Question<'_> {
    /// The hashes that the question tells.
    pub(super) fn known(&self) -> Vec<TextHash> {
        self.knows.iter().map(|(hash, _)| *hash).collect()
    }

    /// The texts of the answer TOLD, which are kept when the asker's project is still OPEN. An error when it names a text
    /// that the question does not know: nobody can say what the path holds then.
    pub(super) fn texts(
        self,
        told: Vec<HeldText>,
        open: impl FnOnce() -> bool,
    ) -> villa::Result<Overlaid> {
        let mut out = Vec::with_capacity(told.len());
        let mut keep: Texts = Vec::new();
        for HeldText { path, body } in told {
            let (hash, text) = match body {
                HeldBody::Gone => {
                    out.push((path, Body::Gone));
                    continue;
                }
                HeldBody::Text(hash, text) => (hash, text),
                HeldBody::Known(hash) => {
                    let Some((_, text)) = self.knows.iter().find(|(h, _)| *h == hash) else {
                        return Err(villa::Error::internal(format!(
                            "{path}: the hub names a text that the question does not know"
                        )));
                    };
                    (hash, text.clone())
                }
            };
            keep.push((hash, text.clone()));
            out.push((path, Body::Text(text)));
        }
        self.of.keep(self.asker, self.cleared, keep, open);
        Ok(out)
    }
}

#[cfg(test)]
mod tests;

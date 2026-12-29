//! What the journals keep of a file whose text is all saved (docs/develop/documents.md): nothing of a private one (the user's
//! deny list, the name of a secret, or git keeps it out), and for a normal one what the hub has not read yet.
//!
//! Only the hub knows which file is private, so it is asked (`files/private`) at each save, at each new connection, when a
//! text is the file's again with no save, when a file closes, and once for the journals of a start. Its word is used once and
//! never kept: the lists change. With no word nothing is removed, and the file is asked for again at the next of these.
//! Nothing here waits: not a key, and not the save.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use runstav::methods::files::{PATHS_MAX, Privacy, PrivateAnswer};
use runstav::methods::streams::{Journal, JournalParams, STREAMS_MAX_LIMIT};
use runstav::path_text;
use serde_json::json;
use skra::{DocId, JournalPos, Keep};

use crate::explorer::DEADLINE;
use crate::frame::App;
use crate::link::{Link, Msg};

/// What the hub said of the files of one question.
#[derive(Clone, Debug, PartialEq)]
pub struct Answered {
    /// Each file, with no word when the hub gave none.
    pub files: Vec<(PathBuf, Option<Privacy>)>,
    /// How far the hub has read each journal; a journal that is not here it has not read.
    pub taken: BTreeMap<DocId, JournalPos>,
}

#[derive(Default)]
pub(crate) struct Private {
    /// The files that no tab shows and whose journal has some of their text although all of it is saved.
    left: BTreeSet<PathBuf>,
    /// The files of the question that is on its way: one at a time.
    asked: Option<BTreeSet<PathBuf>>,
    /// Something was saved since that question.
    again: bool,
}

impl Private {
    /// The journal of the file PATH, which closes, may have more than it needs.
    pub(crate) fn is_left(&self, path: &Path) -> bool {
        self.left.contains(path)
    }

    /// Whether the question that is on its way is about the file PATH too.
    pub(crate) fn asks_for(&self, path: &Path) -> bool {
        self.asked
            .as_ref()
            .is_some_and(|files| files.contains(path))
    }
}

/// Says that the file PATH is closed when it is dropped: it goes last in what a closed file leaves, so its journal is let go
/// by then.
pub(crate) struct Closed {
    pub link: Link,
    pub path: PathBuf,
}

impl Drop for Closed {
    fn drop(&mut self) {
        self.link.tell(Msg::Closed(std::mem::take(&mut self.path)));
    }
}

/// The hub's words for FILES, and how far it has read the journals of the project ROOT when one of them is a normal file.
async fn answered(link: &Link, files: Vec<PathBuf>, root: Option<PathBuf>) -> Answered {
    let mut said = Vec::with_capacity(files.len());
    for part in files.chunks(PATHS_MAX) {
        let paths: Vec<String> = part.iter().map(path_text::encode).collect();
        let params = json!({ "paths": paths });
        let call = link
            .hub()
            .call::<_, PrivateAnswer>("files/private", &params, DEADLINE);
        let words = match call.await {
            Ok(a) if a.files.len() == part.len() => a.files.into_iter().map(Some).collect(),
            Ok(_) => vec![None; part.len()],
            Err(e) => {
                tracing::debug!("the hub did not say which files are private: {e}");
                vec![None; part.len()]
            }
        };
        said.extend(part.iter().cloned().zip(words));
    }
    let normal = said.iter().any(|(_, word)| *word == Some(Privacy::Normal));
    Answered {
        files: said,
        taken: match root.filter(|_| normal) {
            Some(root) => taken(link, &root).await,
            None => BTreeMap::new(),
        },
    }
}

/// How far the hub has read the journals of the project ROOT: what it said before a call that failed.
async fn taken(link: &Link, root: &Path) -> BTreeMap<DocId, JournalPos> {
    let mut out = BTreeMap::new();
    let mut cursor = None;
    loop {
        let params = JournalParams {
            root: root.to_string_lossy().into_owned(),
            paths: Vec::new(),
            limit: Some(STREAMS_MAX_LIMIT),
            cursor,
        };
        let call = link
            .hub()
            .call::<_, Journal>("streams/journal", &params, DEADLINE);
        let page = match call.await {
            Ok(page) => page,
            Err(e) => {
                tracing::debug!("the hub did not say what it has read of the journals: {e}");
                return out;
            }
        };
        out.extend(page.taken.iter().map(|t| {
            let pos = JournalPos {
                segment: t.segment,
                offset: t.offset,
            };
            (DocId(t.doc), pos)
        }));
        cursor = page.next;
        if cursor.is_none() {
            return out;
        }
    }
}

impl App {
    /// The hub is asked which of the files are private whose journals have more than they need now. With no hub nothing is
    /// asked: the next connection does it.
    pub(crate) fn ask_private(&mut self) {
        if self.private.asked.is_some() {
            self.private.again = true;
            return;
        }
        let Some(link) = self.link.clone().filter(|l| l.connection().is_some()) else {
            return;
        };
        let mut files = self.unsettled_texts();
        let left = self.private.left.iter();
        files.extend(left.filter(|p| self.may_forget(p)).cloned());
        if files.is_empty() {
            return;
        }
        self.private.asked = Some(files.iter().cloned().collect());
        let root = self.project.as_ref().map(|p| p.root().to_path_buf());
        link.pool()
            .clone()
            .spawn("app:private", async move {
                let told = answered(&link, files, root).await;
                link.tell(Msg::Private(Box::new(told)));
            })
            .detach("a question ends with the hub's answer");
    }

    /// The hub answered: the journal of each file keeps what it may.
    pub(crate) fn private_told(&mut self, told: &Answered) {
        self.private.asked = None;
        let again = std::mem::take(&mut self.private.again);
        for (path, word) in &told.files {
            let keep = match word {
                Some(Privacy::Denied | Privacy::Ignored) => Keep::Nothing,
                // a file that was saved since is asked for again: it may be a private one now
                Some(Privacy::Normal) if !again => Keep::Text,
                _ => continue,
            };
            if let Some(after) = self.after_save(path) {
                self.private.left.remove(path);
                let taken = told.taken.get(&skra::doc_id_of(path));
                self.settle_journal(after, keep, taken.copied().unwrap_or_default());
            } else if self.may_forget(path)
                && self.private.left.remove(path)
                && keep == Keep::Nothing
            {
                self.forget_journal(path.clone());
            }
        }
        if again {
            self.ask_private();
        }
    }

    /// The journal of AFTER keeps KEEP, off this thread, when all of the text is still saved.
    fn settle_journal(&self, after: skjal::AfterSave, keep: Keep, taken: JournalPos) {
        self.io.run("app:journal", move |b| {
            if let Err(e) = after.run(b, keep, Some(taken)) {
                tracing::warn!("a journal keeps more than it needs: {e}");
            }
            Ok(())
        });
    }

    /// Whether nothing of this run stands on the journal of the file PATH: no tab shows the file, or its text is as it was
    /// read. While it is read, that is not known.
    fn may_forget(&self, path: &Path) -> bool {
        let docs = self.docs.docs();
        match self.text_at(path) {
            Some(id) => docs
                .text_doc(id, skjal::Document::is_untouched)
                .unwrap_or(false),
            None => !self.holds_file(path),
        }
    }

    /// The journal of the private file PATH, which nobody writes, keeps none of its text, off this thread. A key that comes
    /// meanwhile waits for that, so that it finds the journal as it is then.
    fn forget_journal(&mut self, path: PathBuf) {
        let Some(root) = self.unsaved.journals.clone() else {
            return;
        };
        let doc = self.text_at(&path);
        if let Some(doc) = doc {
            self.docs.documents().probed(doc, None);
        }
        let post = self.post.clone();
        self.io.run("app:journal", move |b| {
            match skjal::forget_saved(b, &root, &path) {
                Ok(true) => {}
                Ok(false) => {
                    tracing::info!("the journal of a private file is in use and keeps its text")
                }
                Err(e) => tracing::warn!("the journal of a private file keeps its text: {e}"),
            }
            if let Some(doc) = doc {
                let probe = skra::Journal::probe(b, &root, doc).unwrap_or_default();
                post.send(Msg::Probed(doc, probe));
            }
            Ok(())
        });
    }

    /// The kept text ID of the file PATH was put without the file's own text BASE. It gets it when the hub says now that the
    /// file is a normal one; with no hub or no word it stays without. Nothing waits for this.
    pub(crate) fn complete_kept(&mut self, path: PathBuf, id: skra::KeptId, base: Vec<u8>) {
        let Some(link) = self.link.clone().filter(|l| l.connection().is_some()) else {
            return;
        };
        link.pool()
            .clone()
            .spawn("app:kept", async move {
                let told = answered(&link, vec![path], None).await;
                if told.files[0].1 == Some(Privacy::Normal) {
                    link.tell(Msg::KeptBase(Box::new((id, base))));
                }
            })
            .detach("a question ends with the hub's answer");
    }

    /// The kept text gets the text of the file that it was made on, off this thread.
    pub(crate) fn add_kept_base(&mut self, kept: &(skra::KeptId, Vec<u8>)) {
        let Some(root) = self.unsaved.journals.clone() else {
            return;
        };
        let (id, base) = kept.clone();
        self.io.run("app:kept", move |b| {
            if let Err(e) = skra::KeptText::add_base(b, &root, &id, base) {
                tracing::warn!("a kept text stays without its file's text: {e}");
            }
            Ok(())
        });
    }

    /// The journals of FILES, which are saved, have some of their text.
    pub(crate) fn journals_left(&mut self, files: impl IntoIterator<Item = PathBuf>) {
        self.private.left.extend(files);
        self.ask_private();
    }

    /// A file was read: when its journal is one of those, the hub is asked now.
    pub(crate) fn ask_for_read_files(&mut self) {
        let mut left = self.private.left.iter();
        if left.any(|p| self.holds_file(p) && self.may_forget(p)) {
            self.ask_private();
        }
    }

    /// How many files the question that is on its way names: for a test.
    #[doc(hidden)]
    pub fn journals_asked(&self) -> usize {
        self.private.asked.as_ref().map_or(0, BTreeSet::len)
    }
}

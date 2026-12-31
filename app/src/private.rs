//! What the journals keep of a file whose text is all saved (docs/develop/documents.md): nothing of a private one (the user's
//! deny list, the name of a secret, or git keeps it out), and for a normal one what the hub has not read yet.
//!
//! Only the hub knows which file is private, so it is asked (`files/private`) at each save, at each new connection, when a
//! text is the file's again with no save, when a file closes, and once for the journals of a start. Its word is used once and
//! never kept for what the disk may have, because the lists change ([`crate::clipboard::copies`] has the last one, for the
//! mark of a copy). With no word nothing is removed, and the file is asked for again at the next of these.
//! A word is for the text that it was asked for: a save ends on the pool, so the next text can be saved before this thread
//! hears of it, and the file is asked for again then.
//! Nothing here waits: not a key, and not the save.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use runstav::methods::files::{PATHS_MAX, Privacy, PrivateAnswer};
use runstav::methods::streams::{Journal, JournalParams, STREAMS_MAX_LIMIT};
use runstav::path_text;
use serde_json::json;
use skra::{DocId, EventId, JournalPos, Keep};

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

/// The text that a file had when the hub was asked ([`skjal::AfterSave::text`]); none for a file that no tab shows.
type TextAsked = Option<(Option<EventId>, [u8; 32])>;

#[derive(Default)]
pub(crate) struct Private {
    /// The files that no tab shows and whose journal has some of their text although all of it is saved.
    left: BTreeSet<PathBuf>,
    /// The files of the question that is on its way: one at a time.
    asked: Option<BTreeMap<PathBuf, TextAsked>>,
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
            .is_some_and(|files| files.contains_key(path))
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

/// The hub's word on the file PATH; none when it gave none.
pub(crate) async fn word_of(link: &Link, path: PathBuf) -> Option<Privacy> {
    let told = answered(link, vec![path], Vec::new()).await;
    told.files.first().and_then(|(_, word)| *word)
}

/// The hub's words for FILES, and how far it has read the journals of the projects ROOTS when one of them is a normal
/// file.
pub(crate) async fn answered(link: &Link, files: Vec<PathBuf>, roots: Vec<PathBuf>) -> Answered {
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
    let mut read = BTreeMap::new();
    for root in roots.iter().filter(|_| normal) {
        read.extend(taken(link, root).await);
    }
    Answered {
        files: said,
        taken: read,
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
        let text = |path: &PathBuf| self.after_save(path).map(|a| a.text());
        let asked = files.iter().map(|p| (p.clone(), text(p))).collect();
        self.private.asked = Some(asked);
        let roots = self.open_projects.roots().map(std::path::Path::to_path_buf);
        let roots: Vec<PathBuf> = roots.collect();
        link.pool()
            .clone()
            .spawn("app:private", async move {
                let told = answered(&link, files, roots).await;
                link.tell(Msg::Private(Box::new(told)));
            })
            .detach("a question ends with the hub's answer");
    }

    /// The history of the file PATH, which is private now, could not be deleted: the user hears it.
    fn history_stays(&mut self, path: &Path) {
        let name = crate::strip::name_of(path);
        self.notices.post(tidindi::Notice {
            source: "history".into(),
            level: tidindi::Level::Warning,
            title: format!("The older text of {name} is still kept"),
            text: "The file is private now, and drgnx could not delete its history.".to_owned(),
            key: Some(tidindi::DedupTag(format!(
                "history-stays:{}",
                path.display()
            ))),
            ..tidindi::Notice::default()
        });
    }

    /// The hub answered: the journal of each file keeps what it may.
    pub(crate) fn private_told(&mut self, told: &Answered) {
        self.hub_said(told);
        let asked = self.private.asked.take().unwrap_or_default();
        let again = std::mem::take(&mut self.private.again);
        let mut stale = false;
        for (path, word) in &told.files {
            let keep = match word {
                Some(Privacy::Denied | Privacy::Ignored) => Keep::Nothing,
                // a file that was saved since is asked for again: it may be a private one now
                Some(Privacy::Normal) if !again => Keep::Text,
                _ => continue,
            };
            // a file that is private now: also what its history has of earlier times goes
            if keep == Keep::Nothing
                && let Some(history) = self.history.clone()
            {
                let (path, back) = (path.clone(), self.back_here());
                self.io.run("app:history", move |b| {
                    if !history.forget_file(b, &path) {
                        back.run(move |app| app.history_stays(&path));
                    }
                    Ok(())
                });
            }
            let after = match keep {
                Keep::Nothing => self.saved_text(path),
                Keep::Text | Keep::NotKnown => self.after_save(path),
            };
            if keep == Keep::Text
                && let Some(after) = &after
                && asked.get(path) != Some(&Some(after.text()))
            {
                // the word is on the text before the last save, of which this thread has not heard yet
                stale = true;
                continue;
            }
            if let Some(after) = after {
                self.private.left.remove(path);
                let taken = told.taken.get(&skra::doc_id_of(path));
                self.settle_journal(after, keep, taken.copied().unwrap_or_default());
            } else if self.may_forget(path)
                && self.private.left.remove(path)
                && keep == Keep::Nothing
            {
                self.forget_journal(path.clone());
            }
            if keep == Keep::Nothing {
                // after the jobs above: a Clipboard or a History that is open shows no text of it any more
                let path = path.clone();
                let read = move |app: &mut App, _| {
                    app.past.again += 1;
                    app.read_closed(Some(path));
                };
                self.work_then("app:deletions", |_| Ok(()), read);
            }
        }
        if again || stale {
            self.ask_private();
        }
    }

    /// The journal of AFTER keeps KEEP, off this thread, when all of the text is still saved.
    pub(crate) fn settle_journal(&self, after: skjal::AfterSave, keep: Keep, taken: JournalPos) {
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
        self.private.asked.as_ref().map_or(0, BTreeMap::len)
    }

    /// Whether the hub is asked once more after the question that is on its way: for a test.
    #[doc(hidden)]
    pub fn journals_ask_again(&self) -> bool {
        self.private.again
    }

    /// The hub's WORD on the file PATH comes now, before all that this thread has not heard of yet: for a test.
    #[doc(hidden)]
    pub fn journals_told(&mut self, path: &Path, word: Privacy) {
        self.private_told(&Answered {
            files: vec![(path.to_path_buf(), Some(word))],
            taken: BTreeMap::new(),
        });
    }
}

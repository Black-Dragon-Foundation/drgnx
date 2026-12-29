//! Where a History view reads its changes: the history that this editor keeps, or one that was made up for a picture
//! (`crate::scene`), which has no file and no hub.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use skjal::history::Timeline;
use skra::WriterId;
use skra::history::{Entry, Gone, History};

use super::job::{HubKind, HubMark, HubMarks};
use crate::frame::App;

pub(super) enum Source {
    Kept {
        history: History,
        docs: mynd::DocStore,
        /// They say which files keep no history.
        settings: Arc<skipan::Settings>,
    },
    Made(Arc<Held>),
}

/// A made-up history.
#[derive(Default)]
pub(crate) struct Held {
    files: BTreeMap<PathBuf, HeldFile>,
    pub(super) marks: HubMarks,
}

struct HeldFile {
    entries: Vec<Entry>,
    gone: Option<Gone>,
    /// The text that the file had before it was deleted; none: it is there.
    last: Option<String>,
}

impl Held {
    /// The file PATH has ENTRIES, the oldest first.
    pub fn file(&mut self, path: PathBuf, entries: Vec<Entry>, gone: Option<Gone>) {
        let last = None;
        self.files.insert(
            path,
            HeldFile {
                entries,
                gone,
                last,
            },
        );
    }

    /// The file PATH had the text LAST, and is not there any more.
    pub fn deleted_file(&mut self, path: PathBuf, entries: Vec<Entry>, last: &str) {
        self.file(path.clone(), entries, None);
        if let Some(file) = self.files.get_mut(&path) {
            file.last = Some(last.to_owned());
        }
    }

    /// The agent that writes as WRITER has the name NAME.
    pub fn agent(&mut self, writer: WriterId, name: &str) {
        self.marks.names.insert(writer, name.to_owned());
    }

    /// The hub knows of a commit. The oldest mark comes first.
    pub fn commit(&mut self, time_ms: u64, sha: &str) {
        let kind = HubKind::Commit(sha.to_owned());
        self.marks.marks.push(HubMark { time_ms, kind });
    }

    /// The hub knows of tests that ran.
    pub fn tests(&mut self, time_ms: u64, passed: u64, failed: u64) {
        let kind = HubKind::Tests { passed, failed };
        self.marks.marks.push(HubMark { time_ms, kind });
    }
}

impl Source {
    /// The disk has all that the open texts did.
    pub fn catch_up(&self, b: &saman::Blocking) -> villa::Result<()> {
        match self {
            Source::Kept { history, docs, .. } => {
                docs.sync_journals(b)?;
                history.caught_up(b)
            }
            Source::Made(_) => Ok(()),
        }
    }

    /// The files that have a history.
    pub fn files(&self, b: &saman::Blocking) -> Vec<PathBuf> {
        match self {
            Source::Kept { history, .. } => history.files(b),
            Source::Made(held) => held.files.keys().cloned().collect(),
        }
    }

    pub fn timeline(&self, b: &saman::Blocking, path: &Path) -> villa::Result<Timeline> {
        match self {
            Source::Kept {
                history, settings, ..
            } => {
                if super::is_off(settings, path) {
                    Timeline::read_left_out(b, history, path)
                } else {
                    Timeline::read(b, history, path)
                }
            }
            Source::Made(held) => Ok(match held.files.get(path) {
                Some(file) => Timeline::of(file.entries.clone(), file.gone),
                None => Timeline::default(),
            }),
        }
    }

    /// The text that is still known of the file PATH, which is not on the disk any more.
    pub fn last_text(&self, b: &saman::Blocking, path: &Path) -> villa::Result<Option<Vec<u8>>> {
        match self {
            Source::Kept { history, .. } => history.last_text(b, path),
            Source::Made(held) => {
                let last = held.files.get(path).and_then(|f| f.last.clone());
                Ok(last.map(String::into_bytes))
            }
        }
    }

    /// Whether the file PATH is on the disk.
    pub fn is_there(&self, b: &saman::Blocking, path: &Path) -> bool {
        match self {
            Source::Kept { .. } => eitri::fs::exists(b, path).unwrap_or(true),
            Source::Made(held) => held.files.get(path).is_some_and(|f| f.last.is_none()),
        }
    }
}

impl App {
    /// Where the History views read; none: this editor keeps no history.
    pub(super) fn past_source(&self) -> Option<Source> {
        if let Some(held) = &self.past.held {
            return Some(Source::Made(Arc::clone(held)));
        }
        Some(Source::Kept {
            history: self.history.clone()?,
            docs: self.docs.docs().store(),
            settings: self.settings.shared(),
        })
    }

    /// Whether there is a history to look in.
    pub(crate) fn has_history(&self) -> bool {
        self.history.is_some() || self.past.held.is_some()
    }

    /// The History views read HELD: a made-up state of a picture.
    pub(crate) fn hold_past(&mut self, held: Held) {
        self.past.held = Some(Arc::new(held));
    }
}

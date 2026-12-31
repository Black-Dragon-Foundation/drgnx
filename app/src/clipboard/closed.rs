//! What the user deleted in the files that are not open, for the Clipboard views. The history of the files has it, so it is
//! read from there on a thread of its own, and kept only while a view is open.
//!
//! All files are read when the first view opens. After that a file is read again when its text closes, and when its history
//! was deleted: nothing else changes the history of a file that is not open.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use skra::history::History;
use skra::pieces::Limits;

use super::rows::Row;
use crate::frame::App;
use crate::link::Msg;

/// What one read found.
struct Read {
    number: u64,
    /// The one file that was read; none: all of them.
    of: Option<PathBuf>,
    files: BTreeMap<PathBuf, Vec<Row>>,
}

pub(crate) struct Closed {
    /// The deletions of each file, with the number of the read that found them.
    files: BTreeMap<PathBuf, (u64, Vec<Row>)>,
    /// All files were read, or are being read.
    all: bool,
    /// The number of the last read, and of the last one that nobody waits for.
    last: u64,
    old: u64,
    /// The rows are those of a picture.
    held: bool,
    came: (mpsc::Sender<Read>, mpsc::Receiver<Read>),
}

impl Default for Closed {
    fn default() -> Closed {
        Closed {
            files: BTreeMap::new(),
            all: false,
            last: 0,
            old: 0,
            held: false,
            came: mpsc::channel(),
        }
    }
}

impl Closed {
    /// No view is open: nothing is kept.
    pub fn clear(&mut self) {
        if self.held {
            return;
        }
        self.files.clear();
        self.all = false;
        self.old = self.last;
    }

    /// Takes what the reads found, without the files that HIDES says; whether something came. A newer read of a file wins.
    pub fn take(&mut self, hides: impl Fn(&Path) -> bool) -> bool {
        let mut some = false;
        while let Ok(read) = self.came.1.try_recv() {
            if read.number <= self.old {
                continue;
            }
            some = true;
            let older = |number: u64| number < read.number;
            match &read.of {
                None => self.files.retain(|_, (number, _)| !older(*number)),
                Some(path) => {
                    if self.files.get(path).is_some_and(|(n, _)| older(*n)) {
                        self.files.remove(path);
                    }
                }
            }
            for (path, rows) in read.files {
                if !hides(&path) {
                    self.files.entry(path).or_insert((read.number, rows));
                }
            }
        }
        some
    }

    /// The rows of the files that are not OPEN, as many as LIMITS let in, the newest first. Those of a picture are of its
    /// open file too.
    pub fn rows(&self, limits: Limits, open: impl Fn(&Path) -> bool) -> Vec<Row> {
        let files = self.files.iter();
        let files = files.filter(|(path, _)| self.held || !open(path));
        limited(
            files.flat_map(|(_, f)| f.1.iter().cloned()).collect(),
            limits,
        )
    }

    /// ROWS are what the files that are not open have: a made-up state of a picture. They stay when no view is open.
    pub(crate) fn hold(&mut self, rows: Vec<Row>) {
        self.last += 1;
        self.held = true;
        for row in rows {
            let path = row.place().1.unwrap_or(Path::new("")).to_path_buf();
            let file = self.files.entry(path).or_insert((self.last, Vec::new()));
            file.1.push(row);
        }
    }
}

/// The newest of ROWS that LIMITS let in: as many, and as large, as for the pieces. How old they get is a matter of the
/// history.
fn limited(mut rows: Vec<Row>, limits: Limits) -> Vec<Row> {
    rows.retain(|r| r.text.len() as u64 <= limits.largest);
    rows.sort_by_key(|r| std::cmp::Reverse(r.time_ms));
    rows.truncate(limits.pieces);
    let mut bytes = 0;
    rows.retain(|r| {
        bytes += r.text.len() as u64;
        bytes <= limits.bytes
    });
    rows
}

/// The rows of the file PATH, of the one of the project folders ROOTS that holds it, or of its own folder. A text that
/// holds a secret is none, and a file with the name of a secret has none.
fn rows_of(b: &saman::Blocking, history: &History, roots: &[PathBuf], path: &Path) -> Vec<Row> {
    if stig::secret::named(&path.to_string_lossy()) {
        return Vec::new();
    }
    let found = match skjal::deletions_of(b, history, path) {
        Ok(found) => found,
        Err(e) => {
            tracing::warn!("the deletions of a file could not be read: {e}");
            return Vec::new();
        }
    };
    let inside = roots.iter().filter(|r| path.starts_with(r));
    let root = inside
        .max_by_key(|r| r.as_os_str().len())
        .map(PathBuf::as_path);
    let project = root.or(path.parent());
    let (project, doc) = (project.unwrap_or(path), skra::doc_id_of(path));
    let rows = found.iter().map(|d| Row::deletion(doc, d, project, path));
    rows.filter(|r| !stig::secret::content(r.text.as_bytes()))
        .collect()
}

impl App {
    /// The deletions of the file OF (none: of all files) are read again when a Clipboard is open. Its text is closed, or its
    /// history went.
    pub(crate) fn read_closed(&mut self, of: Option<PathBuf>) {
        let Some(history) = self.history.clone() else {
            return;
        };
        if self.clip.open.is_empty() {
            return;
        }
        let closed = &mut self.clip.closed;
        closed.last += 1;
        let (number, tx, post) = (closed.last, closed.came.0.clone(), self.post.clone());
        let roots = self.open_projects.roots().map(Path::to_path_buf);
        let roots: Vec<PathBuf> = roots.collect();
        let limits = self.pieces.limits();
        let started = saman::spawn_thread("app:deletions", move |b| {
            // what the text wrote before it closed
            if let Err(e) = history.caught_up(b) {
                tracing::warn!("the newest deletions are perhaps not read: {e}");
            }
            let paths = of.clone().map_or_else(|| history.files(b), |p| vec![p]);
            let mut rows = Vec::new();
            for path in &paths {
                rows.extend(rows_of(b, &history, &roots, path));
                // the texts of many files are not in memory at one time
                if rows.len() > 2 * limits.pieces {
                    rows = limited(rows, limits);
                }
            }
            let mut files = BTreeMap::<_, Vec<Row>>::new();
            for row in limited(rows, limits) {
                if let Some(path) = row.place().1.map(Path::to_path_buf) {
                    files.entry(path).or_default().push(row);
                }
            }
            if tx.send(Read { number, of, files }).is_ok() {
                post.send(Msg::Clipboard);
            }
        });
        if let Err(e) = started {
            tracing::error!("the deletions of closed files have no thread: {e}");
        }
    }

    /// A view is open: the closed files are read when they were not yet.
    pub(super) fn read_all_closed(&mut self) {
        if !std::mem::replace(&mut self.clip.closed.all, true) {
            self.read_closed(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_that_lands_after_its_file_went_private_is_not_taken() {
        let mut closed = Closed::default();
        let (open, hidden) = (PathBuf::from("a.txt"), PathBuf::from(".env"));
        let files = [open.clone(), hidden.clone()].map(|p| (p, Vec::new()));
        let read = Read {
            number: 1,
            of: None,
            files: files.into(),
        };
        assert!(closed.came.0.send(read).is_ok());
        assert!(closed.take(|p| p == hidden));
        assert!(closed.files.contains_key(&open));
        assert!(!closed.files.contains_key(&hidden));
    }
}

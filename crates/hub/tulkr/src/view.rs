//! The text that a server has, and how it comes to the text that a question is about (docs/develop/hub.md, "Language
//! servers"). A server holds one text for each file, so it has one view at a time. A view is the disk plus the texts
//! that lie over it; a change of view is sent as document changes. A document that no view lies over and no late
//! question named is closed, so that a question does not look at every file of the day.

use std::collections::BTreeMap;
use std::path::PathBuf;

/// Which texts lie over the disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// For a question that reads: the overlay over unsaved text over the disk.
    Reads,
    /// For a change: the overlay over the disk, and no unsaved text.
    Changes,
}

/// A document as the server has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Doc {
    pub version: i64,
    pub text: String,
    /// The file as it was when `text` was read from it; none when the text lies over the disk.
    pub stamp: Option<Stamp>,
    /// The last question that had it in its view or named it.
    pub asked: u64,
}

/// What tells whether a file was written again: its length and the time of the last write.
pub type Stamp = (u64, std::time::SystemTime);

/// The documents that stay open though no view lies over them: the ones asked about last.
// fixed: what a question costs: one look at each of these files
pub const KEPT: usize = 32;

/// One step that brings the server to the view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Send {
    Open {
        path: PathBuf,
        version: i64,
        text: String,
    },
    Change {
        path: PathBuf,
        version: i64,
        text: String,
    },
    Close {
        path: PathBuf,
    },
}

impl Send {
    pub fn path(&self) -> &std::path::Path {
        match self {
            Send::Open { path, .. } | Send::Change { path, .. } | Send::Close { path } => path,
        }
    }
}

/// HELD, the documents that the server is known to have, after the step for PATH went to it: OPEN has it as sent.
pub fn note(
    held: &mut BTreeMap<PathBuf, Doc>,
    open: &BTreeMap<PathBuf, Doc>,
    path: &std::path::Path,
) {
    match open.get(path) {
        Some(doc) => held.insert(path.to_path_buf(), doc.clone()),
        None => held.remove(path),
    };
}

/// What brings OPEN, the server's documents, to a view: WANT has the texts that lie over the disk, ASKED the files that
/// the question names, STAMP looks at a file and DISK reads one; a file with the stamp of its document is not read. A
/// document that leaves the view gets the disk's text, and all but the [`KEPT`] last of those are closed. The paths that
/// the disk no longer has cannot be said to a server: they are the second answer.
pub fn steps(
    open: &mut BTreeMap<PathBuf, Doc>,
    want: &BTreeMap<PathBuf, String>,
    asked: &[PathBuf],
    stamp: impl Fn(&std::path::Path) -> Option<Stamp>,
    disk: impl Fn(&std::path::Path) -> Option<String>,
) -> (Vec<Send>, Vec<PathBuf>) {
    let now = open.values().map(|d| d.asked).max().unwrap_or(0) + 1;
    let mut steps = Vec::new();
    let mut unseen = Vec::new();
    let mut paths: Vec<PathBuf> = open
        .keys()
        .chain(want.keys())
        .chain(asked)
        .cloned()
        .collect();
    paths.sort();
    paths.dedup();
    let mut idle: Vec<(u64, PathBuf)> = open
        .iter()
        .filter(|(path, _)| !want.contains_key(*path) && !asked.contains(path))
        .map(|(path, doc)| (doc.asked, path.clone()))
        .collect();
    idle.sort_by(|a, b| b.cmp(a));
    for (_, path) in idle.into_iter().skip(KEPT) {
        open.remove(&path);
        paths.retain(|p| *p != path);
        steps.push(Send::Close { path });
    }
    for path in paths {
        let named = want.contains_key(&path) || asked.contains(&path);
        if named && let Some(doc) = open.get_mut(&path) {
            doc.asked = now;
        }
        // looked at before it is read: a write between the two is read again the next time
        let stamp = (!want.contains_key(&path)).then(|| stamp(&path)).flatten();
        if stamp.is_some() && open.get(&path).is_some_and(|d| d.stamp == stamp) {
            continue;
        }
        let text = match want.get(&path) {
            Some(text) => Some(text.clone()),
            None => disk(&path),
        };
        let Some(text) = text else {
            unseen.push(path);
            continue;
        };
        match open.get_mut(&path) {
            None => {
                steps.push(Send::Open {
                    path: path.clone(),
                    version: 1,
                    text: text.clone(),
                });
                open.insert(
                    path,
                    Doc {
                        version: 1,
                        text,
                        stamp,
                        asked: now,
                    },
                );
            }
            Some(doc) if doc.text != text => {
                doc.version += 1;
                doc.stamp = stamp;
                doc.text.clone_from(&text);
                steps.push(Send::Change {
                    path,
                    version: doc.version,
                    text,
                });
            }
            Some(doc) => doc.stamp = stamp,
        }
    }
    (steps, unseen)
}

/// The number that names a view: the same texts over the disk give the same number.
pub fn hash(kind: Kind, want: &BTreeMap<PathBuf, String>) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    kind.hash(&mut h);
    want.hash(&mut h);
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn texts(of: &[(&str, &str)]) -> BTreeMap<PathBuf, String> {
        of.iter()
            .map(|(p, t)| (PathBuf::from(p), t.to_string()))
            .collect()
    }

    fn disk(path: &Path) -> Option<String> {
        (path != Path::new("/w/gone")).then(|| "on disk".to_string())
    }

    /// No file has a stamp: each one is read.
    fn unknown(_: &Path) -> Option<Stamp> {
        None
    }

    #[test]
    fn a_view_change_sends_only_the_difference() {
        let mut open = BTreeMap::new();
        let a = texts(&[("/w/a", "one"), ("/w/b", "two")]);
        let (first, _) = steps(&mut open, &a, &[], unknown, disk);
        assert_eq!(first.len(), 2);
        let b = texts(&[("/w/a", "one"), ("/w/b", "three")]);
        let (second, _) = steps(&mut open, &b, &[], unknown, disk);
        assert_eq!(
            second,
            [Send::Change {
                path: "/w/b".into(),
                version: 2,
                text: "three".into()
            }]
        );
    }

    #[test]
    fn an_answer_for_one_overlay_never_has_the_text_of_another() {
        let mut open = BTreeMap::new();
        steps(&mut open, &texts(&[("/w/a", "mine")]), &[], unknown, disk);
        steps(&mut open, &texts(&[("/w/b", "theirs")]), &[], unknown, disk);
        assert_eq!(open[Path::new("/w/a")].text, "on disk");
        assert_eq!(open[Path::new("/w/b")].text, "theirs");
    }

    #[test]
    fn a_deleted_file_is_named_as_not_seen() {
        let mut open = BTreeMap::new();
        steps(&mut open, &texts(&[("/w/gone", "new")]), &[], unknown, disk);
        let (sent, unseen) = steps(&mut open, &BTreeMap::new(), &[], unknown, disk);
        assert!(sent.is_empty());
        assert_eq!(unseen, [PathBuf::from("/w/gone")]);
    }

    #[test]
    fn a_day_of_files_leaves_few_open_and_reads_none_that_did_not_change() {
        let reads = std::cell::Cell::new(0);
        let read = |_: &Path| {
            reads.set(reads.get() + 1);
            Some("on disk".to_string())
        };
        let same = |_: &Path| Some((7, std::time::SystemTime::UNIX_EPOCH));
        let mut open = BTreeMap::new();
        let mut closed = 0;
        for i in 0..500 {
            let asked = [PathBuf::from(format!("/w/{i}"))];
            let (sent, _) = steps(&mut open, &BTreeMap::new(), &asked, same, read);
            closed += sent
                .iter()
                .filter(|s| matches!(s, Send::Close { .. }))
                .count();
        }
        // the one asked last, and the ones kept beside it
        assert_eq!((open.len(), closed), (KEPT + 1, 500 - KEPT - 1));
        assert_eq!(reads.get(), 500);
        assert!(open.contains_key(Path::new("/w/498")));
    }

    #[test]
    fn a_step_that_did_not_go_is_made_again() {
        let mut held = BTreeMap::new();
        let want = texts(&[("/w/a", "one"), ("/w/b", "two")]);
        let mut open = held.clone();
        let (sent, _) = steps(&mut open, &want, &[], unknown, disk);
        note(&mut held, &open, sent[0].path());
        // the call ended here
        let mut open = held.clone();
        let (again, _) = steps(&mut open, &want, &[], unknown, disk);
        assert_eq!(again, sent[1..]);
    }

    #[test]
    fn two_views_with_the_same_texts_have_one_number() {
        let a = texts(&[("/w/a", "one")]);
        assert_eq!(hash(Kind::Reads, &a), hash(Kind::Reads, &a.clone()));
        assert_ne!(hash(Kind::Reads, &a), hash(Kind::Changes, &a));
    }
}

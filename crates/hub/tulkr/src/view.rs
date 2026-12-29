//! The text that a server has, and how it comes to the text that a question is about (docs/develop/hub.md, "Language
//! servers"). A server holds one text for each file, so it has one view at a time. A view is the disk plus the texts
//! that lie over it; a change of view is sent as document changes, and no document is closed by it.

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
}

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
}

/// What brings OPEN, the server's documents, to a view: WANT has the texts that lie over the disk, ASKED the files that
/// the question names, and DISK reads a file. A document that leaves the view gets the disk's text. The paths that the
/// disk no longer has cannot be said to a server: they are the second answer.
pub fn steps(
    open: &mut BTreeMap<PathBuf, Doc>,
    want: &BTreeMap<PathBuf, String>,
    asked: &[PathBuf],
    disk: impl Fn(&std::path::Path) -> Option<String>,
) -> (Vec<Send>, Vec<PathBuf>) {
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
    for path in paths {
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
                open.insert(path, Doc { version: 1, text });
            }
            Some(doc) if doc.text != text => {
                doc.version += 1;
                doc.text.clone_from(&text);
                steps.push(Send::Change {
                    path,
                    version: doc.version,
                    text,
                });
            }
            Some(_) => {}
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

    #[test]
    fn a_view_change_sends_only_the_difference() {
        let mut open = BTreeMap::new();
        let a = texts(&[("/w/a", "one"), ("/w/b", "two")]);
        let (first, _) = steps(&mut open, &a, &[], disk);
        assert_eq!(first.len(), 2);
        let b = texts(&[("/w/a", "one"), ("/w/b", "three")]);
        let (second, _) = steps(&mut open, &b, &[], disk);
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
        steps(&mut open, &texts(&[("/w/a", "mine")]), &[], disk);
        steps(&mut open, &texts(&[("/w/b", "theirs")]), &[], disk);
        assert_eq!(open[Path::new("/w/a")].text, "on disk");
        assert_eq!(open[Path::new("/w/b")].text, "theirs");
    }

    #[test]
    fn a_deleted_file_is_named_as_not_seen() {
        let mut open = BTreeMap::new();
        steps(&mut open, &texts(&[("/w/gone", "new")]), &[], disk);
        let (sent, unseen) = steps(&mut open, &BTreeMap::new(), &[], disk);
        assert!(sent.is_empty());
        assert_eq!(unseen, [PathBuf::from("/w/gone")]);
    }

    #[test]
    fn two_views_with_the_same_texts_have_one_number() {
        let a = texts(&[("/w/a", "one")]);
        assert_eq!(hash(Kind::Reads, &a), hash(Kind::Reads, &a.clone()));
        assert_ne!(hash(Kind::Reads, &a), hash(Kind::Changes, &a));
    }
}

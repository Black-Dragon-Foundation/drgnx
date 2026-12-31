//! One `git blame` for one text of one file. A caret that moves asks again and again about the same text, and in a file
//! with a long history each blame takes seconds: who asks while one runs waits for it, and who asks later gets its
//! answer. The last [`KEPT`] texts are kept, in memory only.

use runstav::methods::history::GitBlamed;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::sync::OnceCell;

/// How many texts have their blame kept.
const KEPT: usize = 8;

/// What one blame is of: the file, the commit it was asked at, and the very text.
#[derive(PartialEq, Eq)]
pub(crate) struct Key {
    pub root: PathBuf,
    pub rel: String,
    pub head: Option<String>,
    pub text: String,
}

/// The place of one blame: empty while git runs.
pub(crate) type Cell = Arc<OnceCell<GitBlamed>>;

#[derive(Default)]
pub(crate) struct Blames(Mutex<VecDeque<(Key, Cell)>>);

impl Blames {
    /// The place of KEY's blame, the oldest one making room for a new one.
    pub(crate) fn of(&self, key: Key) -> Cell {
        let mut held = saman::lock(&self.0);
        if let Some((_, cell)) = held.iter().find(|(k, _)| *k == key) {
            return cell.clone();
        }
        if held.len() >= KEPT {
            held.pop_front();
        }
        let cell = Cell::default();
        held.push_back((key, cell.clone()));
        cell
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(text: &str) -> Key {
        Key {
            root: "/r".into(),
            rel: "a".to_owned(),
            head: None,
            text: text.to_owned(),
        }
    }

    /// Proves: the same text has one place, another text has its own, and no more than [`KEPT`] are held.
    #[test]
    fn one_blame_for_one_text() {
        let blames = Blames::default();
        let first = blames.of(key("x"));
        assert!(Arc::ptr_eq(&first, &blames.of(key("x"))));
        assert!(!Arc::ptr_eq(&first, &blames.of(key("y"))));
        for i in 0..KEPT {
            blames.of(key(&i.to_string()));
        }
        assert_eq!(saman::lock(&blames.0).len(), KEPT);
        assert!(!Arc::ptr_eq(&first, &blames.of(key("x"))));
    }
}

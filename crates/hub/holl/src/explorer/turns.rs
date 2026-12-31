//! The order of the listings that run off a connection's line: those of one folder wait for each other, those of
//! different folders do not. A folder on a dead disk then stops only its own listings.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;

type Key = (u64, String);

/// The last turn of each folder of each connection.
#[derive(Default)]
struct Last {
    no: u64,
    /// Its number, and what ends when it ends.
    of: HashMap<Key, (u64, oneshot::Receiver<()>)>,
}

#[derive(Clone, Default)]
pub(super) struct Turns(Arc<Mutex<Last>>);

/// One listing's place in the line of its folder. Its end lets the next one go.
pub(super) struct Turn {
    before: Option<oneshot::Receiver<()>>,
    key: Key,
    no: u64,
    /// Its drop ends the wait of the next turn.
    _done: oneshot::Sender<()>,
    turns: Turns,
}

impl Turns {
    /// The next turn of the folder DIR of connection CONN. It is taken when the call is read, so the order is the calls'.
    pub(super) fn take(&self, conn: u64, dir: &str) -> Turn {
        let (done, next) = oneshot::channel();
        let key = (conn, dir.to_owned());
        let mut last = saman::lock(&self.0);
        last.no += 1;
        let no = last.no;
        let before = last.of.insert(key.clone(), (no, next)).map(|(_, rx)| rx);
        Turn {
            before,
            key,
            no,
            _done: done,
            turns: self.clone(),
        }
    }
}

impl Turn {
    /// Returns when the turn before this one has ended.
    pub(super) async fn wait(mut self) -> Turn {
        if let Some(before) = self.before.take() {
            // the sender sends nothing: its drop is the end
            drop(before.await);
        }
        self
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut last = saman::lock(&self.turns.0);
        if last.of.get(&self.key).is_some_and(|(no, _)| *no == self.no) {
            last.of.remove(&self.key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::oneshot::error::TryRecvError;

    /// Proves: a listing waits for the one before it of the same folder, and not for one of another folder.
    #[test]
    fn a_folder_waits_only_for_itself() {
        let turns = Turns::default();
        let first = turns.take(1, "/slow");
        let mut second = turns.take(1, "/slow");
        let other = turns.take(1, "/fast");
        assert!(other.before.is_none());
        let mut before = second.before.take().expect("it has one before it");
        assert_eq!(before.try_recv(), Err(TryRecvError::Empty));
        drop(first);
        assert_eq!(before.try_recv(), Err(TryRecvError::Closed));
    }
}

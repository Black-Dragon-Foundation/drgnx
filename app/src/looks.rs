//! The looks at the disk that run off the UI thread for a window: an open ([`crate::open`]) and the read of a tab's
//! file ([`crate::pane`]). This is their one owner (docs/develop/ui.md). Each ask starts a look of its own, on a thread
//! of its own: nothing joins another look. A look that nobody waits for any more (a newer ask of the window, "Cancel",
//! a closed window or tab) is abandoned. A thread on a mount that hangs cannot be stopped, so only the abandoned looks
//! that still run are counted, with [`MOST_ABANDONED`] for the app: at that number a new ask waits until one ends.

use std::collections::{BTreeMap, VecDeque};

use tidindi::{DedupTag, Level, Notice};
use tokio::sync::oneshot;

use crate::frame::App;
use crate::inbox::Post;
use crate::link::Msg;

/// What makes window WINDOW's notice of a wait the same notice again.
fn wait_key(window: u64) -> DedupTag {
    DedupTag(format!("open-waits:{window}"))
}

/// The most abandoned looks that run while a new ask still starts at once. A thread that waits on a disk costs a stack
/// only, so the number is small in memory and large beside the drives that hang at one time.
pub(crate) const MOST_ABANDONED: usize = 32;

#[derive(Default)]
pub(crate) struct Looks {
    last: u64,
    /// The looks on a thread; true: abandoned.
    running: BTreeMap<u64, bool>,
    /// Asked at the limit: they start when an abandoned look ends.
    held: VecDeque<u64>,
    /// The windows whose notice says that they wait, with the command it names. [`App::say_held`] is its writer.
    said: BTreeMap<u64, String>,
    /// The next open's thread ends with no answer: a test.
    pub(crate) lose_next: bool,
}

impl Looks {
    /// A new look: its number, and whether it starts now.
    pub(crate) fn ask(&mut self) -> (u64, bool) {
        self.last += 1;
        let look = self.last;
        let now = self.abandoned() < MOST_ABANDONED;
        if now {
            self.running.insert(look, false);
        } else {
            self.held.push_back(look);
        }
        (look, now)
    }

    /// Nobody waits for LOOK any more. One that no thread has yet is forgotten.
    pub(crate) fn abandon(&mut self, look: u64) {
        match self.running.get_mut(&look) {
            Some(abandoned) => *abandoned = true,
            None => self.held.retain(|held| *held != look),
        }
    }

    /// The thread of LOOK ended. The held looks that start now.
    pub(crate) fn ended(&mut self, look: u64) -> Vec<u64> {
        self.running.remove(&look);
        let mut start = Vec::new();
        while self.abandoned() < MOST_ABANDONED
            && let Some(look) = self.held.pop_front()
        {
            self.running.insert(look, false);
            start.push(look);
        }
        start
    }

    /// The abandoned looks that still run.
    pub(crate) fn abandoned(&self) -> usize {
        self.running
            .values()
            .filter(|abandoned| **abandoned)
            .count()
    }
}

/// Held by the thread of a look: it says that the thread ended, also when it ends in a panic.
pub(crate) struct Ends {
    pub(crate) post: Post<Msg>,
    pub(crate) look: u64,
    /// Disconnects when the thread ended, after the message: what a test or a tool waits on.
    pub(crate) done: Option<oneshot::Sender<()>>,
}

impl Drop for Ends {
    fn drop(&mut self) {
        self.post.send(Msg::LookEnded(self.look));
        // after the message: who waits on it finds the message there
        drop(self.done.take());
    }
}

impl App {
    /// The thread of LOOK ended ([`Msg::LookEnded`]): one that gave no answer is told, and the looks that waited for its
    /// place start. Whether something shows.
    pub(crate) fn look_ended(&mut self, look: u64) -> bool {
        let lost = self.open_ended(look) | self.read_ended(look);
        let next = self.asks.ended(look);
        let started = !next.is_empty();
        for look in next {
            if !self.start_held_open(look) {
                self.start_held_read(look);
            }
        }
        self.say_held();
        lost || started
    }

    /// The one writer of the notice "has not started": a window has it exactly while a look of its own waits for a place,
    /// an open or a file's read.
    pub(crate) fn say_held(&mut self) {
        let mut waits: BTreeMap<u64, String> = BTreeMap::new();
        for look in self.asks.held.clone() {
            let owner = self.window_of_open(look).or_else(|| {
                let window = self.window_of_read(look)?;
                Some((window, "file.open".to_owned()))
            });
            if let Some((window, command)) = owner {
                waits.entry(window).or_insert(command);
            }
        }
        let over: Vec<u64> = self
            .asks
            .said
            .keys()
            .filter(|window| !waits.contains_key(window))
            .copied()
            .collect();
        for window in over {
            self.asks.said.remove(&window);
            self.notices.post(Notice {
                source: "command".into(),
                key: Some(wait_key(window)),
                clear: true,
                ..Notice::default()
            });
        }
        for (window, command) in waits {
            if self.asks.said.get(&window) == Some(&command) {
                continue;
            }
            let title = self
                .registry
                .get(&command)
                .map_or_else(|| command.clone(), |c| c.title.clone());
            let running = self.asks.abandoned();
            self.notices.post(Notice {
                source: "command".into(),
                level: Level::Warning,
                title: format!("{title} has not started"),
                text: format!(
                    "{running} opens have not ended yet: a drive or a network folder may not answer. This one waits for \
                     its turn."
                ),
                key: Some(wait_key(window)),
                ..Notice::default()
            });
            self.asks.said.insert(window, command);
        }
    }

    /// The next open's look ends with no answer, as one whose thread failed: for a test.
    #[doc(hidden)]
    pub fn lose_next_open(&mut self) {
        self.asks.lose_next = true;
    }

    /// How many looks run, how many of them nobody waits for, and how many asks wait for a place (a test reads it).
    #[doc(hidden)]
    pub fn looks_now(&self) -> (usize, usize, usize) {
        (
            self.asks.running.len(),
            self.asks.abandoned(),
            self.asks.held.len(),
        )
    }
}

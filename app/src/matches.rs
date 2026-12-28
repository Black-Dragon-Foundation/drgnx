//! The commands that go to the places of a text (`cursor.next-match`, `cursor.skip-match`, `cursor.all-matches`;
//! docs/develop/text-pane.md, "Several cursors"). In a large file the look runs on a thread of its own, and the keys go on.
//! What it found counts only while the text and the cursors are the ones that it started from; the same keys that come
//! meanwhile wait for it, so none of them is lost.

use std::collections::VecDeque;
use std::sync::mpsc;

use mynd::view::ViewModel;
use mynd::{Look, LookPlace, Looked, Obj, Scanned, TooMany};

use crate::frame::{App, Changed};
use crate::link::Msg;

/// A look that runs.
struct Running {
    number: u64,
    os: u64,
    place: LookPlace,
    got: mpsc::Receiver<Scanned>,
    /// The looks that the user asked for since.
    next: VecDeque<Look>,
}

/// The look that runs, and the number of the last one.
#[derive(Default)]
pub(crate) struct Matches {
    running: Option<Running>,
    last: u64,
}

impl App {
    /// LOOK in view VIEW of window OS.
    pub(crate) fn look_for(
        &mut self,
        os: u64,
        view: Obj<ViewModel>,
        look: Look,
    ) -> villa::Result<Changed> {
        let docs = self.docs.documents();
        if let Some(r) = &mut self.matches.running
            && r.place.view() == view
            && docs.look_holds(&r.place)
        {
            r.next.push_back(look);
            return Ok(Changed::Nothing);
        }
        // a look from before a change of the cursors or the text counts no more
        self.matches.running = None;
        match docs.look(&mut self.engine, view, look) {
            Ok(Looked::Now(changed)) => Ok(self.selected(os, Ok(changed))),
            Err(asked) => Ok(self.selected(os, Err(asked))),
            Ok(Looked::Later { place, scan }) => {
                self.matches.last += 1;
                let number = self.matches.last;
                let (tx, got) = mpsc::channel();
                let post = self.post.clone();
                let started = saman::spawn_thread("app:look", move |_| {
                    // nobody takes it when another look came in its place
                    if tx.send(scan.run()).is_ok() {
                        post.send(Msg::Matched(number));
                    }
                });
                drop(started?);
                self.matches.running = Some(Running {
                    number,
                    os,
                    place,
                    got,
                    next: VecDeque::new(),
                });
                Ok(Changed::Nothing)
            }
        }
    }

    /// Look NUMBER ended: what it found is selected, and the next one of its keys starts.
    pub(crate) fn matches_came(&mut self, number: u64) -> Changed {
        let Some(r) = self.matches.running.take_if(|r| r.number == number) else {
            return Changed::Nothing;
        };
        let Ok(found) = r.got.try_recv() else {
            return Changed::Nothing;
        };
        let docs = self.docs.documents();
        let done = docs.looked(&mut self.engine, &r.place, found);
        let went_on = matches!(done, Ok(true));
        let mut shown = self.selected(r.os, done);
        let mut next = r.next;
        while let Some(look) = next.pop_front().filter(|_| went_on) {
            match self.look_for(r.os, r.place.view(), look) {
                Ok(Changed::Nothing) => {}
                Ok(changed) => shown = changed,
                Err(e) => return self.command_failed("cursor.next-match", &e),
            }
            // the rest waits for this one
            if let Some(running) = &mut self.matches.running {
                running.next.append(&mut next);
            }
        }
        shown
    }

    /// Whether a look runs: for a test.
    #[doc(hidden)]
    pub fn is_looking(&self) -> bool {
        self.matches.running.is_some()
    }

    /// A look in window OS ended with DONE.
    fn selected(&mut self, os: u64, done: Result<bool, TooMany>) -> Changed {
        match done {
            Ok(true) => {
                self.sync_chrome();
                self.dirty(os)
            }
            Ok(false) => Changed::Nothing,
            Err(asked) => self.too_many(&asked),
        }
    }
}

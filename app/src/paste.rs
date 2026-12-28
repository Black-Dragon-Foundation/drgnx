//! A paste (`edit.paste`, docs/develop/text-pane.md). The editor's own text goes in at once. Another program's is read on
//! a thread of its own, and the keys go on: the text goes in where the cursors were at the key, when it comes. What ends
//! the wait is an event: the text, the end of its program or of its offer, an undo with nothing typed since, or the end of
//! the tab.

use std::any::Any;
use std::sync::mpsc;

use mynd::view::ViewModel;
use mynd::{Obj, PastePlace};

use crate::frame::{App, Changed};
use crate::link::Msg;

/// Reads the text that another program gives, on a thread that may wait.
pub type ReadText = Box<dyn FnOnce(&saman::Blocking) -> villa::Result<String> + Send>;

/// The text of the clipboard ([`crate::turn::Desktop::paste`]).
pub enum Pasted {
    Now(String),
    /// Another program was asked for it.
    Later {
        read: ReadText,
        /// READ ends when this is dropped.
        stop: Box<dyn Any>,
    },
}

/// A paste whose text has not come.
struct Waiting {
    number: u64,
    os: u64,
    place: PastePlace,
    got: mpsc::Receiver<villa::Result<String>>,
    _stop: Box<dyn Any>,
}

/// The pastes that wait for their text, in the order of their keys.
#[derive(Default)]
pub(crate) struct Pastes {
    waiting: Vec<Waiting>,
    last: u64,
}

impl App {
    /// GOT from the clipboard goes in at the cursors of window OS, as one step, or its place waits for it; a clipboard with
    /// no text changes nothing.
    pub(crate) fn paste_from(
        &mut self,
        b: &saman::Blocking,
        os: u64,
        got: villa::Result<Option<Pasted>>,
    ) -> Changed {
        let done = self.edited_view(os).and_then(|view| match got? {
            None => Ok(Changed::Nothing),
            Some(Pasted::Now(text)) if text.is_empty() => Ok(Changed::Nothing),
            Some(Pasted::Now(text)) => {
                let docs = self.docs.documents();
                docs.paste_text(b, &mut self.engine, view, &text)?;
                Ok(self.edited(os, view))
            }
            Some(Pasted::Later { read, stop }) => {
                self.wait_for_text(os, view, read, stop)?;
                Ok(Changed::Nothing)
            }
        });
        done.unwrap_or_else(|e| self.command_failed("edit.paste", &e))
    }

    /// The text of READ goes in later where the cursors of view VIEW in window OS are now ([`Msg::Pasted`]).
    fn wait_for_text(
        &mut self,
        os: u64,
        view: Obj<ViewModel>,
        read: ReadText,
        stop: Box<dyn Any>,
    ) -> villa::Result<()> {
        let docs = self.docs.documents();
        // the ones whose tab is closed wait for nothing
        self.pastes.waiting.retain(|w| docs.paste_open(&w.place));
        let place = docs.paste_place(view)?;
        self.pastes.last += 1;
        let number = self.pastes.last;
        let (tx, got) = mpsc::channel();
        let post = self.post.clone();
        let started = saman::spawn_thread("app:paste", move |b| {
            // nobody takes it when the paste was given up
            if tx.send(read(b)).is_ok() {
                post.send(Msg::Pasted(number));
            }
        });
        // the thread ends with the text, or with STOP
        drop(started?);
        self.pastes.waiting.push(Waiting {
            number,
            os,
            place,
            got,
            _stop: stop,
        });
        Ok(())
    }

    /// The text of paste NUMBER came, or its program will not give it.
    pub(crate) fn text_came(&mut self, b: &saman::Blocking, number: u64) -> Changed {
        let waiting = &mut self.pastes.waiting;
        let Some(i) = waiting.iter().position(|w| w.number == number) else {
            return Changed::Nothing;
        };
        let w = waiting.remove(i);
        let docs = self.docs.documents();
        let Some(text) = w.got.try_recv().ok().filter(|_| docs.paste_open(&w.place)) else {
            return Changed::Nothing;
        };
        let went_in = text.and_then(|text| {
            if text.is_empty() {
                return Ok(false);
            }
            let mut later: Vec<&mut PastePlace> =
                waiting[i..].iter_mut().map(|w| &mut w.place).collect();
            docs.paste_at(b, &mut self.engine, &w.place, &text, &mut later)
        });
        match went_in {
            Ok(true) => self.edited(w.os, w.place.view()),
            Ok(false) => Changed::Nothing,
            Err(e) => self.command_failed("edit.paste", &e),
        }
    }

    /// An undo in view VIEW gives up the newest paste there that waits, when nothing changed the text since its key.
    pub(crate) fn give_up_paste(&mut self, view: Obj<ViewModel>) -> bool {
        let waiting = &mut self.pastes.waiting;
        let Some(i) = waiting.iter().rposition(|w| w.place.view() == view) else {
            return false;
        };
        let gives_up = self.docs.documents().paste_unchanged(&waiting[i].place);
        if gives_up {
            drop(waiting.remove(i));
        }
        gives_up
    }
}

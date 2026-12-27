//! The requests of the desktop's file chooser (`skel::dialog`), one for each window: the app asks, the run loop starts
//! the call off the UI thread, and the answer comes back as a [`Msg::Chosen`]. A second ask while the window has one open
//! brings no second dialog: a notice says that one is open. A request ends with its answer (a choice, a cancel, a portal
//! that went away) or with its window.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use skel::dialog::{Answer, Ask};
use smidja::How;

use crate::frame::{App, Changed};
use crate::inbox::Post;
use crate::link::Msg;
use crate::project::Wanted;

/// What the chosen path is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Purpose {
    OpenFolder,
    OpenFile,
    NewFile,
}

impl Purpose {
    /// The command a failure is told under.
    fn command(self) -> &'static str {
        match self {
            Purpose::OpenFolder => "file.open-folder",
            Purpose::OpenFile => "file.open",
            Purpose::NewFile => "file.new",
        }
    }
}

struct Open {
    number: u64,
    purpose: Purpose,
    stop: saman::Cancel,
    /// What to ask, until the run loop takes it.
    ask: Option<Ask>,
}

/// The open requests, by window. [`App::choose`], [`App::chosen`] and [`App::end_chooser`] are its writers.
#[derive(Default)]
pub(crate) struct Chooser {
    last: u64,
    open: BTreeMap<u64, Open>,
}

/// One request for the run loop to make: ASK over window WINDOW, ended by STOP, answered with [`Request::answer`].
pub struct Request {
    pub window: u64,
    number: u64,
    pub ask: Ask,
    pub stop: saman::Cancel,
    reply: Post<Msg>,
}

impl Request {
    /// How the request ended: it wakes the UI thread.
    pub fn answer(&self, answer: Answer) {
        self.reply.send(Msg::Chosen {
            window: self.window,
            number: self.number,
            answer: Box::new(answer),
        });
    }
}

impl App {
    /// Ask for a path for PURPOSE over window OS. While the window has a request open it asks nothing and says so: the desktop's
    /// dialog cannot be raised from here.
    pub(crate) fn choose(&mut self, os: u64, purpose: Purpose, dir: Option<&Path>) -> Changed {
        // a window that closed asks nothing
        if !self.windows.contains_key(&os) {
            return Changed::Nothing;
        }
        if self.chooser.open.contains_key(&os) {
            let open = villa::Error::refused("A file dialog is open already.");
            return self.command_failed_in(os, purpose.command(), &open);
        }
        let ask = match purpose {
            Purpose::OpenFolder => Ask::Folder,
            Purpose::OpenFile => Ask::File,
            Purpose::NewFile => Ask::NewFile {
                name: "untitled".to_owned(),
                folder: dir
                    .map(Path::to_path_buf)
                    .or_else(|| self.project.as_ref().map(|p| p.root().to_path_buf())),
            },
        };
        self.chooser.last += 1;
        let open = Open {
            number: self.chooser.last,
            purpose,
            stop: saman::Cancel::new(),
            ask: Some(ask),
        };
        self.chooser.open.insert(os, open);
        Changed::Nothing
    }

    /// A request the run loop has to make, each once.
    pub fn take_chooser(&mut self) -> Option<Request> {
        let (window, open) = self
            .chooser
            .open
            .iter_mut()
            .find(|(_, o)| o.ask.is_some())?;
        Some(Request {
            window: *window,
            number: open.number,
            ask: open.ask.take()?,
            stop: open.stop.clone(),
            reply: self.post.clone(),
        })
    }

    /// The window's request ends without an answer that counts: the window is gone.
    pub(crate) fn end_chooser(&mut self, os: u64) {
        if let Some(o) = self.chooser.open.remove(&os) {
            o.stop.cancel();
        }
    }

    /// Window OS's request NUMBER ended with ANSWER. An answer with no request (its window went) is dropped.
    pub(crate) fn chosen(&mut self, os: u64, number: u64, answer: &Answer) -> Changed {
        let Some(open) = self.chooser.open.get(&os).filter(|o| o.number == number) else {
            return Changed::Nothing;
        };
        let purpose = open.purpose;
        self.chooser.open.remove(&os);
        let done = match answer {
            Answer::Cancelled => return Changed::Nothing,
            Answer::Unavailable(why) => Err(villa::Error::unavailable(why.clone())),
            Answer::Chosen(path) => match purpose {
                Purpose::OpenFolder => {
                    Ok(self.ask_open(os, "file.open-folder", Wanted::Path(path.clone())))
                }
                Purpose::OpenFile => self.open_for_user(os, path, How::Preview),
                Purpose::NewFile => {
                    self.make_file(os, path.clone());
                    Ok(Changed::Nothing)
                }
            },
        };
        done.unwrap_or_else(|e| self.command_failed(purpose.command(), &e))
    }

    /// Make the empty file PATH if it is not there, off the UI thread; then it opens in window OS ([`Msg::Created`]).
    fn make_file(&mut self, os: u64, path: PathBuf) {
        let post = self.post.clone();
        self.io.run("app:new-file", move |b| {
            eitri::create_new(b, &path, 0o644)?;
            post.send(Msg::Created { window: os, path });
            Ok(())
        });
    }
}

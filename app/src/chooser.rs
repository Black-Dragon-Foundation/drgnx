//! The one open request of the desktop's file chooser (`skel::dialog`): the app asks, the run loop starts the call
//! off the UI thread, and the answer comes back as a [`Msg::Chosen`]. A second ask while one is open brings no second
//! dialog: a notice says that one is open. The request ends with its answer (a choice, a cancel, a portal that went away) or with its window.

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
    window: u64,
    purpose: Purpose,
    stop: saman::Cancel,
    /// What to ask, until the run loop takes it.
    ask: Option<Ask>,
}

/// The open request, if any. [`App::choose`], [`App::chosen`] and [`App::end_chooser`] are its writers.
#[derive(Default)]
pub(crate) struct Chooser {
    open: Option<Open>,
}

/// One request for the run loop to make: ASK over window WINDOW, ended by STOP, answered with [`Request::answer`].
pub struct Request {
    pub window: u64,
    pub ask: Ask,
    pub stop: saman::Cancel,
    reply: Post<Msg>,
}

impl Request {
    /// How the request ended: it wakes the UI thread.
    pub fn answer(&self, answer: Answer) {
        self.reply.send(Msg::Chosen(Box::new(answer)));
    }
}

impl App {
    /// Ask for a path for PURPOSE over window OS. While a request is open it asks nothing and says so: the desktop's
    /// dialog cannot be raised from here.
    pub(crate) fn choose(&mut self, os: u64, purpose: Purpose, dir: Option<&Path>) -> Changed {
        if self.chooser.open.is_some() {
            let open = villa::Error::refused("A file dialog is open already.");
            return self.command_failed(purpose.command(), &open);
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
        self.chooser.open = Some(Open {
            window: os,
            purpose,
            stop: saman::Cancel::new(),
            ask: Some(ask),
        });
        Changed::Nothing
    }

    /// The request the run loop has to make, once.
    pub fn take_chooser(&mut self) -> Option<Request> {
        let open = self.chooser.open.as_mut()?;
        Some(Request {
            window: open.window,
            ask: open.ask.take()?,
            stop: open.stop.clone(),
            reply: self.post.clone(),
        })
    }

    /// The request ends without an answer that counts: its window is gone.
    pub(crate) fn end_chooser(&mut self, os: u64) {
        if self.chooser.open.as_ref().is_some_and(|o| o.window == os)
            && let Some(o) = self.chooser.open.take()
        {
            o.stop.cancel();
        }
    }

    /// The open request ended with ANSWER. An answer with no request (its window went) is dropped.
    pub(crate) fn chosen(&mut self, answer: &Answer) -> Changed {
        let Some(open) = self.chooser.open.take() else {
            return Changed::Nothing;
        };
        let (os, purpose) = (open.window, open.purpose);
        let done = match answer {
            Answer::Cancelled => return Changed::Nothing,
            Answer::Unavailable(why) => Err(villa::Error::unavailable(why.clone())),
            Answer::Chosen(path) => match purpose {
                Purpose::OpenFolder => {
                    Ok(self.ask_open("file.open-folder", Wanted::Path(path.clone())))
                }
                Purpose::OpenFile => self.open_tab(os, path, How::Preview),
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

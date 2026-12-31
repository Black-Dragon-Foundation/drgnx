//! The open requests of the windows (docs/develop/ui.md). A window waits for one open at most: a newer ask ends the
//! older one. Each ask starts a look of its own ([`crate::looks`]); a look that its window does not wait for any more
//! counts for nobody. While a window waits, its chrome says so, with "Cancel" (`open.cancel`).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use tokio::sync::oneshot;

use crate::frame::{App, Changed};
use crate::link::Msg;
use crate::looks::{Ends, MOST_ABANDONED};
use crate::project::{Project, Wanted};

/// What one window waits for.
struct Flight {
    look: u64,
    command: String,
    wanted: Wanted,
    /// Where the window's keys were at the ask: the answer moves them only from there.
    keys: mynd::KeysMark,
}

bod::command! {
    id: "open.cancel",
    title: "Stop opening the project",
    doc: "Stop the wait for the project or file that this window opens. An answer that comes later changes nothing.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(serde_json::json!({})),
}

/// The requests that have no answer yet. [`App::ask_open`], [`App::end_open`] and [`App::open_answered`] are its writers.
#[derive(Default)]
pub(crate) struct Opens {
    /// The open each window waits for.
    flights: BTreeMap<u64, Flight>,
    /// For each thread of a look that has not ended: it disconnects when the thread ends.
    threads: BTreeMap<u64, oneshot::Receiver<()>>,
    /// The windows whose request is not said yet, with the frame of the window that it was asked after.
    quiet: BTreeMap<u64, u64>,
}

impl Opens {
    /// What window WINDOW says it waits for: none when it asked nothing, has its answer, or cancelled, and before a
    /// frame drawn after the ask was shown.
    pub(crate) fn on_its_way(&self, window: u64) -> Option<&Wanted> {
        if self.quiet.contains_key(&window) {
            return None;
        }
        self.flights.get(&window).map(|f| &f.wanted)
    }

    /// The look of the open that window WINDOW waits for.
    pub(crate) fn look_of(&self, window: u64) -> Option<u64> {
        self.flights.get(&window).map(|f| f.look)
    }

    /// Window WINDOW waits for an open.
    pub(crate) fn has(&self, window: u64) -> bool {
        self.flights.contains_key(&window)
    }

    /// Window WINDOW asked after its frame COMMITS, and no frame since was given to the compositor.
    pub(crate) fn unsaid(&self, window: u64, commits: u64) -> bool {
        self.quiet.get(&window) == Some(&commits)
    }

    /// Window WINDOW showed its frame SHOWN: a request that was asked before it is said now.
    pub(crate) fn say(&mut self, window: u64, shown: u64) -> bool {
        let said = self.quiet.get(&window).is_some_and(|asked| *asked < shown);
        if said {
            self.quiet.remove(&window);
        }
        said
    }

    /// The thread of LOOK ended.
    pub(crate) fn ended(&mut self, look: u64) {
        self.threads.remove(&look);
    }
}

impl App {
    /// Ask to open WANTED for window WINDOW; a failure is told under the command COMMAND. It reads no file: the project
    /// opens when the answer comes ([`Msg::Opened`]). A newer request of the window ends this one. A window that is not
    /// there asks nothing: what it was asked to do in the step before it closed goes with it.
    pub(crate) fn ask_open(&mut self, window: u64, command: &str, wanted: Wanted) -> Changed {
        let Some(commits) = self.windows.get(&window).map(|w| w.commits) else {
            return Changed::Nothing;
        };
        self.end_open(window);
        let (look, now) = self.asks.ask();
        self.opens.quiet.insert(window, commits);
        let keys = self.docs.docs().keys_mark(window);
        self.opens.flights.insert(
            window,
            Flight {
                look,
                command: command.to_owned(),
                wanted,
                keys,
            },
        );
        if now {
            self.start_held_open(look);
        }
        self.opens_changed()
    }

    /// Start the thread of the open whose look is LOOK. False when no window waits for it.
    pub(crate) fn start_held_open(&mut self, look: u64) -> bool {
        let Some(wanted) = self
            .opens
            .flights
            .values()
            .find(|f| f.look == look)
            .map(|f| f.wanted.clone())
        else {
            return false;
        };
        let (recent, post) = (self.recent.clone(), self.post.clone());
        let lose = std::mem::take(&mut self.asks.lose_next);
        let (done, ended) = oneshot::channel();
        // made here and moved in: a thread that does not start says that it ended too
        let ends = Ends {
            post,
            look,
            done: Some(done),
        };
        // a thread of its own, which no end of the editor waits for: a look at a drive that does not answer never ends
        let started = saman::spawn_thread("app:open", move |b| {
            let ends = ends;
            if lose {
                return;
            }
            let project = wanted.open(b, &recent);
            ends.post.send(Msg::Opened {
                flight: look,
                project: Arc::new(project),
            });
        });
        match started {
            Ok(thread) => {
                drop(thread);
                self.opens.threads.insert(look, ended);
            }
            Err(e) => tracing::warn!("an open has no thread: {e}"),
        }
        true
    }

    /// The window that waits for the open LOOK, and the command that asked it.
    pub(crate) fn window_of_open(&self, look: u64) -> Option<(u64, String)> {
        self.opens
            .flights
            .iter()
            .find(|(_, f)| f.look == look)
            .map(|(window, f)| (*window, f.command.clone()))
    }

    /// The thread of LOOK ended: a window that still waits for it got no answer, and is told. Whether one did.
    pub(crate) fn open_ended(&mut self, look: u64) -> bool {
        self.opens.ended(look);
        let Some((window, command)) = self.window_of_open(look) else {
            return false;
        };
        let flight = self.opens.flights.remove(&window);
        self.opens.quiet.remove(&window);
        self.hurry_over(window);
        let lost = villa::Error::unavailable("The open ended with no answer.");
        if !flight.is_some_and(|f| self.root_not_opened(window, &f.wanted, &lost)) {
            self.command_failed_in(window, &command, &lost);
        }
        self.sync_chrome();
        true
    }

    /// Window WINDOW waits for WANTED and no answer comes: a made scene ([`crate::scene`]).
    pub(crate) fn hold_made_open(&mut self, window: u64, wanted: Wanted) {
        let keys = self.docs.docs().keys_mark(window);
        self.opens.flights.insert(
            window,
            Flight {
                look: 0,
                command: "project.open".into(),
                wanted,
                keys,
            },
        );
    }

    /// For a scene: window WINDOW's open of WANTED waits for a place, behind the most looks that nobody waits for.
    pub(crate) fn hold_made_held(&mut self, window: u64, wanted: Wanted) {
        for _ in 0..MOST_ABANDONED {
            let (look, _) = self.asks.ask();
            self.asks.abandon(look);
        }
        let (look, _) = self.asks.ask();
        let command = "project.open".into();
        let keys = self.docs.docs().keys_mark(window);
        self.opens.flights.insert(
            window,
            Flight {
                look,
                command,
                wanted,
                keys,
            },
        );
        self.say_held();
    }

    /// The chrome says what each window waits for.
    fn opens_changed(&mut self) -> Changed {
        self.sync_chrome();
        self.all_dirty()
    }

    /// Window WINDOW waits for no open any more: a newer ask, `open.cancel`, or the window closed. Whether it waited.
    pub(crate) fn end_open(&mut self, window: u64) -> bool {
        self.opens.quiet.remove(&window);
        self.hurry_over(window);
        let Some(f) = self.opens.flights.remove(&window) else {
            return false;
        };
        self.asks.abandon(f.look);
        true
    }

    /// Window WINDOW waits for its open no more (`open.cancel`).
    pub(crate) fn cancel_open(&mut self, window: u64) -> Changed {
        let flight = self.opens.flights.get(&window);
        let own = flight.is_some_and(|f| self.looks_for(window, &f.wanted));
        if !self.end_open(window) {
            let nothing = villa::Error::not_found("This window opens nothing now.");
            return self.command_failed_in(window, "open.cancel", &nothing);
        }
        if own {
            self.leave_project(window);
        } else {
            self.look_on(window);
        }
        self.opens_changed()
    }

    /// The look FLIGHT ended with PROJECT: it counts for the window that waits for it, and for nobody else.
    pub(crate) fn open_answered(
        &mut self,
        flight: u64,
        project: &villa::Result<Project>,
    ) -> Changed {
        let Some(window) = self
            .opens
            .flights
            .iter()
            .find(|(_, f)| f.look == flight)
            .map(|(window, _)| *window)
        else {
            return Changed::Nothing;
        };
        let Some(f) = self.opens.flights.remove(&window) else {
            return Changed::Nothing;
        };
        self.opens.quiet.remove(&window);
        let root = project.as_ref().ok().map(Project::root);
        // a question of the project that comes takes the keys: they stay free for it
        let asks = self.hurry_answered(window, flight, root);
        match project {
            Ok(project) => {
                // asked before the project opens: what it closes takes no focus of the user with it
                let stayed = self.docs.docs().keys_stayed(window, &f.keys);
                let own = self.looks_for(window, &f.wanted);
                let file = project.file().map(Path::to_path_buf);
                // a file does not change the project of a window that has one
                if file.is_some() && !own && self.root_at(window).is_some() {
                    self.look_on(window);
                } else {
                    let comes = self.comes_as(window, &f.command, &f.wanted, project.root());
                    self.opened_as(Some(window), project.clone(), comes);
                }
                if let Some(file) = file
                    && let Err(e) = self.open_tab(window, &file, smidja::How::Pin)
                {
                    return self.command_failed(&f.command, &e);
                }
                // the window that asked: to the text of its current tab, or with none to what takes the focus; a user
                // who went elsewhere in the meantime stays there. A start gave the keys to what had them
                if stayed && asks {
                    self.docs.documents().clear_focus(window);
                } else if stayed && !own {
                    let tab = self.current_tab(window);
                    self.keys_to(window, tab);
                }
                self.all_dirty()
            }
            Err(e) if self.root_not_opened(window, &f.wanted, e) => self.all_dirty(),
            Err(e) => {
                let out = self.command_failed(&f.command, e);
                self.sync_chrome();
                out
            }
        }
    }

    /// Wait until every file job sent before this call has run and every open has its answer in the inbox (a test or a
    /// tool; never the UI thread).
    pub fn flush_io(&mut self) {
        self.io.flush();
        for ended in std::mem::take(&mut self.opens.threads).into_values() {
            // nothing is sent: it ends when the thread drops its end
            self.io.wait(ended);
        }
    }
}

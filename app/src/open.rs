//! The open requests of the windows (docs/develop/ui.md). A window waits for one open at most: a newer ask ends the
//! older one. Each ask starts a look of its own ([`crate::looks`]); a look that its window does not wait for any more
//! counts for nobody. While a window waits, its chrome says so, with "Cancel" (`open.cancel`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use tidindi::{DedupTag, Level, Notice};

use crate::frame::{App, Changed};
use crate::link::Msg;
use crate::looks::Ends;
use crate::project::{Project, Wanted};

/// What one window waits for.
struct Flight {
    look: u64,
    command: String,
    wanted: Wanted,
}

bod::command! {
    id: "open.cancel",
    title: "Cancel the open",
    doc: "Stop the wait for the project or file that this window opens. An answer that comes later changes nothing.",
    args: bod::ArgSpec::NONE,
    exposure: bod::Exposure::Palette,
    handler: |_cx, _args| Ok(serde_json::json!({})),
}

/// What makes window WINDOW's notice of a waiting open the same notice again.
fn wait_key(window: u64) -> DedupTag {
    DedupTag(format!("open-waits:{window}"))
}

/// The requests that have no answer yet. [`App::ask_open`], [`App::end_open`] and [`App::open_answered`] are its writers.
#[derive(Default)]
pub(crate) struct Opens {
    /// The open each window waits for.
    flights: BTreeMap<u64, Flight>,
    /// The tasks of the looks whose threads have not ended, by look.
    tasks: BTreeMap<u64, saman::Task<()>>,
    /// The windows whose request is not said yet, with the frame of the window that it was asked after.
    quiet: BTreeMap<u64, u64>,
    /// The windows whose notice says that their open waits.
    said: BTreeSet<u64>,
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
        self.tasks.remove(&look);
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
        self.opens.flights.insert(
            window,
            Flight {
                look,
                command: command.to_owned(),
                wanted,
            },
        );
        if now {
            self.start_held_open(look);
        } else {
            self.look_waits(window, command);
        }
        self.opens_changed()
    }

    /// Start the thread of the open whose look is LOOK. False when no window waits for it.
    pub(crate) fn start_held_open(&mut self, look: u64) -> bool {
        let Some((window, wanted)) = self
            .opens
            .flights
            .iter()
            .find(|(_, f)| f.look == look)
            .map(|(window, f)| (*window, f.wanted.clone()))
        else {
            return false;
        };
        self.unsay_wait(window);
        let (recent, post) = (self.recent.clone(), self.post.clone());
        let task = self.io.spawn("app:open", async move {
            let looked = saman::spawn_blocking("app:open", move |b| {
                let _ends = Ends {
                    post: post.clone(),
                    look,
                };
                let project = wanted.open(b, &recent);
                post.send(Msg::Opened {
                    flight: look,
                    project: Arc::new(project),
                });
            });
            drop(looked.await);
        });
        self.opens.tasks.insert(look, task);
        true
    }

    /// Window WINDOW waits for WANTED and no answer comes: a made scene ([`crate::scene`]).
    pub(crate) fn hold_made_open(&mut self, window: u64, wanted: Wanted) {
        self.opens.flights.insert(
            window,
            Flight {
                look: 0,
                command: "project.open".into(),
                wanted,
            },
        );
    }

    /// The chrome says what each window waits for.
    fn opens_changed(&mut self) -> Changed {
        self.sync_chrome();
        self.all_dirty()
    }

    /// Window WINDOW waits for no open any more: a newer ask, `open.cancel`, or the window closed. Whether it waited.
    pub(crate) fn end_open(&mut self, window: u64) -> bool {
        self.unsay_wait(window);
        self.opens.quiet.remove(&window);
        let Some(f) = self.opens.flights.remove(&window) else {
            return false;
        };
        self.asks.abandon(f.look);
        true
    }

    /// Window WINDOW waits for its open no more (`open.cancel`).
    pub(crate) fn cancel_open(&mut self, window: u64) -> Changed {
        if !self.end_open(window) {
            let nothing = villa::Error::not_found("This window opens nothing now.");
            return self.command_failed_in(window, "open.cancel", &nothing);
        }
        self.opens_changed()
    }

    /// The notice of a request of window WINDOW that waits for a place.
    pub(crate) fn look_waits(&mut self, window: u64, command: &str) {
        self.opens.said.insert(window);
        let title = self
            .registry
            .get(command)
            .map_or_else(|| command.to_owned(), |c| c.title.clone());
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
    }

    /// Window WINDOW's open waits no more, or it is not the window's newest request any more.
    pub(crate) fn unsay_wait(&mut self, window: u64) {
        if self.opens.said.remove(&window) {
            self.notices.post(Notice {
                source: "command".into(),
                key: Some(wait_key(window)),
                clear: true,
                ..Notice::default()
            });
        }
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
        self.unsay_wait(window);
        match project {
            Ok(project) => self.opened(project.clone()),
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
        for task in std::mem::take(&mut self.opens.tasks).into_values() {
            self.io.wait(task);
        }
    }
}

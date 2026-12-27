//! The open requests of the windows (docs/develop/ui.md). A request names the window that asked and has a number; a
//! window's newest number is the only one whose answer counts, and the answer of a closed window counts for nobody. A
//! path that is being opened already is not asked a second time: the window waits for the answer that is on its way.
//! While a window waits, its chrome says so, with "Cancel" (`open.cancel`): the window stops the wait, and the answer
//! counts for nobody. A look that nobody waits for takes no new waiter, so a new ask of the path looks again.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use tidindi::{DedupTag, Level, Notice};

use crate::frame::{App, Changed};
use crate::link::Msg;
use crate::project::{Project, Wanted};

/// The threads that find the project of an open request. A request on a mount that hangs keeps its thread until the
/// kernel lets go; it keeps none of the files' class, which the other jobs use.
static OPENS: saman::blocking::Class = saman::blocking::Class::new("open", 4, 64);

/// One window's request: the window, the request's number, and the command a failure is told under.
struct Waiter {
    window: u64,
    number: u64,
    command: String,
}

/// One look at the file system on its way, and who waits for it.
struct Flight {
    number: u64,
    wanted: Wanted,
    waiters: Vec<Waiter>,
    /// None once [`App::flush_io`] has waited for it.
    task: Option<saman::Task<()>>,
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

/// The requests that have no answer yet. [`App::ask_open`], [`App::open_answered`] and [`Opens::window_closed`] are its
/// writers.
#[derive(Default)]
pub(crate) struct Opens {
    last: u64,
    /// The number of each window's newest request, until its answer is taken.
    newest: BTreeMap<u64, u64>,
    flights: Vec<Flight>,
    /// The windows whose notice says that their open waits.
    said: BTreeSet<u64>,
}

impl Opens {
    /// No answer counts for window WINDOW any more.
    pub(crate) fn window_closed(&mut self, window: u64) {
        self.newest.remove(&window);
    }

    /// What window WINDOW waits for: none when it asked nothing, has its answer, or cancelled.
    pub(crate) fn on_its_way(&self, window: u64) -> Option<&Wanted> {
        let number = *self.newest.get(&window)?;
        self.flights
            .iter()
            .find(|f| f.waiters.iter().any(|w| w.number == number))
            .map(|f| &f.wanted)
    }
}

impl App {
    /// Ask to open WANTED for window WINDOW; a failure is told under the command COMMAND. It reads no file: the project
    /// opens when the answer comes ([`Msg::Opened`]). A newer request of the window ends this one. A window that is not
    /// there asks nothing: what it was asked to do in the step before it closed goes with it.
    pub(crate) fn ask_open(&mut self, window: u64, command: &str, wanted: Wanted) -> Changed {
        if !self.windows.contains_key(&window) {
            return Changed::Nothing;
        }
        self.unsay_wait(window);
        self.opens.last += 1;
        let number = self.opens.last;
        self.opens.newest.insert(window, number);
        let waiter = Waiter {
            window,
            number,
            command: command.to_owned(),
        };
        if let Some(f) = self
            .opens
            .flights
            .iter_mut()
            .find(|f| f.wanted == wanted && !f.waiters.is_empty())
        {
            f.waiters.push(waiter);
            return self.opens_changed();
        }
        let running = self
            .opens
            .flights
            .iter()
            .filter(|f| f.task.as_ref().is_some_and(|t| !t.is_finished()))
            .count();
        let (recent, post, asked) = (self.recent.clone(), self.post.clone(), wanted.clone());
        let task = self.io.spawn("app:open", async move {
            let project = OPENS
                .run("app:open", move |b| asked.open(b, &recent))
                .await
                .and_then(|project| project);
            post.send(Msg::Opened {
                flight: number,
                project: Arc::new(project),
            });
        });
        self.opens.flights.push(Flight {
            number,
            wanted,
            waiters: vec![waiter],
            task: Some(task),
        });
        if running >= OPENS.threads() {
            self.open_waits(window, command, running);
        }
        self.opens_changed()
    }

    /// Window WINDOW waits for WANTED and no answer comes: a made scene ([`crate::scene`]).
    pub(crate) fn hold_made_open(&mut self, window: u64, wanted: Wanted) {
        self.opens.last += 1;
        let number = self.opens.last;
        self.opens.newest.insert(window, number);
        self.opens.flights.push(Flight {
            number,
            wanted,
            waiters: vec![Waiter {
                window,
                number,
                command: "project.open".into(),
            }],
            task: None,
        });
    }

    /// The chrome says what each window waits for.
    fn opens_changed(&mut self) -> Changed {
        self.sync_chrome();
        self.all_dirty()
    }

    /// Window WINDOW waits for its open no more (`open.cancel`).
    pub(crate) fn cancel_open(&mut self, window: u64) -> Changed {
        let Some(number) = self.opens.newest.remove(&window) else {
            return Changed::Nothing;
        };
        for f in &mut self.opens.flights {
            f.waiters.retain(|w| w.number != number);
        }
        self.unsay_wait(window);
        self.opens_changed()
    }

    /// The notice of a request that waits for a thread.
    fn open_waits(&mut self, window: u64, command: &str, running: usize) {
        self.opens.said.insert(window);
        let title = self
            .registry
            .get(command)
            .map_or_else(|| command.to_owned(), |c| c.title.clone());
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

    /// The look FLIGHT ended with PROJECT: it counts for the windows whose newest request waits for it, and for nobody
    /// else.
    pub(crate) fn open_answered(
        &mut self,
        flight: u64,
        project: &villa::Result<Project>,
    ) -> Changed {
        let Some(at) = self.opens.flights.iter().position(|f| f.number == flight) else {
            return Changed::Nothing;
        };
        let mut commands = Vec::new();
        for w in self.opens.flights.remove(at).waiters {
            if self.opens.newest.get(&w.window) == Some(&w.number) {
                self.opens.newest.remove(&w.window);
                self.unsay_wait(w.window);
                commands.push(w.command);
            }
        }
        if commands.is_empty() {
            return Changed::Nothing;
        }
        match project {
            Ok(project) => self.opened(project.clone()),
            Err(e) => {
                let mut out = Changed::Nothing;
                for command in commands {
                    out = self.command_failed(&command, e);
                }
                self.sync_chrome();
                out
            }
        }
    }

    /// The looks of PATH that are on their way (a test reads it).
    pub fn open_looks(&self, path: &std::path::Path) -> usize {
        self.opens
            .flights
            .iter()
            .filter(|f| matches!(&f.wanted, Wanted::Path(p) if p == path))
            .count()
    }

    /// Wait until every file job sent before this call has run and every open has its answer in the inbox (a test or a
    /// tool; never the UI thread).
    pub fn flush_io(&mut self) {
        self.io.flush();
        for f in &mut self.opens.flights {
            if let Some(task) = f.task.take() {
                self.io.wait(task);
            }
        }
    }
}

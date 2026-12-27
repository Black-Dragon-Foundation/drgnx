//! The open requests of the windows (docs/develop/ui.md). A request names the window that asked and has a number; a
//! window's newest number is the only one whose answer counts, and the answer of a closed window counts for nobody. A
//! path that is being opened already is not asked a second time: the window waits for the answer that is on its way.
//! While a window waits, its chrome says so, with "Cancel" (`open.cancel`): the window stops the wait, and the answer
//! counts for nobody. A window that cancelled a look does not join it again, and a look that nobody waits for takes no
//! new waiter, so a new ask of the path looks again. A path has two looks at most ([`MOST_LOOKS`]): the next ask joins
//! the newer one, so one hung path never takes every thread. A look that nobody waits for and that no thread has taken
//! is dropped.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use tidindi::{DedupTag, Level, Notice};

use crate::frame::{App, Changed};
use crate::link::Msg;
use crate::project::{Project, Wanted};

/// The threads that find the project of an open request. A request on a mount that hangs keeps its thread until the
/// kernel lets go; it keeps none of the files' class, which the other jobs use.
static OPENS: saman::blocking::Class = saman::blocking::Class::new("open", 4, 64);

/// The most looks of one path that are on their way at once.
const MOST_LOOKS: usize = 2;

/// A look's state: no thread has it, a thread runs it, or it was dropped before one took it.
const QUEUED: u8 = 0;
const RUNS: u8 = 1;
const DROPPED: u8 = 2;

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
    /// The windows that cancelled this look: they do not join it again.
    cancelled: BTreeSet<u64>,
    /// [`QUEUED`], [`RUNS`] or [`DROPPED`].
    state: Arc<AtomicU8>,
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
    /// The windows whose newest request is not said yet, with the frame of the window that it was asked after.
    quiet: BTreeMap<u64, u64>,
    flights: Vec<Flight>,
    /// The windows whose notice says that their open waits.
    said: BTreeSet<u64>,
}

impl Opens {
    /// No answer counts for window WINDOW any more.
    pub(crate) fn window_closed(&mut self, window: u64) {
        self.newest.remove(&window);
        self.quiet.remove(&window);
        self.take_out(window);
        self.sweep();
    }

    /// Window WINDOW waits in no look any more. The numbers of the looks it waited in.
    fn take_out(&mut self, window: u64) -> Vec<u64> {
        let mut was = Vec::new();
        for f in &mut self.flights {
            let waiters = f.waiters.len();
            f.waiters.retain(|w| w.window != window);
            if f.waiters.len() < waiters {
                was.push(f.number);
            }
        }
        was
    }

    /// Drop the looks that nobody waits for and that no thread has taken: they give their places back. A look that runs
    /// stays, and is counted.
    fn sweep(&mut self) {
        self.flights.retain(|f| {
            !f.waiters.is_empty()
                || f.task.is_none()
                || f.state
                    .compare_exchange(QUEUED, DROPPED, Ordering::SeqCst, Ordering::SeqCst)
                    .is_err()
        });
    }

    /// What window WINDOW says it waits for: none when it asked nothing, has its answer, or cancelled, and before a
    /// frame drawn after the ask was shown.
    pub(crate) fn on_its_way(&self, window: u64) -> Option<&Wanted> {
        if self.quiet.contains_key(&window) {
            return None;
        }
        let number = *self.newest.get(&window)?;
        self.flights
            .iter()
            .find(|f| f.waiters.iter().any(|w| w.number == number))
            .map(|f| &f.wanted)
    }
}

impl Opens {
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
        if let Some(w) = self.windows.get(&window) {
            self.opens.quiet.insert(window, w.commits);
        }
        let was = self.opens.take_out(window);
        let waiter = Waiter {
            window,
            number,
            command: command.to_owned(),
        };
        let looks = self
            .opens
            .flights
            .iter()
            .filter(|f| f.wanted == wanted)
            .count();
        // the newest look of the path, when this window may wait for its answer
        let join = self
            .opens
            .flights
            .iter_mut()
            .rfind(|f| f.wanted == wanted)
            .filter(|f| {
                looks >= MOST_LOOKS
                    || (!f.cancelled.contains(&window)
                        && (!f.waiters.is_empty() || was.contains(&f.number)))
            });
        if let Some(f) = join {
            f.waiters.push(waiter);
            self.opens.sweep();
            return self.opens_changed();
        }
        self.opens.sweep();
        let running = self
            .opens
            .flights
            .iter()
            .filter(|f| f.task.as_ref().is_some_and(|t| !t.is_finished()))
            .count();
        let (recent, post, asked) = (self.recent.clone(), self.post.clone(), wanted.clone());
        let state = Arc::new(AtomicU8::new(QUEUED));
        let taken = state.clone();
        let task = self.io.spawn("app:open", async move {
            let project = OPENS
                .run("app:open", move |b| {
                    // a look that was dropped before this thread took it reads nothing
                    taken
                        .compare_exchange(QUEUED, RUNS, Ordering::SeqCst, Ordering::SeqCst)
                        .map_err(|_| villa::Error::internal("The open was cancelled."))?;
                    asked.open(b, &recent)
                })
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
            cancelled: BTreeSet::new(),
            state,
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
            cancelled: BTreeSet::new(),
            state: Arc::default(),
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
        if self.opens.newest.remove(&window).is_none() {
            let nothing = villa::Error::not_found("This window opens nothing now.");
            return self.command_failed_in(window, "open.cancel", &nothing);
        }
        self.opens.quiet.remove(&window);
        let was = self.opens.take_out(window);
        for f in self
            .opens
            .flights
            .iter_mut()
            .filter(|f| was.contains(&f.number))
        {
            f.cancelled.insert(window);
        }
        self.opens.sweep();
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
                self.opens.quiet.remove(&w.window);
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

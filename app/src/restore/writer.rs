//! The thread that writes the remembered places (docs/develop/restore.md, "The writer").
//!
//! The UI thread gives it changes and never waits for it. [`Writer`] has all that is remembered in one value, which a change
//! enters at once, and a list of the changes that are not written yet, one for each subject: while the disk is slow, a newer
//! change takes the place of an older one and nothing grows. The thread takes the whole list and writes it as one group.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use skra::Trouble;
use skra::places::{Change, PROJECTS_AWAY, Panel, PlacesLog, WINDOWS_AWAY, Whole};
use tidindi::{DedupTag, Level, Life, Notice, Notices};

/// How long the end of the editor waits for the last write: the disk may be gone, and nothing tells that.
const LAST_WRITE: Duration = Duration::from_secs(5);

/// What two changes of have only the newer one.
#[derive(Clone, PartialEq, Eq, Debug)]
enum Subject {
    Frame(u64),
    Inside(u64),
    View(u64),
    Panel(u64, Panel),
    Gone(u64),
    Front,
    /// What is away for a project.
    Root(PathBuf),
    Ran,
    /// Whether the start, and the run, are good.
    Run,
    Next,
    Session,
}

impl Subject {
    fn of(change: &Change) -> Subject {
        match change {
            Change::Frame { window, .. } => Subject::Frame(window.0),
            Change::Inside { window, .. } => Subject::Inside(window.0),
            Change::View { tab, .. } => Subject::View(tab.0),
            Change::Panel { window, panel, .. } => Subject::Panel(window.0, *panel),
            Change::Gone(window) => Subject::Gone(window.0),
            Change::Front(_) => Subject::Front,
            Change::Away(away) => Subject::Root(away.root.clone()),
            Change::Back { root } => Subject::Root(root.clone()),
            Change::Ran(_) => Subject::Ran,
            Change::Trying(_) | Change::Good | Change::Ended(_) => Subject::Run,
            Change::Next(_) => Subject::Next,
            Change::Session(_) => Subject::Session,
        }
    }
}

/// Something that waits until the changes before it are on the disk, or were refused by it.
type After = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct State {
    whole: Whole,
    /// The changes that are not written, in the order of their last value.
    pending: Vec<(Subject, Change)>,
    /// They must be on the disk, not only with the system.
    sync: bool,
    /// What was remembered before must go from the disk.
    forget: bool,
    after: Vec<After>,
    /// How many projects that are away, and windows of each, are kept.
    counts: (usize, usize),
}

/// What the thread takes at one time.
#[derive(Default)]
struct Work {
    changes: Vec<Change>,
    sync: bool,
    forget: bool,
    after: Vec<After>,
}

/// The remembered places, and the thread that writes them. With no thread they are only in memory.
#[derive(Default)]
pub(crate) struct Writer {
    state: Arc<Mutex<State>>,
    thread: Option<Thread>,
}

struct Thread {
    wake: Sender<()>,
    /// It disconnects when the thread has ended.
    ended: Receiver<()>,
}

impl Writer {
    /// WHOLE is remembered, and LOG gets each change of it. NOTICES says a write that fails.
    pub(crate) fn start(
        log: PlacesLog,
        whole: Whole,
        notices: Arc<Notices>,
    ) -> villa::Result<Writer> {
        let state = Arc::new(Mutex::new(State {
            whole,
            counts: (PROJECTS_AWAY, WINDOWS_AWAY),
            ..State::default()
        }));
        let (wake, woken) = mpsc::channel();
        let (done, ended) = mpsc::channel();
        let of = state.clone();
        drop(saman::spawn_thread("app:places", move |b| {
            write(b, log, &of, &woken, &notices);
            drop(done);
        })?);
        Ok(Writer {
            state,
            thread: Some(Thread { wake, ended }),
        })
    }

    /// What is remembered now.
    pub(crate) fn read<T>(&self, f: impl FnOnce(&Whole) -> T) -> T {
        f(&saman::lock(&self.state).whole)
    }

    /// CHANGES are remembered from now on, together. SYNC: a loss of power does not lose them.
    pub(crate) fn give(&self, changes: Vec<Change>, sync: bool) {
        self.put(changes, |s| s.sync |= sync);
    }

    /// [`Writer::give`] with a sync, then AFTER on the writing thread, also when the disk refuses.
    pub(crate) fn give_then(&self, changes: Vec<Change>, after: impl FnOnce() + Send + 'static) {
        if self.thread.is_none() {
            self.put(changes, |_| {});
            return after();
        }
        self.put(changes, |s| {
            s.sync = true;
            s.after.push(Box::new(after));
        });
    }

    /// [`Writer::give`], and nothing that was remembered before CHANGES is on the disk after it.
    pub(crate) fn forget(&self, changes: Vec<Change>) {
        self.put(changes, |s| s.forget = true);
    }

    /// Keep PROJECTS projects that are away, and WINDOWS windows of each, from now on. The names of those that go leave
    /// the disk with the next write, which comes at once.
    pub(crate) fn keep(&self, projects: usize, windows: usize) {
        let mut s = saman::lock(&self.state);
        s.counts = (projects, windows);
        if !s.keep_counts() {
            return;
        }
        s.forget = true;
        drop(s);
        if let Some(thread) = &self.thread {
            saman::delivered(thread.wake.send(()), "the places");
        }
    }

    fn put(&self, changes: Vec<Change>, how: impl FnOnce(&mut State)) {
        let mut s = saman::lock(&self.state);
        for change in &changes {
            s.whole.apply(change);
        }
        // a project that goes for the count goes from the disk too: a higher count must not bring it back
        s.forget |= s.keep_counts();
        let Some(thread) = &self.thread else {
            return;
        };
        for change in changes {
            let subject = Subject::of(&change);
            s.pending.retain(|(of, _)| *of != subject);
            s.pending.push((subject, change));
        }
        how(&mut s);
        drop(s);
        saman::delivered(thread.wake.send(()), "the places");
    }

    /// The changes so far are written, and the thread ends. It waits at most 5 seconds.
    pub(crate) fn end(&mut self, b: &saman::Blocking) {
        let Some(Thread { wake, ended }) = self.thread.take() else {
            return;
        };
        drop(wake);
        if let Err(mpsc::RecvTimeoutError::Timeout) = saman::recv_timeout(b, &ended, LAST_WRITE) {
            tracing::warn!("the editor ends while its places are written");
        }
    }
}

impl State {
    /// The places keep to the counts; whether any went. With no counts set yet nothing goes.
    fn keep_counts(&mut self) -> bool {
        let (projects, windows) = self.counts;
        projects > 0 && self.whole.keep(projects, windows)
    }
}

fn take(state: &Mutex<State>) -> Work {
    let mut s = saman::lock(state);
    Work {
        changes: std::mem::take(&mut s.pending)
            .into_iter()
            .map(|(_, c)| c)
            .collect(),
        sync: std::mem::take(&mut s.sync),
        forget: std::mem::take(&mut s.forget),
        after: std::mem::take(&mut s.after),
    }
}

/// The thread: one group for each time that it is woken, until the editor lets it go.
fn write(
    b: &saman::Blocking,
    mut log: PlacesLog,
    state: &Mutex<State>,
    woken: &Receiver<()>,
    notices: &Notices,
) {
    // whether the last write failed, and whether one without a sync came since the last sync
    let (mut failed, mut loose) = (false, false);
    loop {
        let more = saman::recv(b, woken).is_ok();
        let work = take(state);
        let asks = !work.changes.is_empty() || work.forget || (work.sync && loose);
        // the last chance for what a disk refused
        if asks || (failed && !more) {
            let all = || saman::lock(state).whole.clone();
            let done = if work.forget {
                log.forget(b, &all())
            } else if log.wants_whole() {
                log.anew(b, &all())
            } else {
                log.append(b, &work.changes, work.sync)
            };
            loose = done.is_ok() && !work.sync && (loose || !work.changes.is_empty());
            match done {
                Ok(()) => {
                    if failed {
                        notices.post(refused(None));
                    }
                }
                Err(e) => {
                    tracing::warn!("the places were not written: {e}");
                    if !failed {
                        notices.post(refused(Some(&Trouble::of(&e))));
                    }
                    failed = true;
                    // a page that was to be forgotten is still there: the next write takes it away
                    if work.forget {
                        saman::lock(state).forget = true;
                    }
                    for after in work.after {
                        after();
                    }
                    if !more {
                        break;
                    }
                    continue;
                }
            }
            failed = false;
        }
        for after in work.after {
            after();
        }
        if !more {
            break;
        }
    }
    if !failed
        && saman::lock(state).whole.ended.is_some()
        && let Err(e) = log.ended(b)
    {
        tracing::warn!("the places of the version before were not removed: {e}");
    }
}

/// The notice that a write failed for the reason WHY; none: the places are written again.
pub(crate) fn refused(why: Option<&Trouble>) -> Notice {
    let lost = "If drgnx starts again, newer tabs and places can be missing.";
    Notice {
        source: "editor".into(),
        level: Level::Warning,
        life: Life::Condition,
        title: "drgnx cannot remember your tabs now".to_owned(),
        text: match why {
            None => String::new(),
            Some(Trouble::DiskFull) => {
                format!("The disk is full. {lost} Free some space.")
            }
            Some(why) => {
                let why = why.to_string();
                let why = why.trim_end_matches('.');
                let mut chars = why.chars();
                let first = chars.next().map(|c| c.to_uppercase().to_string());
                format!("{}{}. {lost}", first.unwrap_or_default(), chars.as_str())
            }
        },
        clear: why.is_none(),
        key: Some(DedupTag("places:refused".to_owned())),
        ..Notice::default()
    }
}

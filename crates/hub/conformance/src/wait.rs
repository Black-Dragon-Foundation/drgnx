//! The harness's waits, as events (`drgnx/AGENTS.md`, "Events, not timers"): a process that ends (a pidfd, a kqueue), a
//! file or folder that changed (the OS's word, `notify`). Each wait takes a bound: the scenario's own limit, so a hub
//! that never answers still ends the step. The bound is the only timer in here, and it is one wait, typed at its call.
//!
//! The wait for a process is `draugr::exit::ends` (the one owner, blocking and with a bound); the folder watch is here.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::Duration;

/// A step's result: its failure is the sentence the report shows.
pub type Res<T> = Result<T, String>;

/// What a wait on a folder came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Heard {
    /// The OS said that something changed.
    Word,
    /// The bound passed first.
    Bound,
    /// The watch is gone.
    Gone,
}

/// Whether the process PID has ended, waiting up to WITHIN (none: for ever). A pid that is gone already has ended. A
/// process that cannot be watched (a system with no pidfd) stops the run: the harness never guesses by looking again
/// on a clock. One owner of the exit wait: `draugr::exit::ends` (a pidfd on Linux, a kqueue on macOS).
pub fn ends(pid: u32, within: Option<Duration>) -> bool {
    draugr::exit::ends(i32::try_from(pid).unwrap_or(0), within)
        .unwrap_or_else(|e| panic!("watch of process {pid}: {e}"))
}

/// The OS's word that something in some folders changed. It tells only that a change came; the reader looks again.
pub struct Folder {
    _os: notify::RecommendedWatcher,
    rx: Receiver<()>,
}

impl Folder {
    /// Watch DIRS (a folder, not its tree). Made before the first look, so no change in between is missed.
    pub(crate) fn of(dirs: &[PathBuf]) -> Res<Folder> {
        use notify::Watcher;
        let (tx, rx) = channel();
        let mut os = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let access = matches!(&res, Ok(e) if matches!(e.kind, notify::EventKind::Access(_)));
            if !access && tx.send(()).is_err() {
                // the harness step ended: nobody reads the word
            }
        })
        .map_err(|e| format!("the OS watch: {e}"))?;
        for d in dirs {
            os.watch(d, notify::RecursiveMode::NonRecursive)
                .map_err(|e| format!("cannot watch {}: {e}", d.display()))?;
        }
        Ok(Folder { _os: os, rx })
    }

    /// Wait for a word, up to WITHIN (none: for ever), and take the ones that came with it.
    pub fn word(&self, b: &saman::Blocking, within: Option<Duration>) -> Heard {
        let got = match within {
            // timer: deadline — the scenario's own bound on this wait; a word from the folder ends it sooner
            Some(d) => match saman::recv_timeout(b, &self.rx, d) {
                Ok(()) => Heard::Word,
                Err(RecvTimeoutError::Timeout) => Heard::Bound,
                Err(RecvTimeoutError::Disconnected) => Heard::Gone,
            },
            None => match saman::recv(b, &self.rx) {
                Ok(()) => Heard::Word,
                Err(_) => Heard::Gone,
            },
        };
        while self.rx.try_recv().is_ok() {}
        got
    }
}

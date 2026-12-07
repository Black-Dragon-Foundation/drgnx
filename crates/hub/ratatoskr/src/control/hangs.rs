//! The hang count: the restarts a hang caused (docs/develop/hub.md, "The control plane").
//!
//! A hub that hangs is restarted by its service manager (systemd's `WatchdogSec`) because the control thread stopped its
//! `WATCHDOG=1` pings. Without a limit that could loop: a hub that hangs at each start would be restarted for ever. So the
//! hub keeps a small file, `<state>/hub/hang-restarts`, one unix time (seconds) a line: a line is added when the pings
//! stop, and removed when they come back (the stall ended before the restart). A hub that starts with [`LIMIT`] lines from
//! the last [`WINDOW_SECS`] keeps pinging in a stall and only dumps and reports, until the user restarts it
//! (`restart` on the control socket clears the file).
//!
//! The control thread is the file's one writer; the next hub start reads it.

use std::path::{Path, PathBuf};

/// The most restarts of hangs in [`WINDOW_SECS`].
pub const LIMIT: usize = 3;

/// The window the limit counts in: 60 minutes.
pub const WINDOW_SECS: u64 = 3600;

/// The file's size limit when it is read.
const CAP: u64 = 64 * 1024;

pub struct Hangs {
    path: PathBuf,
}

impl Hangs {
    /// The count in `<state_dir>/hang-restarts`.
    pub fn new(state_dir: &Path) -> Hangs {
        Hangs {
            path: state_dir.join("hang-restarts"),
        }
    }

    fn lines(&self) -> Vec<u64> {
        eitri::read_string(&self.path, CAP)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.trim().parse().ok())
            .collect()
    }

    fn write(&self, times: &[u64]) {
        let text: String = times.iter().map(|t| format!("{t}\n")).collect();
        if let Err(e) = eitri::fs::write(&self.path, text.as_bytes()) {
            tracing::warn!(
                "the hang count {} was not written: {e}",
                self.path.display()
            );
        }
    }

    /// The restarts of hangs in the hour before NOW (unix seconds).
    pub fn recent(&self, now: u64) -> usize {
        self.lines()
            .iter()
            .filter(|t| now.saturating_sub(**t) < WINDOW_SECS)
            .count()
    }

    /// The pings stopped at NOW: one more restart may follow.
    pub fn add(&self, now: u64) {
        let mut times = self.lines();
        times.push(now);
        self.write(&times);
    }

    /// The pings came back: the last line goes.
    pub fn remove_last(&self) {
        let mut times = self.lines();
        times.pop();
        self.write(&times);
    }

    /// The user restarted the hub: the count starts again.
    pub fn clear(&self) {
        self.write(&[]);
    }
}

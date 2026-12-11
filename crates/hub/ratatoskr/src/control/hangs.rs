//! The hang count: the restarts a hang caused (docs/develop/hub.md, "The control plane").
//!
//! A hub that hangs is restarted by its service manager (systemd's `WatchdogSec`) because the control thread stopped its
//! `WATCHDOG=1` pings. Without a limit that could loop: a hub that hangs at each start would be restarted for ever. So the
//! hub keeps a small file, `<state>/hub/hang-restarts`, one unix time (seconds) a line: a line is added when the pings
//! stop, and removed when they come back (the stall ended before the restart). A hub that starts with [`LIMIT`] lines from
//! the last [`WINDOW_SECS`] keeps pinging in a stall and only dumps and reports, until the user restarts it
//! (`restart` on the control socket clears the file).
//!
//! One owner, one writer: the control thread owns the list, in memory, and reads the file once, at the start. The file is
//! a write-behind copy: each change sends the whole list to a record thread (`hub-control-record`) through a bounded,
//! lossy channel, and that thread writes it (the write fsyncs). The control thread never reads or writes a file on a
//! request path or in its watchdog: a slow disk, which often causes a stall, must not stop `ping`, `status` and the
//! watchdog with it. The same thread writes the stall record ([`Hangs::stall`], `<state>/hub/last-stall.txt`) at the
//! start of an episode, before the service manager's kill.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};

/// The most restarts of hangs in [`WINDOW_SECS`].
pub const LIMIT: usize = 3;

/// The window the limit counts in: 60 minutes.
pub const WINDOW_SECS: u64 = 3600;

/// The file's size limit when it is read.
const CAP: u64 = 64 * 1024;

/// What the record thread is asked to write.
pub enum Out {
    /// The whole hang list.
    Times(Vec<u64>),
    /// The text of the stall record.
    Stall(String),
}

/// How many requests wait for the record thread before the control thread drops one.
const WAITING: usize = 16;

pub struct Hangs {
    times: Vec<u64>,
    out: SyncSender<Out>,
}

impl Hangs {
    /// The count in `<state_dir>/hang-restarts`, read now, written behind by a thread of its own.
    pub fn start(b: &saman::Blocking, state_dir: &Path) -> Hangs {
        let dir = state_dir.to_path_buf();
        let times = read(b, &dir.join("hang-restarts"));
        Hangs::with_sink(times, move |b, out| write_out(b, &dir, out))
    }

    /// A count that starts as TIMES, whose changes go to SINK on the record thread (a test holds it), with that
    /// thread's token.
    pub fn with_sink(
        times: Vec<u64>,
        mut sink: impl FnMut(&saman::Blocking, Out) + Send + 'static,
    ) -> Hangs {
        let (out, rx) = sync_channel(WAITING);
        let spawned = saman::spawn_thread("hub-control-record", move |b| serve(b, rx, &mut sink));
        if let Err(e) = spawned {
            tracing::warn!("the hang record thread did not start: {e}");
        }
        Hangs { times, out }
    }

    /// The restarts of hangs in the hour before NOW (unix seconds).
    pub fn recent(&self, now: u64) -> usize {
        self.times
            .iter()
            .filter(|t| now.saturating_sub(**t) < WINDOW_SECS)
            .count()
    }

    /// The pings stopped at NOW: one more restart may follow.
    pub fn add(&mut self, now: u64) {
        self.times.push(now);
        self.changed();
    }

    /// The pings came back: the last line goes.
    pub fn remove_last(&mut self) {
        self.times.pop();
        self.changed();
    }

    /// The user restarted the hub: the count starts again.
    pub fn clear(&mut self) {
        self.times.clear();
        self.changed();
    }

    /// The stall record TEXT is written, at once, by the record thread.
    pub fn stall(&self, text: String) {
        self.send(Out::Stall(text));
    }

    fn changed(&self) {
        self.send(Out::Times(self.times.clone()));
    }

    /// A full queue drops the request: the next change sends the whole list again.
    fn send(&self, out: Out) {
        if self.out.try_send(out).is_err() {
            tracing::debug!("the record thread is behind: a hang record was dropped");
        }
    }
}

/// The record thread's loop: the newest list wins over the lists that waited behind it.
fn serve(b: &saman::Blocking, rx: Receiver<Out>, sink: &mut impl FnMut(&saman::Blocking, Out)) {
    while let Ok(mut out) = saman::recv(b, &rx) {
        while let Ok(next) = rx.try_recv() {
            if matches!((&out, &next), (Out::Times(_), Out::Times(_))) {
                out = next;
            } else {
                sink(b, std::mem::replace(&mut out, next));
            }
        }
        sink(b, out);
    }
}

fn read(b: &saman::Blocking, path: &Path) -> Vec<u64> {
    eitri::fs::read_capped(b, path, CAP)
        .ok()
        .and_then(|v| String::from_utf8(v).ok())
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect()
}

fn write_out(b: &saman::Blocking, dir: &Path, out: Out) {
    let (path, text): (PathBuf, String) = match out {
        Out::Times(times) => (
            dir.join("hang-restarts"),
            times.iter().map(|t| format!("{t}\n")).collect(),
        ),
        Out::Stall(text) => (dir.join("last-stall.txt"), text),
    };
    if let Err(e) = eitri::fs::write(b, &path, text.as_bytes()) {
        tracing::warn!("{} was not written: {e}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // the control thread's calls end while the record thread is held: no call reads or writes a file
    #[test]
    fn the_count_changes_while_the_record_thread_is_held() {
        let (hold_tx, hold_rx) = std::sync::mpsc::channel::<()>();
        let mut hangs = Hangs::with_sink(vec![100], move |b, _out| {
            // the first request waits here, as a disk that does not answer
            saman::delivered(saman::recv(b, &hold_rx), "test: the hold");
        });
        hangs.add(200);
        hangs.add(300);
        hangs.remove_last();
        assert_eq!(hangs.recent(300), 2, "the list is in memory");
        hangs.clear();
        assert_eq!(hangs.recent(300), 0);
        drop(hold_tx);
        // a request that waited behind the held one is not lost: the thread ends with the channel
        drop(hangs);
    }

    // more changes than the channel holds, with the record thread held: no call waits for room (a full channel drops the
    // request). The calls run on a thread so a call that waits fails the test instead of hanging it.
    #[test]
    fn a_full_record_channel_never_holds_the_control_thread() {
        saman::entry(|b2| {
            let (hold_tx, hold_rx) = std::sync::mpsc::channel::<()>();
            let mut hangs = Hangs::with_sink(Vec::new(), move |b, _out| {
                saman::delivered(saman::recv(b, &hold_rx), "test: the hold");
            });
            let (done_tx, done) = std::sync::mpsc::channel::<usize>();
            let calls = saman::spawn_thread("hangs-test-calls", move |_b| {
                for at in 0..(WAITING as u64 * 4) {
                    hangs.add(at);
                }
                saman::delivered(done_tx.send(hangs.recent(0)), "test: the calls ended");
            })
            .unwrap();
            // a bound on a failure only: the calls end at once when no call waits
            let ended = saman::recv_timeout(b2, &done, std::time::Duration::from_secs(30));
            // the record thread is let go before any assert, so a failure does not leave a thread waiting
            drop(hold_tx);
            assert!(ended.is_ok(), "a change waited for room in a full channel");
            saman::join(b2, calls).unwrap();
        })
        .unwrap();
    }

    // the file follows the list, and a start reads it back once
    #[test]
    fn the_file_follows_the_list_and_a_start_reads_it() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut hangs = Hangs::start(b, dir.path());
            hangs.add(1_000);
            hangs.add(2_000);
            let path = dir.path().join("hang-restarts");
            let ok = raun::hold::wait_for(std::time::Duration::from_secs(10), || {
                read(b, &path) == [1_000, 2_000]
            })
            .is_ok();
            assert!(ok, "the record thread wrote {:?}", read(b, &path));
            hangs.stall("a stall\n".into());
            let ok = raun::hold::wait_for(std::time::Duration::from_secs(10), || {
                eitri::read_string(b, &dir.path().join("last-stall.txt"), CAP).ok()
                    == Some("a stall\n".into())
            })
            .is_ok();
            assert!(ok, "the stall record was written");
            let again = Hangs::start(b, dir.path());
            assert_eq!(again.recent(2_500), 2);
        })
        .unwrap();
    }

    // newer lists win: a list that waited behind another is not written after it
    #[test]
    fn the_newest_list_wins_over_the_ones_that_waited() {
        saman::entry(|b| {
            let (tx, rx) = sync_channel(WAITING);
            tx.send(Out::Times(vec![1])).unwrap();
            tx.send(Out::Times(vec![1, 2])).unwrap();
            tx.send(Out::Stall("s".into())).unwrap();
            tx.send(Out::Times(vec![3])).unwrap();
            drop(tx);
            let mut got = Vec::new();
            serve(b, rx, &mut |_b, o| {
                got.push(match o {
                    Out::Times(t) => format!("{t:?}"),
                    Out::Stall(s) => s,
                })
            });
            assert_eq!(got, ["[1, 2]", "s", "[3]"]);
        })
        .unwrap();
    }
}

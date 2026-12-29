//! The one wait of the tests that wait for a frame: for one of an editor that runs as a process on a recorder
//! ([`Watched`]), or for a descriptor of a raster or a shell in the test's own process ([`readable`]).
//! test-pattern: a wait goes on until its event comes. Its bound only ends a run that hangs, and no test measures with it. A
//! wait that fails says why: that the editor ended, or what each of its threads does, with the end of its log.

use std::io::{BufRead, BufReader, Write};
use std::os::fd::BorrowedFd;
use std::path::Path;
use std::time::Duration;

use raun::proc::TestChild;
use serde_json::Value;
use stund::Instant;
use tokio::io::{Interest, unix::AsyncFd};

/// The bound that only ends a hung run: what a test waits on is an event, and a passing run never reaches this.
pub const HANG: Duration = Duration::from_secs(60);

/// How long one question to the recorder waits for its event: after it the test looks whether the editor is there still.
const ROUND_MS: u32 = 50;

/// Wait until one of FDS is readable. WHAT names what the test waits for.
#[track_caller]
pub fn readable(fds: &[BorrowedFd<'_>], what: &str) {
    saman::block_on_current(async {
        let fds: Vec<_> = fds
            .iter()
            .map(|fd| fd.try_clone_to_owned().expect("a second descriptor"))
            // SAFETY: the `AsyncFd` owns this second descriptor, which stays open and the same until it is dropped.
            .map(|fd| unsafe { AsyncFd::register_with_interest(fd, Interest::READABLE) })
            .map(|fd| fd.expect("a descriptor"))
            .collect();
        let any = std::future::poll_fn(|cx| {
            let ready = fds.iter().any(|fd| fd.poll_read_ready(cx).is_ready());
            if ready {
                std::task::Poll::Ready(())
            } else {
                std::task::Poll::Pending
            }
        });
        stund::real::timeout(HANG, any).await
    })
    .unwrap_or_else(|e| panic!("it never came: {what}: {e:?}"));
}

/// The recorder's reply to REQ, on its CONTROL socket.
pub fn ask(b: &saman::Blocking, control: &Path, req: &str) -> std::io::Result<String> {
    let mut s = eitri::socket::connect_unix(b, control)?;
    writeln!(s, "{req}")?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line)?;
    Ok(line)
}

/// An editor that a test waits for, and what a wait that fails looks at.
pub struct Watched<'a> {
    /// The recorder's control socket.
    pub control: &'a Path,
    pub ed: &'a TestChild,
    /// The editor's HOME.
    pub home: &'a Path,
}

impl Watched<'_> {
    /// Wait until the recorder has the N-th toplevel commit with a buffer. WHAT names the frame.
    #[track_caller]
    pub fn frame(&self, b: &saman::Blocking, n: usize, what: &str) {
        let wait = format!(r#""for":"commits","n":{n}"#);
        self.until(b, &wait, &format!("frame {n}, {what}"), || ());
    }

    /// Wait for the commit that acks the configure SERIAL, which is the frame that the editor drew for it.
    #[track_caller]
    pub fn ack(&self, b: &saman::Blocking, serial: u64) {
        let wait = format!(r#""for":"ack","serial":{serial}"#);
        self.until(
            b,
            &wait,
            &format!("the frame for configure {serial}"),
            || (),
        );
    }

    /// Wait for what WAIT names (the fields of the recorder's `wait`), and give the reply. BEFORE runs before each question.
    #[track_caller]
    pub fn until(
        &self,
        b: &saman::Blocking,
        wait: &str,
        what: &str,
        mut before: impl FnMut(),
    ) -> Value {
        let deadline = Instant::now() + HANG;
        loop {
            before();
            // looked at first: all that an editor committed before it ended counts
            let ended = self.ended(b);
            let req = format!(r#"{{"cmd":"wait",{wait},"timeout_ms":{ROUND_MS}}}"#);
            let reply = ask(b, self.control, &req)
                .unwrap_or_else(|e| self.fail(b, &format!("the recorder is gone ({e})"), what));
            let said: Value = serde_json::from_str(&reply).unwrap_or_default();
            if said["ok"] == true {
                return said;
            }
            self.go_on(b, ended, deadline, what);
        }
    }

    /// Wait until the editor's log has the trace point POINT (a change of its log is the event).
    #[track_caller]
    pub fn traced(&self, b: &saman::Blocking, point: &str) {
        let (_watch, changes) = eitri::watch::watch(eitri::watch::Spec {
            path: self.home.to_path_buf(),
            kinds: eitri::watch::Kinds::CHANGES,
            recursive: true,
        })
        .expect("a watch of the editor's HOME");
        let deadline = Instant::now() + HANG;
        loop {
            let ended = self.ended(b);
            if self.log(b).is_ok_and(|log| log.contains(point)) {
                return;
            }
            self.go_on(b, ended, deadline, &format!("the trace point {point}"));
            // a change, or the end of the round: both look again
            let round = Duration::from_millis(ROUND_MS.into());
            drop(saman::recv_timeout(b, &changes, round));
        }
    }

    /// What the test waits for did not come in this round: it fails when the editor ENDED before the round, or when the
    /// DEADLINE is over.
    #[track_caller]
    pub fn go_on(&self, b: &saman::Blocking, ended: bool, deadline: Instant, what: &str) {
        if ended {
            self.fail(b, "the editor ended", what);
        }
        if Instant::now() >= deadline {
            self.fail(b, "the editor runs", what);
        }
    }

    /// Whether the editor is no more: its process is gone, or only its exit status is left.
    pub fn ended(&self, b: &saman::Blocking) -> bool {
        let status = format!("/proc/{}/status", self.ed.pid());
        eitri::fs::read_sys_to_string(b, "/proc", &status)
            .map_or(true, |s| s.lines().any(|l| l.starts_with("State:\tZ")))
    }

    /// The editor's log, or why there is none.
    fn log(&self, b: &saman::Blocking) -> Result<String, String> {
        let log = self.home.join(".local/state/drgnx/log/drgnx.log");
        eitri::read_string(b, &log, 1 << 24).map_err(|e| format!("{e:?}"))
    }

    #[track_caller]
    fn fail(&self, b: &saman::Blocking, why: &str, what: &str) -> ! {
        panic!("it never came: {what}; {why}{}", self.evidence(b))
    }

    /// The editor's threads and their states, its stderr, the end of its log (with each step of its start), and what the
    /// recorder has: the frame callbacks that wait, and the last commits.
    pub fn evidence(&self, b: &saman::Blocking) -> String {
        let last = |lines: Vec<String>, n: usize| lines[lines.len().saturating_sub(n)..].join("\n");
        let threads: Vec<String> = eitri::fs::read_dir(b, format!("/proc/{}/task", self.ed.pid()))
            .map(|tasks| {
                tasks
                    .flatten()
                    .filter_map(|t| eitri::fs::read(b, t.path().join("status")).ok())
                    .map(|status| {
                        String::from_utf8_lossy(&status)
                            .lines()
                            .filter(|l| l.starts_with("Name:") || l.starts_with("State:"))
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .collect()
            })
            .unwrap_or_default();
        let log = self.log(b).map_or_else(
            |e| e,
            |text| last(text.lines().map(str::to_string).collect(), 80),
        );
        let waits =
            ask(b, self.control, r#"{"cmd":"outstanding"}"#).unwrap_or_else(|e| e.to_string());
        let commits = ask(b, self.control, r#"{"cmd":"log"}"#).map_or_else(
            |e| e.to_string(),
            |reply| {
                let log: Value = serde_json::from_str(&reply).unwrap_or_default();
                let commits = log["commits"].as_array().into_iter().flatten();
                last(commits.map(|c| c.to_string()).collect(), 20)
            },
        );
        format!(
            "\n== the editor's threads ({} of them)\n{}\n== its stderr\n{}\n== its log\n{log}\n== the recorder waits \
             for\n{waits}\n== its last commits\n{commits}\n",
            threads.len(),
            threads.join("\n"),
            self.ed.stderr_tail(),
        )
    }
}

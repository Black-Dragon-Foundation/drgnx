//! A step of the registry's work on a runner (`add`, `upgrade`, a probe, a bench): the sessions it opens, and what a
//! link that is lost there says to the person and to the hub's log.

use super::super::RunnerCfg;
use super::super::hostkey::HostKeys;
use super::super::transport::{Channel, Channels, LinkError, Reader, Writer};
use super::{RegError, Registry, failed};
use crate::runners::link::{Closed, SERVE_END, Session, sessions_ended, wall_ms};
use hofr::{Frame, FrameWriter};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The longest name of a step in a message, in characters.
const STEP_CHARS: usize = 60;

impl Registry {
    /// CFG's sessions opened for STEP: its script, or words.
    pub(super) async fn open_for(&self, cfg: &RunnerCfg, step: &str) -> Result<Channels, RegError> {
        let opened = self.cfg.transport.open(cfg).await;
        self.opened(&cfg.name, opened.map_err(|e| self.at_step(cfg, step, e)))
    }

    /// OPENED, the answer to an open of runner NAME's sessions: one that worked ends what an earlier close left, and a
    /// refused one names it.
    pub(super) fn opened<T>(&self, name: &str, opened: Result<T, RegError>) -> Result<T, RegError> {
        let mut unclosed = saman::lock(&self.unclosed);
        match opened {
            Ok(t) => {
                unclosed.remove(name);
                Ok(t)
            }
            Err(e) => Err(match unclosed.get(name) {
                Some(u) => with_words(e, &u.say(crate::clock::wall_secs() as u64)),
                None => e,
            }),
        }
    }

    /// SESSION, the link of runner NAME, closed before a step that needs its sessions. A session that does not end is a
    /// warning and no failure of the step; the next open that is refused names it ([`Registry::opened`]).
    pub(super) async fn close_link(&self, name: &str, session: &Session) {
        let Closed::StillOpen(what) = session.close().await else {
            return;
        };
        tracing::warn!(
            "runners: {name}: its link was closed, and {} did not end within {} s; the step goes on",
            what.join(" and "),
            SERVE_END.as_secs()
        );
        let at = crate::clock::wall_secs() as u64;
        saman::lock(&self.unclosed).insert(name.into(), Unclosed { at, what });
    }

    /// The host keys of CFG's runner ([`super::super::transport::Transport::host_keys`]).
    pub(super) async fn host_keys_of(&self, cfg: &RunnerCfg) -> Result<HostKeys, RegError> {
        let found = self.cfg.transport.host_keys(cfg).await;
        found.map_err(|e| self.at_step(cfg, "the host key", e))
    }

    /// E at STEP of CFG's runner; a lost link is a warning of the hub's log too.
    fn at_step(&self, cfg: &RunnerCfg, step: &str, e: LinkError) -> RegError {
        let lost = e == LinkError::Lost;
        let e = said_at(
            &cfg.name,
            step,
            e,
            self.cfg.transport.lost_because(&cfg.name),
        );
        if lost {
            tracing::warn!("runners: {e}");
        }
        e
    }
}

/// A close of a runner's link that did not see each of its sessions end ([`Registry::close_link`]).
pub(super) struct Unclosed {
    /// When (wall seconds).
    at: u64,
    what: Vec<&'static str>,
}

impl Unclosed {
    /// What an open that is refused at NOW says of it.
    fn say(&self, now: u64) -> String {
        format!(
            "{} s ago the link was closed and {} did not end within {} s; it may still hold its place there",
            now.saturating_sub(self.at),
            self.what.join(" and "),
            SERVE_END.as_secs()
        )
    }
}

/// E with the words MORE; its kind stays.
fn with_words(e: RegError, more: &str) -> RegError {
    match e {
        RegError::Refused(s) => RegError::Refused(format!("{s} ({more})")),
        RegError::Failed(s) => RegError::Failed(format!("{s} ({more})")),
    }
}

/// The most of a session's standard error that [`last_words`] reads.
const WORDS: u64 = 64 << 10;

/// What a session whose program has ended said last on its standard error ERR, as the end of a sentence (`: …`); empty when
/// it said nothing. It reads to the stream's end, so the caller bounds it.
pub(super) async fn last_words(err: &mut Option<Reader>) -> String {
    let mut text = vec![];
    if let Some(err) = err
        && let Err(e) = err.take(WORDS).read_to_end(&mut text).await
    {
        tracing::debug!("runners: a session's standard error: {e}");
    }
    let text = String::from_utf8_lossy(&text);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    match &lines[lines.len().saturating_sub(3)..] {
        [] => String::new(),
        last => format!(": {}", last.join("; ")),
    }
}

/// READ, the wait for the answers of a `serve`, with the link's own `ping` to its input TX, one at once and then one every
/// PING: a `serve` that hears nothing for `lost-s` takes the link for lost and ends, also while its host's checks run. The
/// pings end with READ; one that can't be written ends them only, and READ says what became of the `serve`.
pub(super) async fn pinged<T>(tx: &mut Writer, ping: Duration, read: impl Future<Output = T>) -> T {
    let pings = async {
        let mut ping = crate::clock::interval(ping);
        loop {
            // timer: peer-may-vanish — the hub's word that it is still there, as on a link (`write_frames`)
            ping.tick().await;
            let mut w = FrameWriter::new(Vec::new());
            let at = crate::clock::wall_secs() as u64;
            let sent = match w.write(&Frame::Ping { at, ms: wall_ms() }) {
                Ok(()) => tx.write_all(&w.into_inner()).await.is_ok() && tx.flush().await.is_ok(),
                Err(_) => false,
            };
            if !sent {
                break;
            }
        }
        std::future::pending().await
    };
    tokio::select! {
        biased;
        got = read => got,
        never = pings => never,
    }
}

/// The sessions of a probe of runner NAME, CONTROL and BULK, brought to their end ([`sessions_ended`]).
pub(super) async fn ended(
    name: &str,
    control: (Writer, Reader),
    bulk: [Channel; 2],
) -> Result<(), RegError> {
    match sessions_ended(control, bulk).await {
        Closed::Ended => Ok(()),
        Closed::StillOpen(_) => Err(failed(format!(
            "{name}: `sleipnir serve` answered its probe but did not end within {} s, so its ssh sessions are not free; run the command again, and if this comes back, read serve's log in the `log` folder of the runner's folder",
            SERVE_END.as_secs()
        ))),
    }
}

/// E of runner NAME at STEP (its first line): a lost link names the step and WHY, ssh's words; every other error is as
/// it was.
fn said_at(name: &str, step: &str, e: LinkError, why: Option<String>) -> RegError {
    if e != LinkError::Lost {
        return e.into();
    }
    let step: String = step
        .lines()
        .next()
        .unwrap_or("")
        .chars()
        .take(STEP_CHARS)
        .collect();
    let why = why.map_or(String::new(), |w| format!(" ({w})"));
    failed(format!("{name}: `{step}`: {e}{why}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] pure: a ping that can't be written (the runner's side is gone) does not end the wait: the read names the cause
    #[test]
    fn a_ping_that_is_not_written_leaves_the_word_to_the_read() {
        saman::entry(|_b| {
            saman::block_on_current(async {
                let (tx, gone) = tokio::io::duplex(64);
                drop(gone);
                let mut tx: Writer = Box::new(tx);
                let read = async {
                    // turns of this one thread: the ping is written, and fails, before the read ends
                    for _ in 0..10 {
                        tokio::task::yield_now().await;
                    }
                    "serve ended"
                };
                let got = pinged(&mut tx, Duration::from_secs(10), read).await;
                assert_eq!(got, "serve ended");
            })
        })
        .unwrap();
    }

    // [D] pure: a person reads the step and ssh's words, not only that the link is lost; another error keeps its text
    #[test]
    fn a_lost_link_names_the_step_and_the_words_of_ssh() {
        let e = said_at(
            "r1",
            "uname -m\nuname -s",
            LinkError::Lost,
            Some("the session was refused".into()),
        );
        assert_eq!(
            e.to_string(),
            "r1: `uname -m`: the link is lost (the session was refused)"
        );
        assert!(matches!(e, RegError::Failed(_)));
        let e = said_at("r1", "true", LinkError::Lost, None);
        assert_eq!(e.to_string(), "r1: `true`: the link is lost");
        let refused = LinkError::Refused("Permission denied (publickey).".into());
        let e = said_at("r1", "true", refused.clone(), None);
        assert_eq!(e.to_string(), refused.to_string());
        assert!(matches!(e, RegError::Refused(_)));
    }
}

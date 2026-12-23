//! A step of the registry's work on a runner (`add`, `upgrade`, a probe, a bench): the sessions it opens, and what a
//! link that is lost there says to the person and to the hub's log.

use super::super::RunnerCfg;
use super::super::hostkey::HostKeys;
use super::super::transport::{Channel, Channels, LinkError, Reader, Writer};
use super::{RegError, Registry, failed};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

/// The longest name of a step in a message, in characters.
const STEP_CHARS: usize = 60;

impl Registry {
    /// CFG's sessions opened for STEP: its script, or words.
    pub(super) async fn open_for(&self, cfg: &RunnerCfg, step: &str) -> Result<Channels, RegError> {
        let opened = self.cfg.transport.open(cfg).await;
        opened.map_err(|e| self.at_step(cfg, step, e))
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

/// How long a probe's `serve` may take to end once its input has ended. It takes nothing more then and ends at its next
/// event; a call that hangs stays on its own thread and does not hold it. The fleet's took 110 ms (2026-12-23); the rest
/// is for a machine under load.
pub(super) const SERVE_END: Duration = Duration::from_secs(10);

/// The sessions of a probe of runner NAME brought to their end: the input of its CONTROL and of each of BULK ends, and
/// each command is waited for, within [`SERVE_END`]. sshd counts a session until its command has ended, whoever has let
/// it go, so the next step's three sessions are refused ("no more sessions") where `MaxSessions` has no room for both.
pub(super) async fn ended(
    name: &str,
    control: (Writer, Reader),
    bulk: [Channel; 2],
) -> Result<(), RegError> {
    let [a, b] = bulk;
    // what keeps the bulk sessions open stays here until they have ended
    let ((a_tx, a_rx, _a_err, _a), (b_tx, b_rx, _b_err, _b)) = (a.split(), b.split());
    let end = async {
        let mut sessions = [control, (a_tx, a_rx), (b_tx, b_rx)];
        for (tx, _) in &mut sessions {
            annall::done(tx.shutdown().await, "a probe's input");
        }
        for (_, rx) in &mut sessions {
            // what `serve` still says after its answer is for a link, and this is none
            let said = tokio::io::copy(rx, &mut tokio::io::sink()).await;
            annall::done(said, "a probe's end");
        }
    };
    // timer: deadline — SERVE_END: a command that hangs on the runner sends no event
    crate::clock::timeout(SERVE_END, end).await.map_err(|_| {
        failed(format!(
            "{name}: `sleipnir serve` answered its probe but did not end within {} s, so its ssh sessions are not free; run the command again, and if this comes back, read serve's log in the `log` folder of the runner's folder",
            SERVE_END.as_secs()
        ))
    })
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

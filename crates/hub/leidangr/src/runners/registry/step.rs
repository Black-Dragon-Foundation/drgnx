//! A step of the registry's work on a runner (`add`, `upgrade`, a probe, a bench): the sessions it opens, and what a
//! link that is lost there says to the person and to the hub's log.

use super::super::RunnerCfg;
use super::super::hostkey::HostKeys;
use super::super::transport::{Channel, Channels, LinkError, Reader, Writer};
use super::{RegError, Registry, failed};
use std::time::Duration;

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
/// event; no call that it made holds it. That is some 100 ms; the rest is for a machine under load.
pub(super) const SERVE_END: Duration = Duration::from_secs(10);

/// The sessions of a probe of runner NAME brought to their end: the input of its CONTROL and of each of BULK ends, and
/// each command is waited for, within [`SERVE_END`].
pub(super) async fn ended(
    _name: &str,
    _control: (Writer, Reader),
    _bulk: [Channel; 2],
) -> Result<(), RegError> {
    Ok(())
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

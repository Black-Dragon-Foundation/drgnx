//! A start that waits, because the hub cannot say now if the agent may have its text ([`Asked::NotNow`]): the deny list or
//! the store gave no answer, or another list came in force while the text was made. That is no refusal, so no worker ends
//! and no card is made; the start asks again after the runner's next step ([`Runs::stepped`]) or the next word of the deny
//! list ([`crate::cleared::deny_words`]) and goes on when there is an answer. The task shows `starting` meanwhile.
//!
//! [`Asked::NotNow`]: crate::brief::Asked::NotNow

use runstav::methods::agents::SessionStatus;
use tokio::sync::watch;

use super::{Runs, data_for, data_of, load};
use crate::host::Host;

/// The steps of the runner and the words of the deny list, for one start that waits. Made before the first question, so
/// that none is missed.
pub struct Steps<'a> {
    /// Its channel lives as long as this.
    _runs: &'a Runs,
    seen: watch::Receiver<u64>,
    words: Option<watch::Receiver<u64>>,
    said: Option<String>,
}

impl<'a> Steps<'a> {
    pub fn of(front: &'a dyn Host) -> Steps<'a> {
        let runs = front.runs();
        Steps {
            _runs: runs,
            seen: runs.steps.subscribe(),
            words: crate::cleared::deny_words(front),
            said: None,
        }
    }

    /// The question about TASK has no answer now, for the reason WHY: waits until the runner has made another step or the
    /// deny list has said a word. A reason goes to the log once.
    pub async fn next(&mut self, task: &str, why: &str) {
        if self.said.as_deref() != Some(why) {
            tracing::warn!(task, "a start waits, it is asked again: {why}");
            self.said = Some(why.to_owned());
        }
        let word = async {
            match &mut self.words {
                Some(words) => {
                    annall::done(words.changed().await, "waits");
                }
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            step = self.seen.changed() => {
                annall::done(step, "waits");
            }
            () = word => {}
        }
    }
}

/// Whether task TID of the running job JOB is still at STATUS and not blocked, so that a start of it has something to wait
/// for. A store that cannot be read says neither, and the start waits on.
pub async fn still_at(front: &dyn Host, job: &str, tid: &str, status: &str) -> bool {
    match load(front, job, false).await {
        Err(_) => true,
        Ok(None) => false,
        Ok(Some(l)) => {
            l.job.status.as_deref() == Some("running")
                && data_for(&data_of(&l.job), "blocked", tid).is_none()
                && l.tasks
                    .iter()
                    .any(|t| t.row.id == tid && t.row.status.as_deref() == Some(status))
        }
    }
}

/// Whether the worker SID, which has no prompt yet, lives and has task TID of job JOB. A paused job keeps its workers.
pub async fn still_has(front: &dyn Host, job: &str, tid: &str, sid: &str) -> bool {
    let has = match load(front, job, false).await {
        Err(_) => true,
        Ok(None) => false,
        Ok(Some(l)) => {
            matches!(l.job.status.as_deref(), Some("running" | "paused"))
                && l.tasks
                    .iter()
                    .any(|t| t.row.id == tid && t.row.agent.as_deref() == Some(sid))
        }
    };
    has && lives(front, sid)
}

/// Whether the session SID has not ended.
pub fn lives(front: &dyn Host, sid: &str) -> bool {
    front
        .agents()
        .find(sid)
        .is_ok_and(|s| s.status() != SessionStatus::Exited)
}

//! The attempt's recording (docs/develop/sleipnir.md, "The recorder"): one state type, and `transition`, its one writer,
//! which runs on the helper's control thread. Every event that can change the recording is a [`RecEvent`].

use forseti::recorded::{Loss, LossReason, NoTraceReason, Outcome};

/// What the recording covers now: the build step, or the rest of the stage (the tests).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Build,
    Run,
}

/// The recording of one attempt. It waits for the shim's listener, records, and ends with one [`Outcome`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Recording {
    /// Waits for the shim to hand its listener over (`FdTaken`), or for the end of the job (`Stop`: nobody came).
    Waiting { nonce: u64 },
    /// The listener is served; the losses are what the recorder could not see so far.
    Recording { scope: Scope, losses: Vec<Loss> },
    /// Done: the outcome is what `result.json` carries.
    Ended { outcome: Outcome },
}

/// What can happen to a recording.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecEvent {
    /// The helper took the shim's fd.
    FdTaken,
    /// The shim told that it could not install a filter, or the hand-over failed.
    NoHandoff,
    /// The build step began or ended (`Exec` and `Gone` of the process of `build_step`).
    ScopeChanged(Scope),
    /// The listener said that it lost something.
    Loss(Loss),
    /// Every traced task is gone: the listener ended by itself.
    ListenerHup,
    /// The job ended or was stopped.
    Stop,
    /// The writer of `reads.jsonl` failed.
    WriterError,
    /// The helper is ending without a recording (its own end, not the job's).
    HelperGone,
}

/// The recording that has not begun.
pub fn waiting(nonce: u64) -> Recording {
    Recording::Waiting { nonce }
}

/// The one writer of a [`Recording`].
pub fn transition(r: Recording, e: RecEvent) -> Recording {
    let ended = |outcome| Recording::Ended { outcome };
    let lose = |mut losses: Vec<Loss>, reason| {
        losses.push(Loss { reason, path: None });
        ended(Outcome::Incomplete(losses))
    };
    match (r, e) {
        // an end is final
        (r @ Recording::Ended { .. }, _) => r,
        // nobody came: the stage ran untraced
        (Recording::Waiting { .. }, RecEvent::NoHandoff | RecEvent::Stop) => {
            ended(Outcome::Untraced(NoTraceReason::NoHandoff))
        }
        (Recording::Waiting { .. }, RecEvent::HelperGone) => lose(vec![], LossReason::RecorderGone),
        (Recording::Waiting { .. }, RecEvent::FdTaken) => Recording::Recording {
            scope: Scope::Run,
            losses: vec![],
        },
        (r @ Recording::Waiting { .. }, _) => r,
        (Recording::Recording { losses, .. }, RecEvent::ListenerHup) => {
            ended(if losses.is_empty() {
                Outcome::Complete
            } else {
                Outcome::Incomplete(losses)
            })
        }
        (Recording::Recording { losses, .. }, RecEvent::Stop) => lose(losses, LossReason::Stopped),
        (Recording::Recording { losses, .. }, RecEvent::WriterError) => {
            lose(losses, LossReason::Writer)
        }
        (Recording::Recording { losses, .. }, RecEvent::HelperGone) => {
            lose(losses, LossReason::RecorderGone)
        }
        (Recording::Recording { scope: _, losses }, RecEvent::ScopeChanged(scope)) => {
            Recording::Recording { scope, losses }
        }
        (Recording::Recording { scope, mut losses }, RecEvent::Loss(l)) => {
            losses.push(l);
            Recording::Recording { scope, losses }
        }
        (r @ Recording::Recording { .. }, RecEvent::FdTaken | RecEvent::NoHandoff) => r,
    }
}

/// The outcome, once ended.
pub fn outcome(r: &Recording) -> Option<&Outcome> {
    match r {
        Recording::Ended { outcome } => Some(outcome),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    mod rk;
}

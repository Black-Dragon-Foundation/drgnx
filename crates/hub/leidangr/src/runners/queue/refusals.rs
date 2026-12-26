//! How a machine's refusal of a job ends: its class, whether it is for the machine's own state, and the refusal row the
//! job's wait carries.

use super::*;

/// How a machine's refusal R of a job ends: by itself, when the user acts (the command that does it), or never.
/// RUNNER is the machine, STATE its state (a login's command is in it).
pub(super) fn class_of(r: &WaitReason, runner: &str, state: Option<&RunnerState>) -> Class {
    match r {
        WaitReason::Benched => Class::NeedsUser(format!("ratatoskr runner unbench {runner}")),
        WaitReason::OldProtocol => Class::NeedsUser(format!("ratatoskr runner upgrade {runner}")),
        // a check that failed runs again by itself every 5 minutes; `runner check` runs it now
        WaitReason::Unproven => match state {
            Some(RunnerState::Unproven { failed: Some(_) }) => {
                Class::NeedsUser(format!("ratatoskr runner check {runner}"))
            }
            _ => Class::Transient,
        },
        // the next check that answers ends it by itself (every 5 minutes; `runner check` runs one now): a job waits
        WaitReason::Unanswered(_) => Class::Transient,
        WaitReason::NeedsLogin => match state {
            Some(RunnerState::NeedsLogin(cmd)) => Class::NeedsUser(cmd.clone()),
            _ => Class::NeedsUser(format!("log in to {runner} as its card says")),
        },
        WaitReason::NeedsKeys => Class::NeedsUser(format!("give {runner} its keys on its card")),
        WaitReason::AwaitingConfirm => Class::NeedsUser(format!("confirm {runner} on its card")),
        WaitReason::Features(_) => Class::NeedsUser(format!("ratatoskr runner check {runner}")),
        WaitReason::Trust(_)
        | WaitReason::Os(_)
        | WaitReason::Pinned(_)
        | WaitReason::Mode
        | WaitReason::LightOnly
        | WaitReason::Matrix
        | WaitReason::NotRegistered(_)
        | WaitReason::NotAllowed(_)
        | WaitReason::NoRunner
        | WaitReason::NoIsland
        | WaitReason::BelowFloor { .. }
        | WaitReason::ResultOn(_)
        | WaitReason::DiskNetwork => Class::Never,
        _ => Class::Transient,
    }
}

/// The requeue a reason of the attempt protocol's ([`attempts::RUNNER_LOST`], …) is.
pub(super) fn requeue_of(reason: &str) -> jb::Requeue {
    // a refusal with a wait names the runner's reason after the fixed words: `refused: waits: disk-read-only`
    if let Some(rest) = reason.strip_prefix(attempts::WAITED) {
        return match rest.strip_prefix(": ") {
            Some(name) if !name.is_empty() => jb::Requeue::WaitedFor(name.to_string()),
            _ => jb::Requeue::Waited,
        };
    }
    match reason {
        attempts::PREEMPTED => jb::Requeue::Preempted,
        attempts::REFUSED => jb::Requeue::Refused,
        attempts::MOVED => jb::Requeue::Moved,
        attempts::EVICTED => jb::Requeue::Evicted,
        _ => jb::Requeue::RunnerLost,
    }
}

/// The name of a runner's refusal reason, as `jobs why` and the hub's log say it: the variant in lower case with dashes
/// (`disk-read-only`, `no-room`), none of its numbers.
pub(super) fn wait_name(r: &WaitReason) -> String {
    let dbg = format!("{r:?}");
    let word: String = dbg
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric())
        .collect();
    let mut out = String::new();
    for (i, c) in word.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('-');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// Whether R is a refusal for the machine's own state (its battery): it ends when that state changes, and the job is
/// offered to that machine no more until it does ([`Queue::never_may_end`]: a new link, a change of its battery, a
/// change of its switches), never again at the next tick.
pub(super) fn state_refusal(r: &WaitReason) -> bool {
    matches!(r, WaitReason::OnBattery)
}

/// One machine's refusal.
pub(super) fn refusal(
    machine: &str,
    reason: WaitReason,
    class: Class,
    last_seen: Option<u64>,
) -> Refusal {
    Refusal {
        machine: machine.into(),
        reason,
        class,
        last_seen,
    }
}

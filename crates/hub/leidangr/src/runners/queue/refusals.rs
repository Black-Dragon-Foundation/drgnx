//! How a machine's refusal of a job ends: its class, whether it is for the machine's own state, and the refusal row the
//! job's wait carries.

use super::*;

/// How a machine's refusal R of a job ends: by itself, when the user acts (the command that does it), or never.
/// RUNNER is the machine, STATE its state (a login's command is in it).
pub(super) fn class_of(r: &WaitReason, runner: &str, state: Option<&RunnerState>) -> Class {
    match r {
        WaitReason::Benched => Class::NeedsUser(format!("ratatoskr runner unbench {runner}")),
        WaitReason::OldProtocol => Class::NeedsUser(format!("drgnx runner upgrade {runner}")),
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
        WaitReason::Features(_) => Class::NeedsUser(format!("drgnx runner check {runner}")),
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
        | WaitReason::DiskNetwork => Class::Never,
        _ => Class::Transient,
    }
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

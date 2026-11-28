//! A job's phase in the user's words: `jobs why`, the live view, a check's lines. Every machine of a wait is named,
//! with the command that ends its refusal where one does.

use super::phase::{Class, Held, How, Phase, Refusal, Requeue, Why};

/// When a machine was last heard from, as `HH:MM UTC`.
fn clock(at: u64) -> String {
    let day = at % 86_400;
    format!("{:02}:{:02} UTC", day / 3600, day % 3600 / 60)
}

/// One machine's refusal: `r1: benched (`ratatoskr runner unbench r1`)`, with when it was last heard from.
pub fn refusal(r: &Refusal) -> String {
    let mut s = format!(
        "{}: {}",
        r.machine,
        super::super::queue::wait_text(&r.reason)
    );
    if let Class::NeedsUser(cmd) = &r.class {
        s.push_str(&format!(" (`{cmd}`)"));
    }
    if let Some(at) = r.last_seen {
        s.push_str(&format!(", last heard {}", clock(at)));
    }
    s
}

/// EACH machine's refusal, joined; `no machine is known` without any.
pub fn machines(each: &[Refusal]) -> String {
    if each.is_empty() {
        return "no machine is known (`ratatoskr runner add HOST`)".into();
    }
    each.iter().map(refusal).collect::<Vec<_>>().join("; ")
}

fn requeue(r: Requeue) -> &'static str {
    match r {
        Requeue::RunnerLost => "its runner was lost",
        Requeue::Preempted => "preempted",
        Requeue::Refused => "its runner refused it",
        Requeue::Moved => "moved by you",
        Requeue::Evicted => "evicted for a whole-machine run",
    }
}

/// WHY a ready job waits.
pub fn why(w: &Why) -> String {
    match w {
        Why::New(None) => "not looked at yet".into(),
        Why::New(Some(r)) => format!("back in the queue: {}", requeue(*r)),
        Why::Behind(p) => super::super::queue::wait_text(&forseti::WaitReason::Behind(*p)),
        Why::Drain(m) => format!("{m}: the machine is draining"),
        Why::DrainGaveUp(m) => {
            let min = forseti::drain::DRAIN_ABANDON_S / 60;
            format!(
                "{m}: its machine didn't empty in {min} min: the drain gave up, and starts again in {min} min"
            )
        }
        Why::Card(r) => super::super::queue::wait_text(r),
        Why::Machines(each) => machines(each),
    }
}

/// PHASE as one line.
pub fn phase(p: &Phase) -> String {
    match p {
        Phase::Held(Held::Needs(ids)) => format!("waits for job {}", ids.join(", job ")),
        Phase::Held(Held::StatePath { path, holder }) => {
            format!("waits for job {holder}, which holds {}", path.display())
        }
        Phase::Ready { why: w, .. } => format!("queued: {}", why(w)),
        Phase::Offered { runner, .. } => format!("offered to {runner}"),
        Phase::Running { site, .. } => format!("running on {}", site.name()),
        Phase::Detached { runner, .. } => format!("running on {runner}, which can't be heard"),
        Phase::Stopping { site, .. } => format!("stopping on {}", site.name()),
        Phase::Ended(e) => match &e.how {
            How::Ran(_) => e.verdict.to_string(),
            How::Cancelled(s) => format!("cancelled by {}", s.by),
            How::Need { job, verdict } => format!("infra: needed job {job} ended {verdict}"),
            How::NoMachine(each) => format!("infra: no machine can take it: {}", machines(each)),
            How::WaitedPast {
                limit_s,
                machines: each,
            } => format!(
                "infra: waited past the limit ({limit_s} s): {}",
                machines(each)
            ),
            How::Denied(r) => format!(
                "infra: you denied it ({})",
                super::super::queue::wait_text(r)
            ),
            How::Lost(r) => format!("infra: runner {r} lost"),
            How::HubRestarted => "infra: the hub restarted".into(),
        },
    }
}

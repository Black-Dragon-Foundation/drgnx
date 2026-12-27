//! A job's phase in the user's words: `jobs why`, the live view, a check's lines. Every machine of a wait is named,
//! with the command that ends its refusal where one does.

use super::phase::{Class, Held, How, Phase, Refusal, Requeue, Site, Why};

/// When a machine was last heard from, as `HH:MM UTC`.
fn clock(at: u64) -> String {
    let day = at % 86_400;
    format!("{:02}:{:02} UTC", day / 3600, day % 3600 / 60)
}

/// One machine's refusal: `r1: benched (`drgnx runner unbench r1`)`, with when it was last heard from.
pub fn refusal(r: &Refusal) -> String {
    let mut s = format!(
        "{}: {}",
        r.machine,
        super::super::queue::wait_text(&r.reason)
    );
    if let Class::NeedsUser(cmd) = &r.class {
        let second = match &r.reason {
            forseti::WaitReason::InputUnreachable { why, .. } => match &**why {
                forseti::Unreach::NoAllow { value, .. } => {
                    super::super::allow::any_image_way(cmd, value)
                }
                _ => None,
            },
            _ => None,
        };
        let second = second.map(|w| format!(", {w}")).unwrap_or_default();
        s.push_str(&format!(" (`{cmd}`{second})"));
    }
    if let Some(at) = r.last_seen {
        s.push_str(&format!(", last heard {}", clock(at)));
    }
    s
}

/// EACH machine's refusal, joined; `no machine is known` without any.
pub fn machines(each: &[Refusal]) -> String {
    if each.is_empty() {
        return "no machine is known (`drgnx runner add HOST`)".into();
    }
    each.iter().map(refusal).collect::<Vec<_>>().join("; ")
}

fn requeue(r: &Requeue) -> std::borrow::Cow<'static, str> {
    if let Requeue::WaitedFor(name) = r {
        return format!("its runner could not take it now: {name}: it waits there").into();
    }
    if let Requeue::Killed(why) = r {
        return format!("its build was killed on its runner (infra: {why}); it runs again").into();
    }
    let text: &'static str = match r {
        Requeue::WaitedFor(_) => "its runner could not take it now: it waits there",
        Requeue::Killed(_) => "its build was killed on its runner; it runs again",
        Requeue::RunnerLost => "its runner was lost",
        Requeue::Preempted => "preempted",
        Requeue::Refused => "its runner refused it",
        Requeue::Waited => "its runner could not take it now: it waits there",
        Requeue::Moved => "moved by you",
        Requeue::Evicted => "evicted for a whole-machine run",
        Requeue::Oom => "ended `oom`: it runs again with more memory or fewer jobs",
        Requeue::Shed => "its runner shed it for memory; it runs again",
        Requeue::AfterFreeze => {
            "its attempt failed after its runner froze it; it runs once more (no fail counted)"
        }
        Requeue::AsBuild => {
            "its tool compiled in place of using its build's result: it runs one time more, as a build"
        }
        Requeue::Stalled => {
            "its attempt stalled (no progress for its stall limit); it runs once more"
        }
        Requeue::Setup => "its attempt could not start on its runner (infra: setup); it runs again",
        Requeue::DiskFull => {
            "its runner stopped it because the disk was full (infra: disk); it runs again when there is space"
        }
        Requeue::NotStarted => "the jobs service restarted before its start here, which never ran",
        Requeue::HubRestarted => "the jobs service restarted; it is still queued",
        Requeue::Rebooted => "its machine started again while it was frozen: it runs again",
    };
    text.into()
}

/// WHY a ready job waits.
pub fn why(w: &Why) -> String {
    match w {
        Why::New(None) => "not looked at yet".into(),
        Why::New(Some(r)) => format!("back in the queue: {}", requeue(r)),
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

/// What a line is about: the text without its digits, so a wait whose numbers move ("needs 8000 MiB, 4000 free" to
/// "4100 free", a later last-heard time) is one wait, and a move to another reason is another.
pub fn kind(text: &str) -> String {
    let bare: String = text
        .chars()
        .map(|c| if c.is_ascii_digit() { ' ' } else { c })
        .collect();
    bare.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What a queued PHASE waits for, in words (a ready one's reason, a held one's need or path); none for one that isn't
/// queued.
pub fn waiting(p: &Phase) -> Option<String> {
    match p {
        Phase::Ready { why: w, .. } => Some(why(w)),
        Phase::Held(_) => Some(phase(p)),
        _ => None,
    }
}

/// Why a job of PHASE stands still on its machine, in words; none for one that is not frozen.
pub fn paused(p: &Phase) -> Option<String> {
    match p {
        Phase::Frozen { why, .. } => Some(why.text()),
        _ => None,
    }
}

/// What `jobs pause` answers for a job of PHASE after it: the phase, but for a job that still runs on a runner, where the
/// pause is the runner's to make and its word comes later.
pub fn pause_answer(p: &Phase) -> String {
    match p {
        Phase::Running {
            site: Site::Runner(r),
            ..
        } => {
            format!("{r} is asked to pause it; it runs until {r} says that it is paused")
        }
        _ => phase(p),
    }
}

/// PHASE as one line.
pub fn phase(p: &Phase) -> String {
    match p {
        Phase::Held(Held::Needs(ids)) => format!("waits for job {}", ids.join(", job ")),
        Phase::Held(Held::StatePath { path, holder }) => {
            format!("waits for job {holder}, which holds {}", path.display())
        }
        Phase::Held(Held::Paused { by, needs, .. }) if needs.is_empty() => {
            format!("paused by {by}: `jobs resume` lets it go on")
        }
        Phase::Held(Held::Paused { by, needs, .. }) => format!(
            "paused by {by}, and waits for job {}: `jobs resume` lets it go on",
            needs.join(", job ")
        ),
        Phase::Held(Held::Inputs { machine, waits }) => {
            // the phase has the names only; the queue, which has the copies, says each one's way with the same words
            let each: Vec<_> = waits.iter().map(|name| (name.clone(), None)).collect();
            super::super::queue::inputs_text(machine, &each)
        }
        Phase::Ready { why: w, .. } => format!("queued: {}", why(w)),
        Phase::Starting { site, .. } => format!("starting on {}", site.name()),
        Phase::Offered { runner, .. } => format!("offered to {runner}"),
        Phase::Running { site, .. } => format!("running on {}", site.name()),
        Phase::Detached { runner, .. } => format!("running on {runner}, which can't be heard"),
        Phase::Frozen { site, why, .. } => format!("frozen on {}: {}", site.name(), why.text()),
        Phase::Stopping { site, .. } => format!("stopping on {}", site.name()),
        Phase::Ended(e) => match &e.how {
            How::Ran(_) => e.verdict.to_string(),
            How::Cancelled(s) => format!("cancelled by {}", s.by),
            How::Need { job, verdict } => format!("infra: needed job {job} ended {verdict}"),
            How::NoMachine(each) => format!("infra: no machine can take it: {}", machines(each)),
            How::InputFailed { input, last, .. } => match last {
                Some(l) => format!("infra: input {input} failed: {l}"),
                None => format!("infra: input {input} failed"),
            },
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
            How::BuildLost { why } => format!("infra: {why}"),
            How::HubRestarted => "infra: the jobs service restarted".into(),
            How::ProcessLost(super::phase::Lost::ProcessGone) => {
                "infra: the jobs service restarted, and the job's process was gone. Its work can be half done: look at what it wrote, then start it again".into()
            }
            How::ProcessLost(super::phase::Lost::Rebooted) => {
                "infra: the machine started again; the job's process went with it".into()
            }
            How::ProcessLost(super::phase::Lost::TimeBoxOver) => {
                "infra: the job's time box ended while the jobs service was down, and its process is gone"
                    .into()
            }
            How::Oom(forseti::OomEnd::NeedsMoreThanTheMachine {
                need_mib,
                ceiling_mib,
                jobs,
                peak_mib,
            }) => format!(
                "oom: it needs more than the machine gives: {need_mib} MiB at {jobs} jobs, the ceiling is {ceiling_mib} MiB{}",
                peak_mib.map_or_else(String::new, |p| format!(" (it held {p} MiB)"))
            ),
            How::Oom(forseti::OomEnd::OomRerunsUsed { attempts }) => {
                format!(
                    "oom: it ended `oom` in {attempts} attempts, and the re-runs the setting allows are used"
                )
            }
        },
    }
}

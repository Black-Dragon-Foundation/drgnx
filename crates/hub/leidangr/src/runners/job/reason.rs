//! A job's end as the wire says it ([`runstav::methods::runners::EndReason`]): the one map from the store's [`End`], its
//! [`How`] and its [`Failure`]. Text is rendered from it by the readers, never stored.

use super::phase::{By, End, Failure, How, Site};
use super::transition::passed;
use forseti::Verdict;
use runstav::methods::runners::{CacheHits, EndReason};

/// A verdict as one lower-case word.
fn verdict_word(v: &Verdict) -> String {
    match v {
        Verdict::Pass | Verdict::Cached(_) => "pass",
        Verdict::Red => "red",
        Verdict::Crash => "crash",
        Verdict::Timeout => "timeout",
        Verdict::Oom => "oom",
        Verdict::Shed => "shed",
        Verdict::ContentionOom => "contention-oom",
        Verdict::Suspect(_) => "suspect",
        Verdict::Infra(_) => "infra",
        Verdict::Cancelled => "cancelled",
    }
    .to_string()
}

/// What END's compiler cache did for the job, as the wire says it: none when the end has none.
pub fn cache_hits(e: &End) -> Option<CacheHits> {
    let c = e.cache?;
    let total = c.hits + c.misses;
    if total == 0 {
        return None;
    }
    let rate = (c.hits * 100 + total / 2) / total;
    Some(CacheHits {
        hits: c.hits,
        misses: c.misses,
        rate_pct: u8::try_from(rate).unwrap_or(100),
    })
}

/// The reason END gives.
pub fn end_reason(e: &End) -> EndReason {
    match &e.how {
        // it ran and was cancelled, and the store holds no stop (that end is `How::Cancelled`): never a failed step
        How::Ran(site) if e.verdict == Verdict::Cancelled => EndReason::Stopped {
            by: match site {
                Site::Runner(r) => format!("runner {r} (the hub has no record of a stop)"),
                Site::Local => "the hub".into(),
            },
        },
        How::Ran(_) => match &e.failure {
            Some(Failure::Step {
                step,
                steps,
                exit,
                signal,
                ..
            }) => EndReason::StepFailed {
                step: *step,
                steps: *steps,
                exit: *exit,
                signal: *signal,
            },
            Some(Failure::Fetch {
                hosts,
                step,
                steps,
                exit,
                ..
            }) => EndReason::FetchFailed {
                hosts: hosts.clone(),
                step: *step,
                steps: *steps,
                exit: *exit,
            },
            Some(Failure::DoesNotCompile { line, exit, .. }) => EndReason::DoesNotCompile {
                line: line.clone(),
                exit: *exit,
            },
            Some(Failure::Tests { ran, failed, first }) => EndReason::TestsFailed {
                ran: *ran,
                failed: *failed,
                first: first.clone(),
            },
            Some(Failure::Infra { class, detail }) => EndReason::Infra {
                class: class.clone(),
                detail: detail.clone(),
            },
            Some(Failure::TimedOut { limit_s }) => EndReason::TimedOut { limit_s: *limit_s },
            // a row an older hub wrote: only its verdict is left
            None if passed(&e.verdict) => EndReason::Passed,
            None => match &e.verdict {
                Verdict::Timeout => EndReason::TimedOut { limit_s: 0 },
                Verdict::Infra(text) => EndReason::Infra {
                    class: "infra".into(),
                    detail: text.clone(),
                },
                _ => EndReason::StepFailed {
                    step: 0,
                    steps: 0,
                    exit: None,
                    signal: None,
                },
            },
        },
        How::Cancelled(stop) => match &stop.by {
            By::Named(by) => EndReason::Stopped { by: by.clone() },
            By::DoesNotCompile { stage, job } => EndReason::NotRun {
                stage: stage.clone(),
                job: job.clone(),
            },
        },
        How::Need { job, verdict } => EndReason::NeedFailed {
            job: job.clone(),
            verdict: verdict_word(verdict),
        },
        How::NoMachine(_) => EndReason::NoMachine,
        How::InputFailed { input, job, last } => EndReason::InputFailed {
            input: input.clone(),
            job: job.clone(),
            last: last.clone(),
        },
        How::WaitedPast { limit_s, .. } => EndReason::WaitedPast { limit_s: *limit_s },
        How::Denied(_) => EndReason::Denied,
        How::BuildLost { why } => EndReason::Infra {
            class: "build lost".into(),
            detail: why.clone(),
        },
        How::Lost(runner) => EndReason::RunnerLost {
            runner: runner.clone(),
        },
        // the wire's reason is the restart; the typed cause (gone, rebooted) is in the store and in the end's words
        How::HubRestarted | How::ProcessLost(_) => EndReason::HubRestarted,
        How::Oom(_) => EndReason::Oom,
    }
}

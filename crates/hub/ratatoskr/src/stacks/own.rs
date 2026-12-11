//! The dump's own cost, kept off the stall check (docs/develop/hub.md, "Debug"): tokio's task dump pauses the runtime's
//! workers, so it makes the canaries late, and the stall check would report the diagnosis of a stall as a second stall (and
//! the control watch would count it as a hang). So the task part
//! - is not started while a worker is held in a poll (tokio's dump cannot finish then, and the workers that reached its
//!   barrier wait for it in vain): [`GATE`];
//! - is not started again by a stall within [`Limits::every`] of the last one (a signal, `debug stacks`, always may);
//! - holds the runtime's own work (`saman::stall::own`) for as long as it runs, for [`Limits::bound`] at most, so the stall
//!   check names the hold and does not judge it. A hold past its bound is judged again.
//!
//! The excuse is never silent: [`own_text`] (a part of the dump) and [`own_json`] (`hub_status`) show the hold now and
//! how many holds each cause made since the start.

use serde_json::{Value, json};
use std::time::Duration;

/// How long a thread may be inside a poll before the task dump is not started.
pub const GATE: Duration = Duration::from_millis(100);

/// The cause the task dump names its hold by.
pub const CAUSE: &str = "task dump";

/// The variable of [`Limits::bound`], in ms.
pub const BOUND_VAR: &str = "DRGNX_RATATOSKR_OWN_BOUND_MS";

/// The variable of [`Limits::every`], in s.
pub const EVERY_VAR: &str = "DRGNX_RATATOSKR_DUMP_EVERY_S";

/// The two limits of the task dump, with the defaults the docs name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// How long the hold of a task dump excuses the stall check at most (default 3 s: the part's 2 s wait and a margin).
    pub bound: Duration,
    /// How soon after a task dump a stall may ask for another (default 30 s).
    pub every: Duration,
}

impl Limits {
    pub const DEFAULT: Limits = Limits {
        bound: Duration::from_secs(3),
        every: Duration::from_secs(30),
    };

    /// The limits from the two variables' values: a value that is not a number is the default.
    pub fn from_vars(bound_ms: Option<&str>, every_s: Option<&str>) -> Limits {
        let number = |v: Option<&str>| v.and_then(|v| v.trim().parse::<u64>().ok());
        Limits {
            bound: number(bound_ms).map_or(Self::DEFAULT.bound, Duration::from_millis),
            every: number(every_s).map_or(Self::DEFAULT.every, Duration::from_secs),
        }
    }

    /// The limits from the environment (the two variables above).
    pub fn from_env() -> Limits {
        Limits::from_vars(
            std::env::var(BOUND_VAR).ok().as_deref(),
            std::env::var(EVERY_VAR).ok().as_deref(),
        )
    }
}

/// Who asked for the dump.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// The user: the signal or `ratatoskr debug stacks`.
    User,
    /// The control watch, at the start of a stall.
    Stall,
}

/// The text of the "runtime tasks" part. HELD: each thread inside a poll now (`saman::stall::holders(GATE)`); SINCE_LAST:
/// the time since the last task dump ran; DUMP: tokio's task dump (the part's thread waits for it).
pub fn tasks_part(
    held: &[(String, i64, String, u128)],
    since_last: Option<Duration>,
    ask: Ask,
    limits: Limits,
    dump: impl FnOnce() -> String,
) -> String {
    if !held.is_empty() {
        let who = held
            .iter()
            .map(|(thread, _, task, ms)| format!("{thread} in {task} for {ms} ms"))
            .collect::<Vec<_>>()
            .join("; ");
        return format!(
            "not run: a worker is held in a poll (tokio's task dump cannot finish then): {who}"
        );
    }
    if ask == Ask::Stall
        && let Some(last) = since_last
        && last < limits.every
    {
        return format!(
            "not run: the last task dump ran {} s ago (a stall asks at most once in {} s)",
            last.as_secs(),
            limits.every.as_secs()
        );
    }
    // the hold lasts as long as the dump runs: the stall check names it and does not judge the lateness it makes
    let _hold = saman::stall::own(CAUSE, limits.bound);
    dump()
}

/// The part "own work": the hold now and how many holds each cause made since the start.
pub fn own_text(now: Option<saman::stall::Own>, counts: &[(&'static str, u64)]) -> String {
    let mut out = match now {
        Some(o) => format!("now: {} for {} ms\n", o.cause, o.age.as_millis()),
        None => "none now\n".to_owned(),
    };
    if counts.is_empty() {
        out.push_str("no holds since the start\n");
    } else {
        out.push_str("holds since the start:\n");
        for (cause, n) in counts {
            out.push_str(&format!("  {cause}: {n}\n"));
        }
    }
    out
}

/// `hub_status`'s `own_work`: the hold now (or null) and the holds per cause since the start.
pub fn own_json(now: Option<saman::stall::Own>, counts: &[(&'static str, u64)]) -> Value {
    let holds: serde_json::Map<String, Value> = counts
        .iter()
        .map(|(cause, n)| ((*cause).to_owned(), json!(n)))
        .collect();
    json!({
        "now": now.map(|o| json!({"cause": o.cause, "age_ms": o.age.as_millis() as u64})),
        "holds": holds,
    })
}

#[cfg(test)]
mod tests;

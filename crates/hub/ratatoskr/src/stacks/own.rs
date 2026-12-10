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
        let _unused = (bound_ms, every_s);
        Limits {
            bound: Duration::ZERO,
            every: Duration::ZERO,
        }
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
    let _unused = (held, since_last, ask, limits);
    dump()
}

/// The part "own work": the hold now and how many holds each cause made since the start.
pub fn own_text(now: Option<saman::stall::Own>, counts: &[(&'static str, u64)]) -> String {
    let _unused = (now, counts);
    String::new()
}

/// `hub_status`'s `own_work`: the hold now (or null) and the holds per cause since the start.
pub fn own_json(now: Option<saman::stall::Own>, counts: &[(&'static str, u64)]) -> Value {
    let _unused = (now, counts);
    json!(null)
}

#[cfg(test)]
mod tests;

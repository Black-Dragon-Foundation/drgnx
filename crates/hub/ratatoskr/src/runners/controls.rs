//! The manual controls of jobs and runners, and who may use them (docs/guide/jobs.md, "Controls"; docs/develop/
//! coordination.md, "The permissions matrix"): `jobs move`, `jobs start --force`, `jobs project send`, and the
//! `urgent` priority and the runner switch and bench.
//!
//! The user's own connection always may. An agent's session goes through the matrix's row for the control
//! (`job.move`, `job.force`, `job.send-mode`, `job.urgent`, `runner.switch`, `runner.bench`): Allow runs it, Never
//! refuses it with the matrix's reason, Ask refuses it with the matrix card until the user says yes, as `exec/start`'s
//! `job.keys` does. Every use names who did it (the job's record, one WARN line of the hub): [`who_text`].

use super::jobs::{error, is_session};
use crate::dispatch::Caller;
use crate::front::Front;
use norn::matrix::Action;
use runstav::wire::{Error, ErrorCode};

/// How a record and a log line name an agent's session: `agent NAME (session SID)`; a session whose agent has no name
/// is named by its session alone.
pub fn who_text(agent: Option<&str>, sid: &str) -> String {
    match agent {
        Some(name) if !name.is_empty() => format!("agent {name} (session {sid})"),
        _ => format!("agent (session {sid})"),
    }
}

/// The matrix's verdict on ACTION for C, and who C is: `user` for the user's own connection (no gate), else the session's
/// name from [`who_text`]. A refusal is `not-allowed` with the matrix's reason (Never), or with its card (Ask).
pub async fn gate_control(f: &Front, c: &Caller, action: Action) -> Result<String, Error> {
    use crate::matrix_gate::{ActionCtx, Gate};
    let Some(sid) = c.sid.as_deref() else {
        // an agent's class with no session id is never the user's; with no one to name it is refused
        if is_session(c) {
            return Err(error(
                ErrorCode::NotAllowed,
                format!(
                    "{}: a connection with no session cannot name who asks",
                    action.id()
                ),
            ));
        }
        return Ok(crate::runners::queue::USER.to_string());
    };
    let who = f.core.agents.who(sid).unwrap_or(norn::matrix::Who {
        role: Some(runstav::methods::matrix::Role::Worker),
        ..Default::default()
    });
    let name = who_text(who.agent.as_deref(), sid);
    let ctx = ActionCtx::of_session(&f.core.runs.scopes(), sid);
    match f
        .core
        .matrix
        .decide(&f.settings, &f.writer, who, action, ctx)
        .await
    {
        Gate::Allow => Ok(name),
        Gate::Never(why) => Err(error(ErrorCode::NotAllowed, why)),
        Gate::Ask(card) => Err(error(
            ErrorCode::NotAllowed,
            format!("{} needs the user's yes (matrix card {card})", action.id()),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::who_text;

    /// [D] pure: a record names an agent by its name and session, and a user's own connection is `user`
    #[test]
    fn a_record_names_the_agent_and_its_session() {
        assert_eq!(who_text(Some("w1"), "s7"), "agent w1 (session s7)");
        assert_eq!(who_text(None, "s7"), "agent (session s7)");
        assert_eq!(who_text(Some(""), "s7"), "agent (session s7)");
    }
}

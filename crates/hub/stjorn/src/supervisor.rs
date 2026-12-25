//! The supervisor (Task 23; `docs/guide/agents.md`): rules per session and job with thresholds per kind of work —
//! `silent`, `repeat`, `no-progress`, `dead-wait`, `lease`, `refusals`, `unrecorded`, `manager-context`, `context` —
//! each pausing the agent after its tool call and making a `supervisor` card with fixes (and the `supervisor` event);
//! the two context rules rotate instead.  A task in `gate-wait` (the hub runs its gates) is not `silent` and keeps
//! its lease.
//! No model call.  Not the hub's own `ensure`/`stop` (`ratatoskr::supervise`).
//!
//! [`judge`] is the rules as a pure function of what was observed, the thresholds and a clock; [`run`] ticks once a
//! second, reads the sessions ([`Obs`]) and the facts the graph and the jobs hold ([`Facts`]), and acts on a rule the
//! first time it holds (it fires again only after the condition cleared).

use crate::host::Host;
use runstav::methods::agents::SessionStatus;
use runstav::methods::matrix::Role;
use runstav::methods::timeline::SupervisorRule as Rule;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use stofn::origin::HoldSource;

/// How long a burst of session changes is gathered before the rules are looked at once.
const BURST: Duration = Duration::from_secs(1);

/// What one session shows (read by `Session::observe`).
#[derive(Clone, Debug)]
pub struct Obs {
    pub sid: String,
    pub task: Option<String>,
    pub role: Role,
    pub cwd: PathBuf,
    pub status: SessionStatus,
    /// The agent's last update (or its turn's start), seconds since the epoch.
    pub last_update: f64,
    /// Waiting on the user or a machine slot: silence is not the agent's.
    pub busy_elsewhere: bool,
    /// The most a tool call (same title and input) was repeated in this turn.
    pub max_repeat: u32,
    /// Tokens the finished turns used.
    pub tokens: u64,
    /// Waits refused in this turn.
    pub refusals: u32,
    /// Share of the context window used.
    pub context: Option<f64>,
    /// Tokens of the context window used.
    pub context_tokens: Option<f64>,
    /// The jobs this session started that run.
    pub jobs: Vec<String>,
    /// The user holds its wheel (or is taking it): it is stopped on purpose, so no rule holds for it.
    pub held: bool,
}

/// What is read elsewhere (the graph, the job rows, the tree) for one session.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    /// Lines changed in the session's tree, read only when the tokens could trip `no-progress`.
    pub lines: Option<u64>,
    /// The task's lease runs out at this time.
    pub lease_until: Option<f64>,
    /// The session's report names things it did not record (Task 21).
    pub unrecorded: bool,
    /// Jobs the session waits for that are gone.
    pub dead_jobs: Vec<String>,
    /// The task waits on its gates (`gate-wait`: a gate's run in flight): its silence and its lease are the hub's,
    /// not the agent's.
    pub gate_wait: bool,
    /// The task's rule pack rotates its agent past this many context tokens (`:context-share`).
    pub rotate_at: Option<u64>,
}

/// The thresholds (settings of Task 13).
#[derive(Clone, Debug)]
pub struct Thresholds {
    pub silent_task: u64,
    pub silent_brainstorm: u64,
    pub repeat: u32,
    pub tokens_per_line: u64,
    pub refusals: u32,
    pub manager_context: f64,
    /// One lease interval: a task not beating for two of them is lost.
    pub lease_secs: f64,
}

impl Default for Thresholds {
    fn default() -> Thresholds {
        Thresholds {
            silent_task: 600,
            silent_brainstorm: 1800,
            repeat: 3,
            tokens_per_line: 20_000,
            refusals: 3,
            manager_context: 0.7,
            lease_secs: norn::write::tasks::LEASE_SECS,
        }
    }
}

impl Thresholds {
    /// From the settings as the hub holds them.
    pub fn of(v: &crate::settings::RuntimeValues) -> Thresholds {
        let d = Thresholds::default();
        let silent = |kind: &str, default: u64| {
            v.agents_silent_after
                .iter()
                .find(|(k, _)| k == kind)
                .map_or(default, |(_, s)| *s)
        };
        Thresholds {
            silent_task: silent("task", d.silent_task),
            silent_brainstorm: silent("brainstorm", d.silent_brainstorm),
            repeat: v.agents_repeat_limit,
            tokens_per_line: v.agents_no_progress_tokens,
            refusals: v.agents_wait_refusals,
            manager_context: v.agents_manager_context,
            lease_secs: d.lease_secs,
        }
    }
}

/// A chat is brainstorming; every other session works on a task.
fn brainstorm(o: &Obs) -> bool {
    o.role == Role::Chat
}

/// Whether the tokens could trip `no-progress` (so the lines are worth reading).
pub fn may_stall_on_lines(o: &Obs, t: &Thresholds) -> bool {
    !brainstorm(o) && t.tokens_per_line > 0 && o.tokens > t.tokens_per_line
}

/// The rules that hold for O now, each with the words of its card.  Pure: NOW and the thresholds are arguments.
pub fn judge(o: &Obs, f: &Facts, t: &Thresholds, now: f64) -> Vec<(Rule, String)> {
    let mut out = Vec::new();
    // a session the user holds the wheel of is stopped on purpose: no stall, no other rule
    if o.status == SessionStatus::Exited || o.held {
        return out;
    }
    let after = if brainstorm(o) {
        t.silent_brainstorm
    } else {
        t.silent_task
    };
    // gate-wait mutes `silent` and `lease`: the hub runs the task's gates
    if o.status == SessionStatus::Busy
        && !o.busy_elsewhere
        && !f.gate_wait
        && after > 0
        && now - o.last_update >= after as f64
    {
        out.push((
            Rule::Silent,
            format!(
                "no update for {} s (limit {after} s)",
                (now - o.last_update) as u64
            ),
        ));
    }
    if t.repeat > 0 && o.max_repeat >= t.repeat {
        out.push((
            Rule::Repeat,
            format!("the same command {} times in one turn", o.max_repeat),
        ));
    }
    if may_stall_on_lines(o, t)
        && let Some(lines) = f.lines
        && o.tokens / lines.max(1) > t.tokens_per_line
    {
        out.push((
            Rule::NoProgress,
            format!("{} tokens for {lines} changed lines", o.tokens),
        ));
    }
    if o.status == SessionStatus::Waiting && !f.dead_jobs.is_empty() {
        out.push((
            Rule::DeadWait,
            format!("waits for {}, which is gone", f.dead_jobs.join(", ")),
        ));
    }
    if let Some(until) = f.lease_until
        && !f.gate_wait
        && now >= until + t.lease_secs
    {
        out.push((
            Rule::Lease,
            format!("its task lease ran out {} s ago", (now - until) as u64),
        ));
    }
    if t.refusals > 0 && o.refusals >= t.refusals {
        out.push((
            Rule::Refusals,
            format!("{} refused waits in one turn", o.refusals),
        ));
    }
    if f.unrecorded {
        out.push((
            Rule::Unrecorded,
            "its report names work it did not record".into(),
        ));
    }
    if o.role == Role::Manager
        && let Some(c) = o.context
        && c >= t.manager_context
    {
        out.push((
            Rule::ManagerContext,
            format!("{:.0} % of its context window is used", c * 100.0),
        ));
    } else if o.role != Role::Manager
        && let (Some(at), Some(used)) = (f.rotate_at, o.context_tokens)
        && used >= at as f64
    {
        out.push((
            Rule::Context,
            format!(
                "{} tokens of context, past its rule pack's {at}",
                used as u64
            ),
        ));
    }
    out
}

/// The seconds from NOW until a time rule of [`judge`] will hold for O with nothing else changed (the `silent` limit, the
/// task lease's end), when one will. Pure. A rule that no event announces is a deadline: the loop waits to it once.
pub fn next_due(o: &Obs, f: &Facts, t: &Thresholds, now: f64) -> Option<f64> {
    if o.status == SessionStatus::Exited || o.held || f.gate_wait {
        return None;
    }
    let after = if brainstorm(o) {
        t.silent_brainstorm
    } else {
        t.silent_task
    };
    let silent = (o.status == SessionStatus::Busy && !o.busy_elsewhere && after > 0)
        .then_some(o.last_update + after as f64 - now)
        .filter(|left| *left > 0.0);
    let lease = f
        .lease_until
        .map(|until| until + t.lease_secs - now)
        .filter(|left| *left > 0.0);
    match (silent, lease) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// The fixes a card offers for RULE.
pub fn fixes(rule: Rule) -> Vec<&'static str> {
    match rule {
        Rule::Silent | Rule::NoProgress => vec!["restart", "raise-time-box", "move-model"],
        Rule::Repeat | Rule::Refusals => vec!["restart", "move-model"],
        Rule::DeadWait | Rule::Lease => vec!["restart", "kill-process"],
        Rule::Unrecorded => vec!["restart"],
        Rule::ManagerContext | Rule::Context => vec!["rotate"],
    }
}

/// The rules' state: which rule holds for which session, so a card is made once until the condition clears.
#[derive(Default)]
pub struct Supervisor {
    held: Mutex<HashSet<(String, String)>>,
}

fn name(rule: Rule) -> String {
    serde_json::to_value(rule)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

impl Supervisor {
    /// The rules of FOUND (for session SID) that did not hold at the last look; the others are remembered.
    fn fresh(&self, sid: &str, found: Vec<(Rule, String)>) -> Vec<(Rule, String)> {
        let mut held = saman::lock(&self.held);
        held.retain(|(s, r)| s != sid || found.iter().any(|(f, _)| &name(*f) == r));
        found
            .into_iter()
            .filter(|(r, _)| held.insert((sid.to_string(), name(*r))))
            .collect()
    }

    /// Sessions the hub no longer holds are forgotten.
    fn only(&self, sids: &HashSet<&str>) {
        let mut held = saman::lock(&self.held);
        held.retain(|(s, _)| sids.contains(s.as_str()));
    }

    /// One look at every session at NOW: new findings pause their agent and make a card. The seconds until the next time
    /// rule will hold for any session ([`next_due`]), when one will.
    pub async fn tick(&self, f: &dyn Host, now: f64) -> Option<f64> {
        let obs = f.agents().observations();
        self.only(&obs.iter().map(|o| o.sid.as_str()).collect());
        let t = Thresholds::of(&f.settings().current().loaded.values);
        let mut due: Option<f64> = None;
        for o in obs {
            let facts = facts_of(f, &o, &t).await;
            for (rule, text) in self.fresh(&o.sid, judge(&o, &facts, &t, now)) {
                act(f, &o, rule, &text).await;
            }
            if let Some(left) = next_due(&o, &facts, &t, now) {
                due = Some(due.map_or(left, |d| d.min(left)));
            }
        }
        due
    }
}

/// Read what [`judge`] needs beyond the observation.
async fn facts_of(f: &dyn Host, o: &Obs, t: &Thresholds) -> Facts {
    let mut facts = Facts::default();
    if o.status == SessionStatus::Waiting {
        for j in &o.jobs {
            // no answer is never "dead": the job stays waited on
            let gone = match f.jobs().get(j).await {
                Ok(Some(r)) => {
                    !matches!(
                        r.status,
                        runstav::methods::exec::ExecStatus::Running
                            | runstav::methods::exec::ExecStatus::Queued
                    ) || matches!(f.jobs().process_gone(j).await, Ok(true))
                }
                Ok(None) => true,
                Err(_) => false,
            };
            if gone {
                facts.dead_jobs.push(j.clone());
            }
        }
    }
    if may_stall_on_lines(o, t) {
        facts.lines = changed_lines(&o.cwd).await;
    }
    if let Some(task) = o.task.clone() {
        let (done, _) = crate::orch::gates::ended_ids(f).await;
        facts.gate_wait = f.orch().waiting(&task, |id| done.contains(id));
        let (sid, task_id) = (o.sid.clone(), task.clone());
        let read = f
            .writer()
            .db
            .read(move |c| {
                let lease = norn::read::tasks::task_row(c, &task_id)?
                    .filter(|r| matches!(r.status.as_deref(), Some("claimed" | "running")))
                    .and_then(|r| r.lease_until);
                let mut st = c.prepare(
                    "select data from entity where kind = 'report' and retired_tx is null \
                     and json_extract(data, '$.session') = ?1",
                )?;
                let rows = st.query_map([&sid], |r| r.get::<_, String>(0))?;
                let mut unrecorded = false;
                for data in rows.flatten() {
                    let d: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
                    unrecorded |= d["unrecorded"].as_array().is_some_and(|a| !a.is_empty());
                }
                // a workflow task (its job has a rule pack) rotates past the pack's share
                let share = match norn::read::tasks::task_job(c, &task_id)? {
                    Some(job) => norn::read::evidence::pack_of_job(c, &job)?
                        .and_then(|p| u64::try_from(p.context_share).ok())
                        .filter(|n| *n > 0),
                    None => None,
                };
                Ok((lease, unrecorded, share))
            })
            .await;
        if let Ok((lease, unrecorded, share)) = read {
            facts.lease_until = lease;
            facts.unrecorded = unrecorded;
            facts.rotate_at = share;
        }
    }
    facts
}

/// Added plus deleted lines of the tree against HEAD (none when it is no repository).
async fn changed_lines(cwd: &std::path::Path) -> Option<u64> {
    let cwd = cwd.to_path_buf();
    crate::clock::blocking(move |b| {
        let out = crate::proc::Command::new("git")
            .args(["diff", "--numstat", "HEAD"])
            .current_dir(cwd)
            .output(b)
            .ok()
            .filter(|o| o.status.success())?;
        Some(
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter_map(|l| {
                    let mut p = l.split_whitespace();
                    Some(p.next()?.parse::<u64>().ok()? + p.next()?.parse::<u64>().ok()?)
                })
                .sum(),
        )
    })
    .await
    .ok()
    .flatten()
}

/// Pause the agent (not for `manager-context` or `context`: those are rotated first, one path, and the card says it was), make
/// the card, announce it.
async fn act(f: &dyn Host, o: &Obs, rule: Rule, text: &str) {
    let mut text = text.to_string();
    let mut deferred = false;
    if matches!(rule, Rule::ManagerContext | Rule::Context) {
        use crate::manager::Rotation;
        let said = match crate::manager::rotate_for_context(f, &o.sid).await {
            Rotation::Done if rule == Rule::Context => {
                "rotated: a fresh session was started with its task's brief in the same worktree"
            }
            Rotation::Done => {
                "rotated: a fresh session was started with its digest and open decisions"
            }
            Rotation::Deferred => {
                deferred = true;
                "its turn is running: it is rotated when the turn ends"
            }
            Rotation::Failed => "could not be rotated",
        };
        text = format!("{text}; {said}");
    } else {
        annall::done(
            f.agents().cancel_after_tool(&o.sid, HoldSource::Supervisor),
            "supervisor",
        );
    }
    let text = text.as_str();
    if rule == Rule::Silent {
        f.agents().mark_stalled(&o.sid);
    }
    let rule_name = name(rule);
    let data = json!({
        "session": o.sid, "rule": rule_name, "text": text, "fixes": fixes(rule), "choices": fixes(rule),
    });
    let card = norn::write::cards::NewCard {
        job: None,
        task: o.task.clone(),
        kind: Some("supervisor".into()),
        title: Some(format!("{rule_name}: {text}")),
        data: Some(data),
    };
    let at = crate::clock::wall_secs();
    let made = f
        .writer()
        .db
        .write(
            urdr::graph::TxMeta::new("hub", urdr::graph::Class::System, "supervisor"),
            move |tx| norn::write::cards::card_create(tx, card, at),
        )
        .await;
    match made {
        Ok(id) => {
            if deferred {
                crate::manager::note_card(f, &o.sid, id).await;
            }
            f.writer().signals.wrote();
            f.broadcast(
                "supervisor",
                json!({
                    "rule": rule_name, "session": o.sid, "task": o.task, "card": id, "text": text,
                }),
            );
        }
        Err(e) => tracing::warn!("a supervisor card was not made: {e}"),
    }
}

/// Wait SECS (for ever when none): the one deadline of a time rule ([`next_due`]).
async fn until(secs: Option<f64>) {
    match secs {
        // timer: deadline — the time a session's silence or a task lease reaches its limit; no event announces it
        Some(s) => crate::clock::sleep(Duration::from_secs_f64(s)).await,
        None => std::future::pending().await,
    }
}

/// The hub's loop (spawned once by the server): the rules are looked at when a session changed or the graph committed,
/// and at the one time a time rule will hold ([`next_due`]). Never on an interval.
pub async fn run(f: Arc<dyn Host>) {
    let mut moved = f.agents().changes();
    let mut commits = f.writer().signals.watch_commits();
    loop {
        let now = crate::clock::wall_secs();
        let due = f.supervisor().tick(&f, now).await;
        tokio::select! {
            r = moved.changed() => {
                if r.is_err() {
                    return;
                }
            }
            r = commits.changed() => {
                if r.is_err() {
                    return;
                }
            }
            () = until(due) => {}
        }
        // timer: deadline — the quiet period that makes a burst of changes one look at the rules
        crate::clock::sleep(BURST).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obs() -> Obs {
        Obs {
            sid: "s1".into(),
            task: Some("t1".into()),
            role: Role::Worker,
            cwd: PathBuf::from("/tmp"),
            status: SessionStatus::Busy,
            last_update: 1000.0,
            busy_elsewhere: false,
            max_repeat: 0,
            tokens: 0,
            refusals: 0,
            context: None,
            context_tokens: None,
            jobs: vec![],
            held: false,
        }
    }

    fn rules(o: &Obs, f: &Facts, now: f64) -> Vec<Rule> {
        judge(o, f, &Thresholds::default(), now)
            .into_iter()
            .map(|(r, _)| r)
            .collect()
    }

    #[test]
    fn silent_fires_at_the_threshold_of_its_kind_of_work() {
        let (o, f) = (obs(), Facts::default());
        assert!(rules(&o, &f, 1599.0).is_empty());
        assert_eq!(rules(&o, &f, 1600.0), vec![Rule::Silent]);
        let chat = Obs {
            role: Role::Chat,
            ..obs()
        };
        assert!(rules(&chat, &f, 1600.0).is_empty());
        assert_eq!(rules(&chat, &f, 2800.0), vec![Rule::Silent]);
        let waiting = Obs {
            busy_elsewhere: true,
            ..obs()
        };
        assert!(rules(&waiting, &f, 9000.0).is_empty());
    }

    #[test]
    fn next_due_is_the_time_left_to_the_rule_that_will_fire() {
        let t = Thresholds::default();
        let (o, f) = (obs(), Facts::default());
        // silent fires at 1600 (last update 1000 + 600): 100 s from 1500
        assert_eq!(next_due(&o, &f, &t, 1500.0), Some(100.0));
        // and the rule holds at exactly the time the wait names
        assert!(rules(&o, &f, 1500.0).is_empty());
        assert_eq!(rules(&o, &f, 1600.0), vec![Rule::Silent]);
        // already past: nothing to wait for (it fires at this pass, it does not wait)
        assert_eq!(next_due(&o, &f, &t, 1600.0), None);
        // a lease that ends sooner than the silence wins
        let lease = Facts {
            lease_until: Some(1550.0 - t.lease_secs),
            ..Facts::default()
        };
        assert_eq!(next_due(&o, &lease, &t, 1500.0), Some(50.0));
        // no time rule for a session that is not busy, held, or waiting on its gates
        let idle = Obs {
            status: SessionStatus::Idle,
            ..obs()
        };
        assert_eq!(next_due(&idle, &Facts::default(), &t, 1500.0), None);
        let held = Obs {
            held: true,
            ..obs()
        };
        assert_eq!(next_due(&held, &Facts::default(), &t, 1500.0), None);
        let gated = Facts {
            gate_wait: true,
            ..Facts::default()
        };
        assert_eq!(next_due(&o, &gated, &t, 1500.0), None);
        // a session waiting elsewhere is not judged by silence
        let elsewhere = Obs {
            busy_elsewhere: true,
            ..obs()
        };
        assert_eq!(next_due(&elsewhere, &Facts::default(), &t, 1500.0), None);
    }

    #[test]
    fn repeat_refusals_and_manager_context_hold_at_their_limits() {
        let f = Facts::default();
        let o = Obs {
            max_repeat: 3,
            refusals: 3,
            ..obs()
        };
        assert_eq!(rules(&o, &f, 1000.0), vec![Rule::Repeat, Rule::Refusals]);
        let o = Obs {
            max_repeat: 2,
            refusals: 2,
            ..obs()
        };
        assert!(rules(&o, &f, 1000.0).is_empty());
        let m = Obs {
            role: Role::Manager,
            context: Some(0.71),
            ..obs()
        };
        assert_eq!(rules(&m, &f, 1000.0), vec![Rule::ManagerContext]);
        let w = Obs {
            context: Some(0.99),
            ..obs()
        };
        assert!(rules(&w, &f, 1000.0).is_empty());
    }

    #[test]
    fn brainstorm_is_not_judged_by_lines() {
        let f = Facts {
            lines: Some(0),
            ..Facts::default()
        };
        let task = Obs {
            tokens: 50_000,
            ..obs()
        };
        assert_eq!(rules(&task, &f, 1000.0), vec![Rule::NoProgress]);
        let chat = Obs {
            role: Role::Chat,
            tokens: 50_000,
            ..obs()
        };
        assert!(!may_stall_on_lines(&chat, &Thresholds::default()));
        assert!(rules(&chat, &f, 1000.0).is_empty());
        // 50 000 tokens over 3 lines is 16 666 each: under the limit
        let f = Facts {
            lines: Some(3),
            ..Facts::default()
        };
        assert!(rules(&task, &f, 1000.0).is_empty());
    }

    #[test]
    fn dead_wait_lease_and_unrecorded_come_from_the_facts() {
        let waiting = Obs {
            status: SessionStatus::Waiting,
            ..obs()
        };
        let dead = Facts {
            dead_jobs: vec!["j1".into()],
            ..Facts::default()
        };
        assert_eq!(rules(&waiting, &dead, 1000.0), vec![Rule::DeadWait]);
        // a busy session with the same facts is not waiting
        assert!(rules(&obs(), &dead, 1000.0).is_empty());
        let lease = Facts {
            lease_until: Some(2000.0),
            ..Facts::default()
        };
        let beating = Obs {
            last_update: 2899.0,
            ..obs()
        };
        assert!(rules(&beating, &lease, 2899.0).is_empty());
        let beating = Obs {
            last_update: 2900.0,
            ..obs()
        };
        assert_eq!(rules(&beating, &lease, 2900.0), vec![Rule::Lease]);
        let un = Facts {
            unrecorded: true,
            ..Facts::default()
        };
        assert_eq!(rules(&obs(), &un, 1000.0), vec![Rule::Unrecorded]);
    }

    #[test]
    fn a_task_waiting_on_its_gates_is_not_silent_and_keeps_its_lease() {
        let gated = Facts {
            lease_until: Some(2000.0),
            gate_wait: true,
            ..Facts::default()
        };
        // silent for an hour and its lease long gone: the hub runs its gates, not the agent
        assert!(rules(&obs(), &gated, 5000.0).is_empty());
        // the other rules still hold
        let looping = Obs {
            max_repeat: 3,
            ..obs()
        };
        assert_eq!(rules(&looping, &gated, 5000.0), vec![Rule::Repeat]);
        let not = Facts {
            gate_wait: false,
            ..gated
        };
        assert_eq!(rules(&obs(), &not, 5000.0), vec![Rule::Silent, Rule::Lease]);
    }

    #[test]
    fn a_workflow_tasks_agent_rotates_past_its_packs_share() {
        let f = Facts {
            rotate_at: Some(120_000),
            ..Facts::default()
        };
        let w = |used: f64| Obs {
            context_tokens: Some(used),
            ..obs()
        };
        assert!(rules(&w(119_999.0), &f, 1000.0).is_empty());
        assert_eq!(rules(&w(120_000.0), &f, 1000.0), vec![Rule::Context]);
        // no pack share (a session outside a workflow): not rotated
        assert!(rules(&w(500_000.0), &Facts::default(), 1000.0).is_empty());
        // a manager keeps its own rule
        let m = Obs {
            role: Role::Manager,
            context: Some(0.71),
            ..w(130_000.0)
        };
        assert_eq!(rules(&m, &f, 1000.0), vec![Rule::ManagerContext]);
    }

    #[test]
    fn a_session_that_exited_is_not_judged() {
        let o = Obs {
            status: SessionStatus::Exited,
            max_repeat: 9,
            ..obs()
        };
        assert!(rules(&o, &Facts::default(), 9999.0).is_empty());
    }

    #[test]
    fn a_rule_fires_once_until_its_condition_clears() {
        let s = Supervisor::default();
        let one = || vec![(Rule::Silent, "x".to_string())];
        assert_eq!(s.fresh("a", one()).len(), 1);
        assert!(s.fresh("a", one()).is_empty());
        assert_eq!(s.fresh("b", one()).len(), 1);
        assert!(s.fresh("a", vec![]).is_empty());
        assert_eq!(s.fresh("a", one()).len(), 1);
        s.only(&HashSet::from(["b"]));
        assert_eq!(s.fresh("a", one()).len(), 1);
    }

    #[test]
    fn thresholds_come_from_the_settings() {
        let v = crate::settings::RuntimeValues {
            agents_silent_after: vec![("task".into(), 1), ("brainstorm".into(), 5)],
            agents_repeat_limit: 2,
            ..Default::default()
        };
        let t = Thresholds::of(&v);
        assert_eq!((t.silent_task, t.silent_brainstorm, t.repeat), (1, 5, 2));
        let t = Thresholds::of(&crate::settings::RuntimeValues {
            agents_silent_after: vec![],
            ..Default::default()
        });
        assert_eq!(t.silent_task, 600);
    }
}

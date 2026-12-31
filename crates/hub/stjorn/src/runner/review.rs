//! Plan runs: the review hand-off, the merge flow, the stalled nudge, the cards the user answers and the clash
//! reviewers (Task 16b).
//!
//! [`PlanHooks`] is the runner's [`Hooks`]: after each step of a running job it looks, with no git on the tick (git
//! runs in tasks of its own, with deadlines), at
//!
//! - **workers** whose turn ended with the task open: a provider at its limit hands the task to the next profile
//!   ([`super::fallback`]); any other end is a reminder, then a `stalled` card;
//! - **tasks in review**: once the worker's turn is over a reviewer starts on the first profile of the `review`
//!   route (any provider; the clash rules may hold the review, [`clash::before_review`]), its last line `VERDICT:`
//!   decides ([`verdict`]): a pass is accepted for every file at its current diff and the task merges into the job's
//!   branch (the gate, [`super::RunGit::merge_gate`]; a `Gate::Ask` waits for its card and, answered yes, clears the
//!   branch and merges), a fail sends the task back to a worker with the reasons (the user after
//!   [`REVIEW_TRIES`]), no verdict is the user's;
//! - **tasks waiting for input** whose agent is gone: they go back to where they were;
//! - **clash cards** without a recommendation: a reviewer reads the card ([`clash::start_reviewers`]).

use super::clash::{self, Clash, ReviewerHook};
use super::fallback::{self, Ended, quote, said, set_status};
use super::{
    Caller, Error, HookFuture, Hooks, Loaded, Steps, TaskTree, changed, data_for, data_of,
    internal, invalid, load, now, put_in, raise_card, route, service, settle_cards, summary, tick,
    update_data, user, waits,
};
use crate::brief::Asked;
use crate::coord::fail;
use crate::hook_points;
use crate::host::Host;
use crate::matrix_gate::Gate;
use norn::lifecycle::card::FollowUpResult;
use norn::read::cards::Card;
use norn::read::tasks::Task;
use norn::write::cards::{CardSet, card_follow_up, card_set, card_settle, card_settle_pending};
use norn::write::decisions::{Decide, decide};
use norn::write::event::{Event, EventKind, event};
use norn::write::messages::{Send, mark, send};
use norn::write::review::review_mark;
use runstav::methods::agents::{SessionStatus, Snapshot, StartParams};
use runstav::methods::jobs::{ByMessage, CardParams, JobSummary, ReassignParams, ReplyParams};
use runstav::methods::matrix::Role;
use runstav::types::{AbsPath, Bounded, Id, StringOrNumber, TaskRef};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use stofn::origin::Origin;

/// Failed reviews after which the user decides (`drgnx-job-review-tries`).
pub const REVIEW_TRIES: i64 = 3;
/// Seconds a task may stay in review while its agent's turn goes on (`drgnx-job-review-turn-limit`).
pub const REVIEW_TURN_LIMIT: f64 = 600.0;
/// Times a lost clash reviewer is started (once, then once more).
const CLASH_STARTS: i64 = 2;

/// A reviewer session of a task.
#[derive(Clone, Debug)]
struct Reviewer {
    sid: String,
}

#[derive(Default)]
struct State {
    /// Task id → its reviewer.
    reviewers: HashMap<String, Reviewer>,
    /// Task ids (and `clash:<card>`) with a task of ours in flight: git or a start, off the tick.
    working: HashSet<String>,
    /// Session id → the entries looked at: a turn is read once.
    seen: HashMap<String, u64>,
    /// Task id → the matrix card its merge waits on (CI or build files changed).
    gates: HashMap<String, i64>,
    /// Task id → when it began to wait for its agent's turn to end.
    since: HashMap<String, f64>,
    /// Task id → what the gates last said of it, waiting or holding (logged once each time it changes, and shown with the
    /// task: `Hooks::waits`).
    waits: HashMap<String, String>,
}

/// The runner's hooks for review, fallback, nudges and the clash reviewers.
#[derive(Clone, Default)]
pub struct PlanHooks(Arc<Mutex<State>>);

impl PlanHooks {
    fn st(&self) -> MutexGuard<'_, State> {
        saman::lock(&self.0)
    }

    /// Log LINE, what the gates say of task TID of JOB, unless it is what they said last.
    fn said(&self, job: &str, tid: &str, line: String) {
        let mut st = self.st();
        if st.waits.get(tid) != Some(&line) {
            tracing::info!(job, task = tid, "{line}");
            st.waits.insert(tid.to_owned(), line);
        }
    }

    /// Whether no work that a pass started is under way.
    #[cfg(any(test, feature = "test-support"))]
    pub fn idle(&self) -> bool {
        self.st().working.is_empty()
    }

    fn busy(&self, key: &str) -> bool {
        self.st().working.contains(key)
    }

    /// Run F as a task of its own, with KEY marked in flight meanwhile.
    fn spawn<F>(&self, key: String, f: F)
    where
        F: std::future::Future<Output = ()> + std::marker::Send + 'static,
    {
        self.st().working.insert(key.clone());
        let me = self.clone();
        crate::clock::spawn("runner:review", async move {
            f.await;
            me.st().working.remove(&key);
        });
    }
}

impl Hooks for PlanHooks {
    fn tick<'a>(&'a self, front: &'a Arc<dyn Host>, job: &'a str) -> HookFuture<'a> {
        Box::pin(async move {
            if let Err(e) = self.drive(front, job).await {
                tracing::warn!("plan run {job}: review: {}", e.message);
            }
        })
    }

    fn stopped<'a>(&'a self, _front: &'a Arc<dyn Host>, job: &'a str) -> HookFuture<'a> {
        Box::pin(async move {
            let prefix = format!("{job}#");
            let mut st = self.st();
            st.reviewers.retain(|t, _| !t.starts_with(&prefix));
            st.gates.retain(|t, _| !t.starts_with(&prefix));
            st.waits.retain(|t, _| !t.starts_with(&prefix));
        })
    }

    fn waits(&self, task: &str) -> Option<String> {
        self.st().waits.get(task).cloned()
    }

    fn carded<'a>(
        &'a self,
        front: &'a Arc<dyn Host>,
        job: &'a str,
        clashes: Vec<Clash>,
    ) -> HookFuture<'a> {
        Box::pin(async move {
            struct Collect(Vec<Clash>);
            impl ReviewerHook for Collect {
                fn start(&mut self, clash: &Clash, _long: bool) {
                    self.0.push(clash.clone());
                }
            }
            let mut c = Collect(Vec::new());
            clash::start_reviewers(&mut c, &clashes);
            let Ok(Some(l)) = load(front, job, false).await else {
                return;
            };
            for k in c.0 {
                let Some(card) = l.open_cards.iter().find(|x| {
                    x.kind.as_deref() == Some("clash")
                        && x.data
                            .as_ref()
                            .and_then(|d| d.get("key"))
                            .and_then(Value::as_str)
                            == Some(k.key.as_str())
                }) else {
                    continue;
                };
                self.start_clash(front, job, card.id);
            }
        })
    }
}

/// Between turns with nothing queued (a failed turn leaves the session paused: it is idle all the same).
fn is_idle(s: &Snapshot) -> bool {
    s.status == Some(SessionStatus::Idle) && s.queue.is_empty()
}

/// Idle and not held (a budget pause holds a session after its turn).
fn is_free(s: &Snapshot) -> bool {
    is_idle(s) && s.paused != Some(true)
}

fn is_alive(s: &Snapshot) -> bool {
    s.status != Some(SessionStatus::Exited)
}

/// Session SID reviews a task: its record says so (`review`), so the task's forecast sample takes its worker's
/// profile, not the reviewer's.  Best effort, as the session's own record is.
async fn mark_review(front: &dyn Host, sid: &str) {
    use urdr::graph::entity;
    let id = format!("session:{sid}");
    let refused = |e: urdr::graph::WriteError| norn::store::CoordError::Refused(e.to_string());
    let r = front
        .writer()
        .write(&user(), "agents/start", move |tx| {
            let found = entity::by_id(tx.sql(), &id)
                .map_err(|e| norn::store::CoordError::Refused(e.to_string()))?;
            if let Some(e) = found.filter(|e| e.retired_tx.is_none()) {
                norn::recorded::mark(tx, e.n, json!({"review": true})).map_err(refused)?;
            }
            Ok(())
        })
        .await;
    if let Err(e) = r {
        tracing::warn!(sid, "the reviewer's session is not marked: {e}");
    }
}

/// Whether the user dismissed POINT's hook card for TASK in its current review round (the failed reviews so far): the
/// hook does not run again in this round, a new one runs it again.
fn dismissed(data: &Map<String, Value>, task: &str, point: &str) -> bool {
    data_for(data, "hook-dismissed", task).is_some_and(|d| {
        d.get("point").and_then(Value::as_str) == Some(point)
            && d.get("round").and_then(Value::as_i64) == Some(count(data, "fails", task))
    })
}

/// The `git diff --stat` and the changed paths of RANGE in DIR; empty when git cannot tell.
async fn diff_of(dir: &Path, range: &str) -> (String, Vec<String>) {
    let stat = tick::git(dir, &["diff", "--stat", range])
        .await
        .unwrap_or_default();
    let names = tick::git(dir, &["diff", "--name-only", range])
        .await
        .unwrap_or_default();
    (stat, names.lines().map(str::to_owned).collect())
}

/// The `before-commit` hooks for a merge of TREE into the branch at JOB_TREE, the one path every commit the hub makes
/// into a user's branch goes through: `Some(message)` merges (the message a hook changed, else git's own); a deny or an
/// error is a `hook` card (of CARD_TASK, when the merge is a task's) and `None`.
pub async fn before_commit_hooks(
    front: &dyn Host,
    site: hook_points::JobSite<'_>,
    card_task: Option<&str>,
    tree: &TaskTree,
    job_tree: &Path,
) -> Result<Option<Option<String>>, Error> {
    let (diff_stat, paths) = diff_of(job_tree, &format!("HEAD...{}", tree.branch)).await;
    let info = hook_points::CommitInfo {
        branch: tree.branch.clone(),
        message: format!("Merge {}", tree.branch),
        diff_stat,
        paths,
    };
    let (job, tid) = (site.job, site.task);
    // a manager's merge has no task: its card names the manager and the branch, and the hub answers it itself
    let extra = card_task
        .is_none()
        .then(|| json!({"manager": job, "branch": tree.branch}));
    let Some(out) = hook_points::before_commit(front, site, &info).await else {
        return Ok(Some(None));
    };
    if let Some(why) = hook_points::hook_failure(&out, "commit") {
        raise_hook_card(front, job, card_task, "before-commit", &why, None, extra).await?;
        return Ok(None);
    }
    if let Some((name, reason)) = hook_points::refusal_of(&out) {
        let title = format!("the before-commit hook refused the merge of {tid}");
        let body = format!("{reason} \u{2014} by {name}");
        raise_hook_card(
            front,
            job,
            card_task,
            "before-commit",
            &title,
            Some(body),
            extra,
        )
        .await?;
        return Ok(None);
    }
    Ok(Some(hook_points::commit_message(&out)))
}

/// The `hook` card of TASK at POINT (`before-commit`, `at-review`): the hub's TITLE, the plugin's words in BODY.
pub async fn raise_hook_card(
    front: &dyn Host,
    job: &str,
    task: Option<&str>,
    point: &str,
    title: &str,
    body: Option<String>,
    extra: Option<Value>,
) -> Result<(), Error> {
    let mut data = json!({"point": point, "key": point});
    if let Some(Value::Object(m)) = extra {
        data.as_object_mut().unwrap().extend(m);
    }
    if let Some(b) = body {
        data["body"] = json!(b);
    }
    raise_card(front, &service(), job, task, "hook", title, data)
        .await
        .map(|_| ())
}

fn count(data: &Map<String, Value>, bucket: &str, task: &str) -> i64 {
    data_for(data, bucket, task)
        .and_then(Value::as_i64)
        .unwrap_or(0)
}

async fn set_count(
    front: &dyn Host,
    job: &str,
    bucket: &'static str,
    task: &str,
    n: Option<i64>,
) -> Result<(), Error> {
    let t = task.to_owned();
    update_data(front, &service(), job, move |d| {
        put_in(d, bucket, &t, n.map(|n| json!(n)));
    })
    .await
}

async fn add_event(
    front: &dyn Host,
    job: &str,
    task: &str,
    agent: Option<String>,
    kind: EventKind,
    summary: String,
    data: Option<Value>,
) {
    let (job, task) = (job.to_owned(), task.to_owned());
    let w = front
        .writer()
        .write(&service(), "job/event", move |tx| {
            event(
                tx,
                Event {
                    at: now(),
                    agent: agent.clone(),
                    job: Some(job.clone()),
                    task: Some(task.clone()),
                    kind,
                    summary: summary.clone(),
                    data: data.clone(),
                    turn: false,
                },
            )
            .map(|_| ())
        })
        .await;
    if let Err(e) = w {
        tracing::debug!("plan run event not written: {e:?}");
    }
}

/// A reviewer's answer: its last non-empty line, without the Markdown marks a model puts round it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Fail(String),
}

/// The verdict in TEXT (`VERDICT: pass`, `VERDICT: fail: what to change`), or none.
pub fn verdict(text: &str) -> Option<Verdict> {
    let line = text.lines().map(str::trim).rfind(|l| !l.is_empty())?;
    let line = line.trim_matches(|c: char| "*_`> \t".contains(c));
    let rest = line.strip_prefix("VERDICT:")?.trim_start();
    if rest.starts_with("pass") {
        Some(Verdict::Pass)
    } else {
        rest.strip_prefix("fail")
            .map(|r| Verdict::Fail(r.trim_start_matches(':').trim().to_owned()))
    }
}

/// The side a clash reviewer recommends in TEXT: its last `RECOMMEND:` line, `(side, why)` (`neither` has no side).
pub fn recommendation(text: &str) -> Option<(Option<String>, String)> {
    text.lines().rev().find_map(|l| {
        let rest = l.trim().strip_prefix("RECOMMEND:")?.trim_start();
        let (word, why) = rest
            .split_once(|c: char| c == ':' || c == ',' || c.is_whitespace())
            .unwrap_or((rest, ""));
        let why = why.trim_start_matches([':', ',', ' ']).trim().to_owned();
        match word {
            "A" | "B" => Some((Some(word.to_owned()), why)),
            "neither" => Some((None, why)),
            _ => None,
        }
    })
}

/// The git error as the runner's.
fn git_error(e: super::GitError) -> Error {
    internal(format!("{}: {}", e.what, e.stderr))
}

/// A task's trees at its merge: the task's TREE, its JOB_TREE, and the tip the gates JUDGED (none: the branch's).
#[derive(Clone, Copy)]
struct Trees<'a> {
    tree: &'a TaskTree,
    job_tree: &'a Path,
    judged: Option<&'a str>,
}

impl PlanHooks {
    async fn drive(&self, front: &Arc<dyn Host>, job: &str) -> Result<(), Error> {
        let Some(l) = load(front, job, false).await? else {
            return Ok(());
        };
        if l.job.status.as_deref() != Some("running") {
            return Ok(());
        }
        let data = data_of(&l.job);
        let sessions: Vec<Snapshot> = front
            .agents()
            .snapshots()
            .into_iter()
            .filter(|s| s.job.as_deref() == Some(job))
            .collect();
        for t in &l.tasks {
            let tid = t.row.id.as_str();
            if front.runs().busy_of(tid).is_some() || self.busy(tid) {
                continue;
            }
            let status = t.row.status.as_deref().unwrap_or("");
            if status != "needs-input" && data_for(&data, "waiting", tid).is_some() {
                let t2 = tid.to_owned();
                update_data(front, &service(), job, move |d| {
                    put_in(d, "waiting", &t2, None)
                })
                .await?;
            }
            match status {
                "claimed" | "running" => self.worker(front, job, t, &sessions, &data).await?,
                "in-review" => self.review(front, job, t, &sessions, &l, &data).await?,
                "needs-input" => self.recover(front, job, t, &sessions, &l, &data).await?,
                _ => {}
            }
        }
        self.clash_cards(front, job, &l).await
    }

    // ---- workers: fallback and the nudge ------------------------------------------------------------------

    async fn worker(
        &self,
        front: &Arc<dyn Host>,
        job: &str,
        t: &Task,
        sessions: &[Snapshot],
        data: &Map<String, Value>,
    ) -> Result<(), Error> {
        let Some(s) = t
            .row
            .agent
            .as_deref()
            .and_then(|a| sessions.iter().find(|s| s.id == a))
        else {
            return Ok(());
        };
        let n = s.entries_count.unwrap_or(0);
        if !is_idle(s) || self.st().seen.get(&s.id) == Some(&n) {
            return Ok(());
        }
        let tr = front.agents().get(&s.id)?;
        let Some(end) = fallback::ended(&tr) else {
            return Ok(());
        };
        // a budget pause is not a stall
        if end == Ended::Stopped && s.paused == Some(true) {
            return Ok(());
        }
        self.st().seen.insert(s.id.clone(), n);
        match end {
            Ended::Limit(why) => {
                let (f, job2, task, snap) = (front.clone(), job.to_owned(), t.clone(), s.clone());
                self.spawn(t.row.id.clone(), async move {
                    if let Err(e) = fallback::worker(&f, &job2, &task, &snap, Some(&tr), &why).await
                    {
                        tracing::warn!("plan run {job2}: fallback: {}", e.message);
                    }
                });
            }
            Ended::Stopped => self.nudge(front, job, t, s, data).await?,
        }
        Ok(())
    }

    /// The agent's turn ended with its task open: once a reminder, then a card.
    async fn nudge(
        &self,
        front: &Arc<dyn Host>,
        job: &str,
        t: &Task,
        s: &Snapshot,
        data: &Map<String, Value>,
    ) -> Result<(), Error> {
        let tid = t.row.id.as_str();
        if count(data, "nudged", tid) == 0 {
            set_count(front, job, "nudged", tid, Some(1)).await?;
            let text = crate::cleared::Out::fixed(
                "[drgnx] Your turn ended but task {} is not finished. Finish it and call work op=job_complete; if \
                 something blocks you, say what and call work op=job_update with needs-input.",
                &[crate::cleared::Id::record(tid)],
            );
            front.agents().prompt(&s.id, text, Origin::Hub)?;
        } else {
            raise_card(
                front,
                &service(),
                job,
                Some(tid),
                "stalled",
                "its agent's turns end without work op=job_complete",
                json!({}),
            )
            .await?;
        }
        Ok(())
    }

    // ---- needs-input: the request's agent is gone -----------------------------------------------------------

    async fn recover(
        &self,
        front: &Arc<dyn Host>,
        job: &str,
        t: &Task,
        sessions: &[Snapshot],
        l: &Loaded,
        data: &Map<String, Value>,
    ) -> Result<(), Error> {
        let tid = t.row.id.as_str();
        let alive = |sid: &str| sessions.iter().any(|s| s.id == sid && is_alive(s));
        match data_for(data, "waiting", tid) {
            Some(w) => {
                let sid = w.get("sid").and_then(Value::as_str).unwrap_or("");
                if alive(sid) {
                    return Ok(());
                }
                let back: &'static str = match w.get("back").and_then(Value::as_str) {
                    Some("in-review") => "in-review",
                    Some("claimed") => "claimed",
                    _ => "running",
                };
                let agent = (back == "in-review").then(|| t.row.agent.clone()).flatten();
                let t2 = tid.to_owned();
                update_data(front, &service(), job, move |d| {
                    put_in(d, "waiting", &t2, None)
                })
                .await?;
                set_status(front, tid, back, agent).await?;
                front.runs().wake();
            }
            None => {
                // the agent said it needs input (no card of ours): remember who waits, to free the task if it dies
                let carded = l.open_cards.iter().any(|c| c.task.as_deref() == Some(tid));
                if let Some(a) = t
                    .row
                    .agent
                    .as_deref()
                    .filter(|a| alive(a))
                    .filter(|_| !carded)
                {
                    let (t2, sid) = (tid.to_owned(), a.to_owned());
                    update_data(front, &service(), job, move |d| {
                        put_in(
                            d,
                            "waiting",
                            &t2,
                            Some(json!({"sid": sid, "back": "running"})),
                        );
                    })
                    .await?;
                }
            }
        }
        Ok(())
    }

    // ---- review ---------------------------------------------------------------------------------------------------

    async fn review(
        &self,
        front: &Arc<dyn Host>,
        job: &str,
        t: &Task,
        sessions: &[Snapshot],
        l: &Loaded,
        data: &Map<String, Value>,
    ) -> Result<(), Error> {
        let tid = t.row.id.as_str();
        let reviewer = self.st().reviewers.get(tid).cloned();
        if let Some(r) = reviewer {
            return self.reviewer_turn(front, job, t, &r, sessions, data).await;
        }
        if data_for(data, "passed", tid).is_some() {
            return self.merge_task(front, job, t, l);
        }
        // finished, but its agent's turn goes on (complete_task comes mid-turn): the review waits - not for ever
        let worker = t
            .row
            .agent
            .as_deref()
            .and_then(|a| sessions.iter().find(|s| s.id == a && is_alive(s)));
        if let Some(w) = worker {
            if !is_free(w) {
                return self.review_wait(front, job, tid).await;
            }
            // a run of the worker's on its way (its `exec/start`, queued or running) is a run the merge gates wait for
            // (`orch::gates`): ending the session now would drop the start it is waiting on, so the worker stays until
            // the job ends its sessions
            let on_its_way = match w.cwd.as_deref() {
                // no answer is busy: the worker stays
                Some(cwd) => front.jobs().busy_in(Path::new(cwd)).await.unwrap_or(true),
                None => false,
            };
            if !on_its_way {
                annall::done(front.agents().kill(&w.id).await, "review");
                front.runs().session_finished(front, &w.id);
            }
        }
        self.st().since.remove(tid);
        // a clash about the task holds its review (a card is open)
        if l.open_cards
            .iter()
            .any(|c| c.kind.as_deref() == Some("clash") && c.task.as_deref() == Some(tid))
        {
            return Ok(());
        }
        let (f, job2, tid2, me) = (front.clone(), job.to_owned(), tid.to_owned(), self.clone());
        self.spawn(tid.to_owned(), async move {
            if let Err(e) = me.begin_review(&f, &job2, &tid2).await {
                tracing::warn!("plan run {job2}: review of {tid2}: {}", e.message);
            }
        });
        Ok(())
    }

    /// The task's agent finished it but its turn has not ended: after [`REVIEW_TURN_LIMIT`] a card.
    async fn review_wait(&self, front: &Arc<dyn Host>, job: &str, tid: &str) -> Result<(), Error> {
        let since = *self.st().since.entry(tid.to_owned()).or_insert_with(now);
        if now() - since > REVIEW_TURN_LIMIT {
            self.st().since.remove(tid);
            raise_card(
                front,
                &service(),
                job,
                Some(tid),
                "stalled",
                &format!(
                    "its agent's turn has not ended {} minutes after it finished the task",
                    (REVIEW_TURN_LIMIT / 60.0).round()
                ),
                json!({"review": true}),
            )
            .await?;
        }
        Ok(())
    }

    /// The tree of task T, made when it is not (it is, for a task that began): off the tick.
    async fn tree_of(
        &self,
        front: &dyn Host,
        repo: &Path,
        job: &str,
        t: &Task,
        data: &Map<String, Value>,
    ) -> Result<TaskTree, Error> {
        let base = data_for(data, "bases", &t.row.id)
            .and_then(Value::as_str)
            .ok_or_else(|| internal(format!("no base recorded for {}", t.row.id)))?;
        front
            .runs()
            .git()
            .task_worktree(repo, job, &t.row.n.to_string(), base)
            .await
            .map_err(git_error)
    }

    /// Start the reviewer of task TID of job JOB: the task's changes are looked at in the trusted repository (none:
    /// a card), the clash rules may hold the review, then an agent of the `review` route reads the work.
    async fn begin_review(&self, front: &Arc<dyn Host>, job: &str, tid: &str) -> Result<(), Error> {
        // a new round of review: what the gates said of the round before is over
        self.st().waits.remove(tid);
        let Some(l) = load(front, job, true).await? else {
            return Ok(());
        };
        let Some(t) = l.tasks.iter().find(|t| t.row.id == tid) else {
            return Ok(());
        };
        if l.job.status.as_deref() != Some("running")
            || t.row.status.as_deref() != Some("in-review")
        {
            return Ok(());
        }
        let data = data_of(&l.job);
        let repo = PathBuf::from(l.job.repo.clone().unwrap_or_default());
        let tree = self.tree_of(front, &repo, job, t, &data).await?;
        let git = front.runs().git();
        git.ready_tree(&tree).await.map_err(git_error)?;
        let files = git.diffs(&repo, &tree).await.map_err(git_error)?;
        if files.is_empty() {
            raise_card(
                front,
                &service(),
                job,
                Some(tid),
                "review",
                "finished with no commits: nothing to review",
                json!({}),
            )
            .await?;
            return Ok(());
        }
        // the clash rules: a new against-decision clash holds the review
        let sessions: Vec<Snapshot> = front
            .agents()
            .snapshots()
            .into_iter()
            .filter(|s| s.job.as_deref() == Some(job))
            .collect();
        let mut index = clash::DiffIndex::new();
        index.insert(tid.to_owned(), files);
        let run = tick::run_state(&l, &data, &sessions, &BTreeMap::new(), &[], &index);
        let gate = clash::before_review(&run, &tick::decisions_of(&l), &index, tid);
        for c in &gate.clashes {
            tick::card_clash(front, job, c).await?;
        }
        if !gate.clashes.is_empty() {
            self.carded(front, job, gate.clashes.clone()).await;
        }
        if gate.wait {
            return Ok(());
        }
        let Some(notes) = self.review_hooks(front, job, t, &tree, &data).await? else {
            return Ok(());
        };
        self.start_review_agent(front, job, t, &tree, None, &notes)
            .await
    }

    /// The `at-review` hooks, before the reviewer starts: their notes (`Some`) go into its brief. A deny fails the
    /// review as the reviewer's fail would (`REVIEW_TRIES` counts it); a hook that errored is a `hook` card for the
    /// user, the task is not bounced. `None`: the review did not start.
    async fn review_hooks(
        &self,
        front: &Arc<dyn Host>,
        job: &str,
        t: &Task,
        tree: &TaskTree,
        data: &Map<String, Value>,
    ) -> Result<Option<Vec<String>>, Error> {
        let tid = t.row.id.as_str();
        if dismissed(data, tid, "at-review") {
            return Ok(Some(Vec::new()));
        }
        let (diff_stat, _) = diff_of(&tree.path, &format!("job/{job}...HEAD")).await;
        let info = hook_points::ReviewInfo {
            summary: t.row.title.clone().unwrap_or_default(),
            report: String::new(),
            diff_stat,
        };
        let site = hook_points::JobSite {
            job,
            task: tid,
            project: data.get("project").and_then(Value::as_str),
        };
        let Some(out) = hook_points::at_review(front, site, &info).await else {
            return Ok(Some(Vec::new()));
        };
        if let Some(why) = hook_points::hook_failure(&out, "review") {
            raise_hook_card(front, job, Some(tid), "at-review", &why, None, None).await?;
            return Ok(None);
        }
        if let Some((name, reason)) = hook_points::refusal_of(&out) {
            let fail = Verdict::Fail(format!("the at-review hook {name} refused: {reason}"));
            self.reviewed(front, job, t, Some(fail), None, data).await?;
            return Ok(None);
        }
        Ok(Some(out.annotations))
    }

    /// The `before-commit` hooks, after the gate cleared: `Some(message)` merges (the message a hook changed, else
    /// git's own); a deny or an error is a `hook` card and `None`.
    async fn commit_hooks(
        &self,
        front: &Arc<dyn Host>,
        job: &str,
        t: &Task,
        tree: &TaskTree,
        job_tree: &Path,
        data: &Map<String, Value>,
    ) -> Result<Option<Option<String>>, Error> {
        let tid = t.row.id.as_str();
        if dismissed(data, tid, "before-commit") {
            return Ok(Some(None));
        }
        let project = data.get("project").and_then(Value::as_str);
        let site = hook_points::JobSite {
            job,
            task: tid,
            project,
        };
        before_commit_hooks(front, site, Some(tid), tree, job_tree).await
    }

    /// A reviewer agent for TASK, in the task's tree, on PROFILE (the first of the `review` route by default).
    async fn start_review_agent(
        &self,
        front: &Arc<dyn Host>,
        job: &str,
        t: &Task,
        tree: &TaskTree,
        profile: Option<String>,
        notes: &[String],
    ) -> Result<(), Error> {
        let tid = t.row.id.as_str();
        // judged first: the task's title is in the reviewer's prompt
        let mut steps = Steps::of(front.as_ref());
        loop {
            match crate::brief::task_asked(front.as_ref(), tid).await {
                Asked::Yes(()) => break,
                Asked::No(why) => {
                    raise_card(
                        front,
                        &service(),
                        job,
                        Some(tid),
                        "review",
                        &why,
                        json!({"review": true}),
                    )
                    .await?;
                    return Ok(());
                }
                Asked::NotNow(why) => {
                    steps.next(tid, &why).await;
                    if !waits::still_at(front.as_ref(), job, tid, "in-review").await {
                        return Ok(());
                    }
                }
            }
        }
        let profile = profile
            .or_else(|| route(front, "review").into_iter().next())
            .unwrap_or_else(|| "claude".into());
        let started = front
            .agents()
            .start(
                StartParams {
                    profile: Bounded(profile.clone()),
                    cwd: AbsPath::new(tree.path.to_string_lossy().into_owned()).ok(),
                    task: TaskRef::new(tid).ok(),
                    job: Id::new(job).ok(),
                    role: Some(Role::Worker),
                    about: None,
                    document: None,
                    env: None,
                    style: None,
                    request: None,
                    message: None,
                },
                &user(),
            )
            .await;
        let sid = match started {
            Ok(s) => s.id,
            Err(e) => {
                raise_card(
                    front,
                    &service(),
                    job,
                    Some(tid),
                    "review",
                    &format!("no reviewer on {profile}: {}", e.message),
                    json!({"profile": profile}),
                )
                .await?;
                return Ok(());
            }
        };
        self.st()
            .reviewers
            .insert(tid.to_owned(), Reviewer { sid: sid.clone() });
        mark_review(front, &sid).await;
        let mut prompt = format!(
            "[drgnx review {tid}] {}\n\nReview the changes: git diff job/{job}...HEAD.  Answer with a last line \
             VERDICT: pass, or VERDICT: fail: what to change.",
            t.row.title.as_deref().unwrap_or("")
        );
        if !notes.is_empty() {
            prompt.push_str("\n\nNotes from the project's review hooks:");
            for n in notes {
                prompt.push_str(&format!("\n- {n}"));
            }
        }
        let facts = crate::cleared::Facts {
            records: vec![crate::brief::record_of_task(tid)],
            ..Default::default()
        };
        let why = loop {
            let asked = crate::cleared::asked(front.as_ref(), facts.clone(), prompt.clone()).await;
            match asked {
                Asked::Yes(out) => {
                    front.agents().prompt(&sid, out, Origin::Hub)?;
                    changed(front, job).await;
                    return Ok(());
                }
                Asked::No(why) => break Some(why),
                Asked::NotNow(why) => {
                    steps.next(tid, &why).await;
                    let still = waits::still_at(front.as_ref(), job, tid, "in-review").await;
                    if !still || !waits::lives(front.as_ref(), &sid) {
                        break None;
                    }
                }
            }
        };
        // held between the judgement and the prompt, or nothing to review any more: no reviewer waits for words that do
        // not come
        self.st().reviewers.remove(tid);
        annall::done(front.agents().kill(&sid).await, "review");
        if let Some(why) = why {
            raise_card(
                front,
                &service(),
                job,
                Some(tid),
                "review",
                &format!("no reviewer: {why}"),
                json!({"review": true}),
            )
            .await?;
            return Ok(());
        }
        changed(front, job).await;
        Ok(())
    }

    /// The reviewer of T: its turn is over (a verdict), at its provider's limit (the next profile), or it is gone.
    async fn reviewer_turn(
        &self,
        front: &Arc<dyn Host>,
        job: &str,
        t: &Task,
        r: &Reviewer,
        sessions: &[Snapshot],
        data: &Map<String, Value>,
    ) -> Result<(), Error> {
        let tid = t.row.id.as_str();
        let Some(s) = sessions
            .iter()
            .find(|s| s.id == r.sid)
            .filter(|s| is_alive(s))
        else {
            // lost (the job was stopped, the hub restarted): once more, then the user
            self.st().reviewers.remove(tid);
            let n = count(data, "review-restarts", tid) + 1;
            set_count(front, job, "review-restarts", tid, Some(n)).await?;
            if n >= REVIEW_TRIES {
                raise_card(
                    front,
                    &service(),
                    job,
                    Some(tid),
                    "review",
                    "the reviewer was lost",
                    json!({}),
                )
                .await?;
            }
            return Ok(());
        };
        let n = s.entries_count.unwrap_or(0);
        if !is_idle(s) || self.st().seen.get(&s.id) == Some(&n) {
            return Ok(());
        }
        let tr = front.agents().get(&s.id)?;
        let Some(end) = fallback::ended(&tr) else {
            return Ok(());
        };
        if end == Ended::Stopped && s.paused == Some(true) {
            return Ok(());
        }
        self.st().seen.insert(s.id.clone(), n);
        annall::done(front.agents().kill(&s.id).await, "review");
        self.st().reviewers.remove(tid);
        match end {
            Ended::Limit(why) => {
                // starts again on the next profile of the review route, else the user
                let from = s.profile.clone().unwrap_or_default();
                let routes = route(front, "review");
                let to = routes
                    .iter()
                    .position(|p| *p == from)
                    .and_then(|i| routes.get(i + 1))
                    .cloned();
                match to {
                    Some(to) => {
                        let (f, job2, task, me) =
                            (front.clone(), job.to_owned(), t.clone(), self.clone());
                        self.spawn(tid.to_owned(), async move {
                            let r = async {
                                let l = load(&f, &job2, false).await?;
                                let l = l.ok_or_else(|| internal("the job is gone"))?;
                                let repo = PathBuf::from(l.job.repo.clone().unwrap_or_default());
                                let tree = me
                                    .tree_of(&f, &repo, &job2, &task, &data_of(&l.job))
                                    .await?;
                                me.start_review_agent(&f, &job2, &task, &tree, Some(to), &[])
                                    .await
                            };
                            if let Err(e) = r.await {
                                tracing::warn!("plan run {job2}: review fallback: {}", e.message);
                            }
                        });
                    }
                    None => {
                        raise_card(
                            front,
                            &service(),
                            job,
                            Some(tid),
                            "review",
                            &format!(
                                "the reviewer ({from}) failed ({why}); no other review profile on the route"
                            ),
                            json!({}),
                        )
                        .await?;
                    }
                }
            }
            Ended::Stopped => {
                let v = verdict(&fallback::last_said(&tr));
                self.reviewed(front, job, t, v, Some(&s.id), data).await?;
            }
        }
        Ok(())
    }

    /// Task T was reviewed by session REVIEWER: a pass is accepted and merges; a fail goes back to a worker with the
    /// reasons (the user after [`REVIEW_TRIES`]); no verdict is the user's.
    async fn reviewed(
        &self,
        front: &Arc<dyn Host>,
        job: &str,
        t: &Task,
        v: Option<Verdict>,
        reviewer: Option<&str>,
        data: &Map<String, Value>,
    ) -> Result<(), Error> {
        let tid = t.row.id.as_str();
        let (summary_text, kind_data) = match &v {
            Some(Verdict::Pass) => ("pass".to_owned(), Some(json!({"verdict": "pass"}))),
            Some(Verdict::Fail(r)) => (format!("fail: {r}"), Some(json!({"verdict": "fail"}))),
            None => ("the reviewer gave no verdict".to_owned(), None),
        };
        add_event(
            front,
            job,
            tid,
            reviewer.map(str::to_owned),
            EventKind::Review,
            summary_text,
            kind_data,
        )
        .await;
        match v {
            Some(Verdict::Pass) => {
                let t2 = tid.to_owned();
                update_data(front, &service(), job, move |d| {
                    put_in(d, "passed", &t2, Some(json!(true)));
                })
                .await?;
            }
            Some(Verdict::Fail(reasons)) => {
                let fails = count(data, "fails", tid) + 1;
                let (t2, r2) = (tid.to_owned(), reasons.clone());
                update_data(front, &service(), job, move |d| {
                    put_in(d, "fails", &t2, Some(json!(fails)));
                    put_in(d, "notes", &t2, Some(json!(r2)));
                })
                .await?;
                if fails >= REVIEW_TRIES {
                    raise_card(
                        front,
                        &service(),
                        job,
                        Some(tid),
                        "review",
                        &format!("failed review {fails} times: {reasons}"),
                        json!({}),
                    )
                    .await?;
                } else {
                    set_status(front, tid, "ready", None).await?;
                }
            }
            None => {
                raise_card(
                    front,
                    &service(),
                    job,
                    Some(tid),
                    "review",
                    "the reviewer gave no verdict",
                    json!({}),
                )
                .await?;
            }
        }
        front.runs().wake();
        changed(front, job).await;
        Ok(())
    }

    // ---- the merge flow -----------------------------------------------------------------------------------------

    /// Merge T (passed review) into the job's branch: one merge at a time in a job; git in a task of its own.
    fn merge_task(
        &self,
        front: &Arc<dyn Host>,
        job: &str,
        t: &Task,
        l: &Loaded,
    ) -> Result<(), Error> {
        let runs = &front.runs();
        if l.tasks
            .iter()
            .any(|o| runs.busy_of(&o.row.id) == Some("merging"))
            || runs.busy_of(&t.row.id).is_some()
        {
            return Ok(());
        }
        let (f, job2, tid, me) = (
            front.clone(),
            job.to_owned(),
            t.row.id.clone(),
            self.clone(),
        );
        // marked before the merge's own task starts: a `job/stop` from here on waits for it, and the merge reads the
        // job's status after the mark (`merge` loads it first); the mark goes however the task ends
        // (`checking` while the gates look, `merging` from the merge itself: one merge at a time in a job)
        let mark = super::BusyMark::set(front, &tid, "checking");
        self.spawn(t.row.id.clone(), async move {
            let _mark = mark;
            if let Err(e) = me.merge(&f, &job2, &tid).await {
                tracing::warn!("plan run {job2}: merge of {tid}: {}", e.message);
            }
            drop(_mark);
            changed(&f, &job2).await;
        });
        Ok(())
    }

    /// The gate, then the merge: accepted files at their current diffs (the reviewer's pass, unless the job's gate is
    /// `review+accept`: then the user's marks), `Gate::Ask` waits for its card and, answered yes, clears the branch,
    /// then `merge --no-ff` of exactly the tip checked.  Done, a conflict card, or a failure card.
    async fn merge(&self, front: &Arc<dyn Host>, job: &str, tid: &str) -> Result<(), Error> {
        let Some(l) = load(front, job, false).await? else {
            return Ok(());
        };
        let Some(t) = l.tasks.iter().find(|t| t.row.id == tid) else {
            return Ok(());
        };
        if l.job.status.as_deref() != Some("running")
            || t.row.status.as_deref() != Some("in-review")
        {
            return Ok(());
        }
        let data = data_of(&l.job);
        let repo = PathBuf::from(l.job.repo.clone().unwrap_or_default());
        let git = front.runs().git();
        let tree = self.tree_of(front, &repo, job, t, &data).await?;
        let job_tree = job_tree(&*git, &repo, job, &tree).await?;
        if tick::git(
            &job_tree,
            &["merge-base", "--is-ancestor", &tree.branch, "HEAD"],
        )
        .await
        .is_ok()
        {
            return self.merged(front, job, t).await;
        }
        git.ready_tree(&tree).await.map_err(git_error)?;
        // the card a CI or build change waits on: answered yes, the branch is cleared
        let waiting = self.st().gates.get(tid).copied();
        let answer = match waiting {
            Some(card) => {
                let (m, at) = (front.matrix().clone(), now());
                match front
                    .writer()
                    .db
                    .read(move |c| Ok(m.recheck(c, card, at)))
                    .await
                    .map_err(fail)?
                {
                    Gate::Allow => {
                        self.st().gates.remove(tid);
                        git.clear_gate(&tree.branch);
                        Gate::Allow
                    }
                    Gate::Never(why) => {
                        self.st().gates.remove(tid);
                        Gate::Never(why)
                    }
                    ask @ Gate::Ask(_) => ask,
                }
            }
            None => {
                if data.get("gate").and_then(Value::as_str) != Some("review+accept") {
                    self.accept_all(front, &repo, &tree, t).await?;
                }
                git.merge_gate(&repo, &tree).await.map_err(git_error)?
            }
        };
        match answer {
            Gate::Ask(card) => {
                self.st().gates.insert(tid.to_owned(), card);
                Ok(())
            }
            // the user accepts file by file: not all accepted yet is waiting, not a failure
            Gate::Never(why) if why.contains("files accepted") => Ok(()),
            Gate::Never(why) => raise_card(
                front,
                &service(),
                job,
                Some(tid),
                "review",
                &format!("the merge was refused: {why}"),
                json!({}),
            )
            .await
            .map(|_| ()),
            Gate::Allow => {
                // the gates on the hub's own records (docs/develop/orchestration.md): trailers, red first, the
                // author check; a run they wait for ends as the task's evidence and the next tick looks again
                use vordr::redfirst::Decision;
                // the gates judge the tip the merge gate checked, and only that tip merges
                let judged = git.checked_tip(&tree.branch);
                match crate::orch::gates::before_merge(
                    front,
                    job,
                    tid,
                    t.row.n,
                    &tree,
                    judged.as_deref(),
                    &data,
                )
                .await
                .map_err(|e| {
                    tracing::warn!(job, task = tid, "the gates could not judge the merge: {e}");
                    internal(e)
                })? {
                    Decision::Pass(why) => {
                        self.st().waits.remove(tid);
                        tracing::info!(job, task = tid, "the gates pass the merge: {why}");
                    }
                    // a wait or a hold is logged when it begins or its reason changes, never once per tick
                    Decision::Wait(why) => {
                        self.said(job, tid, format!("the gates wait: {why}"));
                        return Ok(());
                    }
                    Decision::Hold(why) => {
                        self.said(job, tid, format!("the gates hold the merge: {why}"));
                        // the tip's tree key: a waiver given on this card holds for this tip only
                        let tip = tick::git(
                            &tree.path,
                            &["rev-parse", &format!("{}^{{tree}}", tree.branch)],
                        )
                        .await
                        .map(|s| s.trim().to_owned())
                        .ok();
                        return raise_card(
                            front,
                            &service(),
                            job,
                            Some(tid),
                            "gate",
                            &format!("the gates hold the merge: {why}"),
                            json!({"key": "gates", "tip": tip}),
                        )
                        .await
                        .map(|_| ());
                    }
                }
                // the merge queue: batches of the pack's size, members one at a time in readiness order
                use crate::orch::queue::Turn;
                match self
                    .queue_turn(
                        front,
                        job,
                        tid,
                        &l,
                        &data,
                        Trees {
                            tree: &tree,
                            job_tree: &job_tree,
                            judged: judged.as_deref(),
                        },
                    )
                    .await?
                {
                    Turn::Merge => {}
                    Turn::Wait(_) => return Ok(()),
                    Turn::Back(note) => return retry(front, job, tid, Some(note)).await,
                }
                let Some(message) = self
                    .commit_hooks(front, job, t, &tree, &job_tree, &data)
                    .await?
                else {
                    return Ok(());
                };
                front.runs().set_busy(tid, Some("merging"));
                changed(front, job).await;
                let at = job_tree.clone();
                let old = crate::clock::blocking(move |b| eykt::snapshot::head_of(b, &at))
                    .await
                    .map_err(|e| internal(e.to_string()))?;
                match git
                    .merge_into(&job_tree, &tree, message.as_deref(), judged.as_deref())
                    .await
                {
                    Ok(super::git::MergeOutcome::Merged) => {
                        if let Some(d) = front.dirs().get() {
                            front
                                .history()
                                .merge_record(&d.hub, &job_tree, &tree.path, old)
                                .await;
                        }
                        self.merged(front, job, t).await
                    }
                    Ok(super::git::MergeOutcome::Conflict(files)) => {
                        let names: Vec<_> = files.iter().map(|f| f.display().to_string()).collect();
                        raise_card(
                            front,
                            &service(),
                            job,
                            Some(tid),
                            "merge-conflict",
                            &format!("merging into job/{job} conflicts in: {}", names.join(", ")),
                            json!({}),
                        )
                        .await
                        .map(|_| ())
                    }
                    Err(e) => {
                        // no conflict (a lock another git held, a hook): once more, then the user
                        let tries = count(&data, "merge-tries", tid) + 1;
                        if tries < 2 {
                            set_count(front, job, "merge-tries", tid, Some(tries)).await
                        } else {
                            set_count(front, job, "merge-tries", tid, None).await?;
                            raise_card(
                                front,
                                &service(),
                                job,
                                Some(tid),
                                "merge-failed",
                                &format!("merge failed: {}", e.stderr),
                                json!({}),
                            )
                            .await
                            .map(|_| ())
                        }
                    }
                }
            }
        }
    }

    /// Task TID's turn in its job's merge queue, once its gates passed (`orch::queue`).  A job with no rule pack
    /// merges as before: one task at a time, as each passes.
    async fn queue_turn(
        &self,
        front: &Arc<dyn Host>,
        job: &str,
        tid: &str,
        l: &Loaded,
        data: &Map<String, Value>,
        at: Trees<'_>,
    ) -> Result<crate::orch::queue::Turn, Error> {
        let Trees {
            tree,
            job_tree,
            judged,
        } = at;
        use crate::orch::queue::{Entry, Turn, turn};
        let j = job.to_owned();
        let pack = front
            .writer()
            .db
            .read(move |c| norn::read::evidence::pack_of_job(c, &j))
            .await
            .map_err(fail)?;
        let Some(pack) = pack else {
            return Ok(Turn::Merge);
        };
        let live: Vec<String> = l
            .tasks
            .iter()
            .filter(|x| {
                x.row.status.as_deref() == Some("in-review")
                    && data_for(data, "passed", &x.row.id).is_some()
            })
            .map(|x| x.row.id.clone())
            .collect();
        let tip = match judged {
            Some(t) => t.to_owned(),
            None => tick::git(&tree.path, &["rev-parse", &tree.branch])
                .await
                .map_err(git_error)?
                .trim()
                .to_owned(),
        };
        let (f, dir, j, t) = (
            front.clone(),
            job_tree.to_path_buf(),
            job.to_owned(),
            tid.to_owned(),
        );
        let shared = pack.on("merge-notes").then(|| pack.shared_paths.clone());
        let size = pack.batch();
        let turn = crate::clock::blocking(move |b| {
            turn(
                b,
                f.queue(),
                &dir,
                Entry {
                    job: &j,
                    task: &t,
                    tip: &tip,
                    at: now(),
                    live: &live,
                    size,
                    shared: shared.as_deref(),
                },
            )
        })
        .await
        .map_err(|e| internal(e.to_string()))?
        .map_err(internal)?;
        if turn != Turn::Merge {
            return Ok(turn);
        }
        // the batch's affected groups at its combined tree, before its first member merges
        use crate::orch::groups::{Gate, gate};
        let batch = front.queue().batch(job);
        match gate(front, job, job_tree, &pack, &batch)
            .await
            .map_err(internal)?
        {
            Gate::Pass => Ok(Turn::Merge),
            Gate::Wait(why) => Ok(Turn::Wait(why)),
            // a red batch's reruns named these tips: back to their agents, the rest form the next batch
            Gate::Back(back) => {
                let names: Vec<String> = back.iter().map(|(t, _)| t.clone()).collect();
                for (t, note) in back {
                    front.queue().forget(job, &t);
                    retry(front, job, &t, Some(note)).await?;
                }
                Ok(Turn::Wait(format!(
                    "back to their agents: {}",
                    names.join(", ")
                )))
            }
            Gate::Hold(why, tree) => {
                raise_card(
                    front,
                    &service(),
                    job,
                    Some(tid),
                    "gate",
                    &format!("the gates hold the merge: {why}"),
                    json!({"key": "groups", "tip": tree}),
                )
                .await?;
                Ok(Turn::Wait(why))
            }
        }
    }

    /// The reviewer's pass accepts every file of T at the diff it has now (the gate checks the marks against it).
    async fn accept_all(
        &self,
        front: &Arc<dyn Host>,
        repo: &Path,
        tree: &TaskTree,
        t: &Task,
    ) -> Result<(), Error> {
        let Some(agent) = t.row.agent.clone() else {
            return Err(internal(format!(
                "task {} has no agent to accept for",
                t.row.id
            )));
        };
        let files = front
            .runs()
            .git()
            .diffs(repo, tree)
            .await
            .map_err(git_error)?;
        front
            .writer()
            .write(&service(), "job/review-mark", move |tx| {
                for (path, f) in &files {
                    review_mark(tx, &agent, path, "accepted", &f.hash, now(), None)?;
                }
                Ok(())
            })
            .await
            .map_err(fail)
    }

    /// T's branch is in the job's: done, and its dependents may start.
    async fn merged(&self, front: &Arc<dyn Host>, job: &str, t: &Task) -> Result<(), Error> {
        let tid = t.row.id.as_str();
        front.queue().forget(job, tid);
        set_status(front, tid, "done", t.row.agent.clone()).await?;
        let t2 = tid.to_owned();
        update_data(front, &service(), job, move |d| {
            put_in(d, "passed", &t2, None);
            put_in(d, "merge-tries", &t2, None);
        })
        .await?;
        if let Some(a) = &t.row.agent {
            front.runs().session_finished(front, a);
        }
        self.st().gates.remove(tid);
        add_event(
            front,
            job,
            tid,
            t.row.agent.clone(),
            EventKind::Status,
            format!("{tid} merged into job/{job}"),
            Some(json!({"status": "merged", "into": format!("job/{job}")})),
        )
        .await;
        front.runs().wake();
        Ok(())
    }

    // ---- clash reviewers ----------------------------------------------------------------------------------------

    /// Every open clash card of JOB without a recommendation has a reviewer (started at most twice); an answer is read
    /// onto its card.
    async fn clash_cards(&self, front: &Arc<dyn Host>, job: &str, l: &Loaded) -> Result<(), Error> {
        for c in l
            .open_cards
            .iter()
            .filter(|c| c.kind.as_deref() == Some("clash"))
        {
            if self.busy(&format!("clash:{}", c.id)) {
                continue;
            }
            let d = c.data.clone().unwrap_or(Value::Null);
            let alive = d.get("reviewer").and_then(Value::as_str).and_then(|sid| {
                front
                    .agents()
                    .snapshots()
                    .into_iter()
                    .find(|s| s.id == sid && is_alive(s))
            });
            match alive {
                Some(s) => {
                    let n = s.entries_count.unwrap_or(0);
                    let seen = d.get("seen").and_then(Value::as_u64).unwrap_or(0);
                    if !is_free(&s) || n == seen {
                        continue;
                    }
                    let tr = front.agents().get(&s.id)?;
                    if fallback::ended(&tr) != Some(Ended::Stopped) {
                        continue;
                    }
                    let rec = recommendation(&said(&tr));
                    patch_card(front, c.id, move |m| {
                        m.insert("seen".into(), json!(n));
                        match &rec {
                            Some((side, why)) => {
                                m.insert(
                                    "recommendation".into(),
                                    json!({"side": side, "why": why}),
                                );
                                m.remove("no_recommendation");
                            }
                            None if m.contains_key("recommendation") => {}
                            None => {
                                m.insert("no_recommendation".into(), json!(true));
                            }
                        }
                    })
                    .await?;
                    changed(front, job).await;
                }
                None if d.get("recommendation").is_none_or(Value::is_null) => {
                    if d.get("starts").and_then(Value::as_i64).unwrap_or(0) < CLASH_STARTS {
                        self.start_clash(front, job, c.id);
                    } else if d.get("reviewer_gone").is_none() {
                        patch_card(front, c.id, |m| {
                            m.insert("reviewer_gone".into(), json!(true));
                        })
                        .await?;
                        changed(front, job).await;
                    }
                }
                None => {}
            }
        }
        Ok(())
    }

    /// A reviewer for clash card CARD, off the tick.
    fn start_clash(&self, front: &Arc<dyn Host>, job: &str, card: i64) {
        let key = format!("clash:{card}");
        if self.busy(&key) {
            return;
        }
        let (f, job2) = (front.clone(), job.to_owned());
        self.spawn(key, async move {
            if let Err(e) = start_clash_reviewer(&f, &job2, card, None).await {
                tracing::warn!("plan run {job2}: clash reviewer: {}", e.message);
            }
        });
    }
}

/// The job's own tree, where its branch is checked out (made beside the task trees when absent).  One at a time: two
/// merges making it at once had the losing `worktree add` remove the winner's folder on its way out, leaving the tree
/// registered but missing, which every later add refused.  A tree registered but missing is pruned and made again.
async fn job_tree(
    git: &dyn super::RunGit,
    repo: &Path,
    job: &str,
    tree: &TaskTree,
) -> Result<PathBuf, Error> {
    let path = tree.path.with_file_name("_job");
    git.branch_tree(repo, &format!("job/{job}"), &path)
        .await
        .map_err(git_error)?;
    Ok(path)
}

/// BRANCH of REPO checked out at PATH, made when absent, a tree registered but missing pruned and made again (see
/// [`job_tree`]).  The caller holds the git's lock ([`super::RunGit::branch_tree`]).
pub async fn make_branch_tree(
    repo: &Path,
    branch: &str,
    path: &Path,
) -> Result<(), super::GitError> {
    if eitri::fs::present_async(&path).await {
        return Ok(());
    }
    let p = path.to_string_lossy().into_owned();
    let add = ["worktree", "add", "-q", p.as_str(), branch];
    match tick::git(repo, &add).await {
        Err(e) if e.stderr.contains("missing but already registered") => {
            tick::git(repo, &["worktree", "prune"]).await?;
            tick::git(repo, &add).await.map(|_| ())
        }
        r => r.map(|_| ()),
    }
}

/// Merge DATA into card ID's data.
async fn patch_card(
    front: &dyn Host,
    id: i64,
    f: impl Fn(&mut Map<String, Value>) + std::marker::Send + Sync + 'static,
) -> Result<(), Error> {
    front
        .writer()
        .write(&service(), "job/card", move |tx| {
            let Some(card) = norn::read::cards::card(tx.sql(), id)? else {
                return Ok(());
            };
            let mut data = match card.data {
                Some(Value::Object(m)) => m,
                _ => Map::new(),
            };
            f(&mut data);
            card_set(
                tx,
                id,
                CardSet {
                    title: None,
                    data: Some(Value::Object(data)),
                },
                now(),
            )
        })
        .await
        .map_err(fail)
}

/// A reviewer for clash card CARD of JOB, in the job's tree: role `review-long` for a long clash when the settings
/// route it, else `review`.  ASKS: what the user wants to discuss.
async fn start_clash_reviewer(
    front: &dyn Host,
    job: &str,
    card: i64,
    asks: Option<&str>,
) -> Result<(), Error> {
    let Some(l) = load(front, job, false).await? else {
        return Ok(());
    };
    let Some(c) = front
        .writer()
        .db
        .read(move |c| norn::read::cards::card(c, card))
        .await
        .map_err(fail)?
    else {
        return Ok(());
    };
    let data = data_of(&l.job);
    let repo = PathBuf::from(l.job.repo.clone().unwrap_or_default());
    // a question that was held waits on the card for the reviewer that can be given it
    let kept_asks = c.data.as_ref().and_then(|d| d.get("asks")?.as_str());
    let asks = asks
        .map(str::to_owned)
        .or_else(|| kept_asks.map(str::to_owned));
    let asks = asks.as_deref();
    // judged first: the card's title, files and sides are the reviewer's prompt
    let files = card_files(&c);
    let task_held = match c.task.as_deref() {
        Some(t) => crate::brief::task_held(front, t).await.is_some(),
        None => false,
    };
    if task_held || crate::brief::held_files(front, l.job.repo.clone(), files).await {
        return held_clash(front, &c, DENIED_CLASH, asks).await;
    }
    let git = front.runs().git();
    // the job's tree sits beside the task trees: any started task shows where
    let Some(t) = l
        .tasks
        .iter()
        .find(|t| data_for(&data, "bases", &t.row.id).is_some())
    else {
        return Ok(());
    };
    let base = data_for(&data, "bases", &t.row.id)
        .and_then(Value::as_str)
        .unwrap_or_default();
    let tree = git
        .task_worktree(&repo, job, &t.row.n.to_string(), base)
        .await
        .map_err(git_error)?;
    let cwd = job_tree(&*git, &repo, job, &tree).await?;
    let d = c.data.clone().unwrap_or(Value::Null);
    let long = d.get("size").and_then(Value::as_str) == Some("long");
    let has_long = front
        .settings()
        .current()
        .loaded
        .values
        .agents_routes
        .iter()
        .any(|r| r.role == "review-long");
    let role = if long && has_long {
        "review-long"
    } else {
        "review"
    };
    let profile = route(front, role)
        .into_iter()
        .next()
        .unwrap_or_else(|| "claude".into());
    // the prompt is judged before a session starts: a reviewer that is given nothing would wait for ever. The card's
    // files lie under the job's checkout and under the reviewer's tree
    let Some(mut roots) = crate::cleared::roots(front, &cwd).await else {
        let why = "git does not say where its files are";
        return held_clash(front, &c, why, asks).await;
    };
    roots.extend(l.job.repo.clone());
    let facts = crate::cleared::Facts {
        records: c
            .task
            .iter()
            .map(|t| crate::brief::record_of_task(t))
            .collect(),
        files: card_files(&c),
        roots,
    };
    let Some(out) = crate::cleared::judged(front, facts, clash_prompt(&c, asks)).await else {
        return held_clash(front, &c, DENIED_CLASH, asks).await;
    };
    let starts = d.get("starts").and_then(Value::as_i64).unwrap_or(0) + 1;
    let started = front
        .agents()
        .start(
            StartParams {
                profile: Bounded(profile.clone()),
                cwd: AbsPath::new(cwd.to_string_lossy().into_owned()).ok(),
                task: None,
                job: Id::new(job).ok(),
                role: Some(Role::Worker),
                about: None,
                document: None,
                env: None,
                style: None,
                request: None,
                message: None,
            },
            &user(),
        )
        .await;
    let sid = match started {
        Ok(s) => s.id,
        Err(e) => {
            patch_card(front, card, move |m| {
                m.insert("starts".into(), json!(starts));
            })
            .await?;
            return Err(internal(format!(
                "no clash reviewer on {profile}: {}",
                e.message
            )));
        }
    };
    let sid2 = sid.clone();
    patch_card(front, card, move |m| {
        m.insert("starts".into(), json!(starts));
        m.insert("reviewer".into(), json!(sid2));
        m.remove("reviewer_gone");
        m.remove("held");
        m.remove("asks");
    })
    .await?;
    front.agents().prompt(&sid, out, Origin::Hub)?;
    changed(front, job).await;
    Ok(())
}

const DENIED_CLASH: &str = "the deny list keeps this clash from agents, or it cannot be asked";

/// No reviewer for clash card C, for the reason WHY. The reason goes on the clash's own card, once, and so does what
/// the user ASKS; its task goes on, and the next pass asks again.
async fn held_clash(
    front: &dyn Host,
    c: &Card,
    why: &str,
    asks: Option<&str>,
) -> Result<(), Error> {
    // the pass comes every 2 s: what the card says already is not written again
    let said = c.data.as_ref().and_then(|d| d.get("asks"));
    if let Some(asks) = asks
        && said.and_then(Value::as_str) != Some(asks)
    {
        let asks = asks.to_owned();
        patch_card(front, c.id, move |m| {
            m.insert("asks".into(), json!(asks));
        })
        .await?;
    }
    if c.data.as_ref().is_some_and(|d| d.get("held").is_some()) {
        return Ok(());
    }
    let held = format!("no clash reviewer: {why}");
    let title = format!("clash {} has {held}", c.id);
    patch_card(front, c.id, move |m| {
        m.insert("held".into(), json!(held));
    })
    .await?;
    // a card of its own: no view shows the reason on the clash's card
    crate::cleared::say_held(front, title, json!({"clash": c.id})).await;
    if let Some(job) = c.job.as_deref() {
        changed(front, job).await;
    }
    Ok(())
}

/// The files that CARD names.
fn card_files(card: &Card) -> Vec<String> {
    card.data
        .as_ref()
        .and_then(|d| d.get("files"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|f| f.as_str().map(str::to_owned))
        .collect()
}

/// Clash card C as its reviewer reads it.
fn clash_prompt(c: &Card, asks: Option<&str>) -> String {
    let d = c.data.clone().unwrap_or(Value::Null);
    let sides = d
        .get("sides")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|s| {
                    let text = |k: &str| s.get(k).and_then(Value::as_str);
                    format!(
                        "{}: {}{}",
                        text("label").unwrap_or("?"),
                        text("text").unwrap_or(""),
                        text("reason")
                            .map(|r| format!("\nIts reason:\n{}", quote(r)))
                            .unwrap_or_default()
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    format!(
        "[drgnx clash {}] {}: {}\n\n{sides}{}\n\nRecommend one side. Answer with a last line RECOMMEND: A, \
         RECOMMEND: B, or RECOMMEND: neither: why.",
        c.id,
        d.get("rule").and_then(Value::as_str).unwrap_or(""),
        c.title.as_deref().unwrap_or(""),
        asks.map(|a| format!("\n\nThe user asks:\n{}", quote(a)))
            .unwrap_or_default()
    )
}

// ---- the user's answers: cards, replies, reassigning -----------------------------------------------------------

/// The actions of a card as names (`drgnx-job-card-actions`).
fn actions_of(kind: &str, data: &Value) -> Vec<String> {
    super::card_actions(kind, data)
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|p| p.get(0).and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// A task's live sessions end (its worker, its reviewer).
async fn end_task_sessions(front: &dyn Host, job: &str, task: &str) {
    for s in front.agents().snapshots() {
        if s.job.as_deref() == Some(job) && s.task.as_deref() == Some(task) && is_alive(&s) {
            annall::done(front.agents().kill(&s.id).await, "review");
            front.runs().session_finished(front, &s.id);
        }
    }
}

/// TASK of JOB goes back to a new agent, its counts reset (NOTE: what it is told).
pub async fn retry(
    front: &dyn Host,
    job: &str,
    task: &str,
    note: Option<String>,
) -> Result<(), Error> {
    let t = task.to_owned();
    update_data(front, &service(), job, move |d| {
        for bucket in [
            "fails",
            "exits",
            "nudged",
            "waiting",
            "passed",
            "review-restarts",
            "merge-tries",
            "hook-dismissed",
        ] {
            put_in(d, bucket, &t, None);
        }
        put_in(d, "notes", &t, note.map(Value::String));
    })
    .await?;
    end_task_sessions(front, job, task).await;
    set_status(front, task, "ready", None).await?;
    front.runs().wake();
    Ok(())
}

fn arg_f64(arg: &Option<StringOrNumber>) -> Option<f64> {
    match arg {
        Some(StringOrNumber::Num(n)) => n.as_f64(),
        Some(StringOrNumber::Str(s)) => s.trim().parse().ok(),
        None => None,
    }
}

fn arg_text(arg: &Option<StringOrNumber>) -> String {
    match arg {
        Some(StringOrNumber::Num(n)) => n.to_string(),
        Some(StringOrNumber::Str(s)) => s.clone(),
        None => String::new(),
    }
}

/// The user's ACTION on the `hook` card of a manager's refused merge of BRANCH (the manager is the card's job, it has no
/// task): the card settles, and the manager is told to merge again for `retry` (the hooks run again) and `dismiss`
/// (the hooks let that merge through once); `stop` only withdraws the card.
async fn manager_hook_card(
    front: &dyn Host,
    caller: &Caller,
    cid: i64,
    manager: &str,
    branch: &str,
    action: &str,
) -> Result<JobSummary, Error> {
    let settled = front
        .writer()
        .write(caller, "cards/settle", {
            let action = action.to_owned();
            move |tx| card_settle(tx, cid, &action, now())
        })
        .await
        .map_err(fail)?;
    if !settled {
        return Err(invalid(format!("Card {cid} is already settled")));
    }
    // the card's number, not the branch: a branch's name can hold any word
    let card = [crate::cleared::Id::number(cid)];
    let text = match action {
        "retry" => Some(crate::cleared::Out::fixed(
            "[hub] The user asked to retry the merge of card {}: call merge again.",
            &card,
        )),
        "dismiss" => {
            front.manager().dismiss_hook(branch);
            Some(crate::cleared::Out::fixed(
                "[hub] The user dismissed the before-commit hook of card {}: call merge again, the hook will not stop it.",
                &card,
            ))
        }
        _ => None,
    };
    if let Some(text) = text {
        annall::done(front.agents().prompt(manager, text, Origin::Hub), "review");
    }
    serde_json::from_value(json!({"id": manager})).map_err(|e| invalid(e.to_string()))
}

/// The user's ACTION on a card: done once (a card acted on before refuses).  The job's summary.
pub async fn card_act(
    front: &dyn Host,
    caller: &Caller,
    p: CardParams,
) -> Result<JobSummary, Error> {
    let cid = i64::try_from(p.card).map_err(|_| invalid("card"))?;
    let card = front
        .writer()
        .db
        .read(move |c| norn::read::cards::card(c, cid))
        .await
        .map_err(fail)?
        .ok_or_else(|| invalid(format!("No card {cid}")))?;
    let job = card
        .job
        .clone()
        .ok_or_else(|| invalid(format!("Card {cid} is not a job's")))?;
    let action = p.action.as_str().to_owned();
    let kind = card.kind.clone().unwrap_or_default();
    let data = card.data.clone().unwrap_or(Value::Null);
    if !actions_of(&kind, &data).contains(&action) {
        return Err(invalid(format!("Card {cid} has no action {action}")));
    }
    if !norn::read::cards::waits_on_the_user(&card) {
        return Err(invalid(format!("Card {cid} is already settled")));
    }
    if kind == "hook"
        && let Some(branch) = data.get("branch").and_then(Value::as_str)
        && data.get("manager").and_then(Value::as_str) == Some(job.as_str())
    {
        return manager_hook_card(front, caller, cid, &job, branch, &action).await;
    }
    let l = load(front, &job, true)
        .await?
        .ok_or_else(|| invalid(format!("No job {job}")))?;
    let task = card.task.clone();
    if let Some(t) = &task
        && matches!(action.as_str(), "retry" | "drop" | "merge" | "accept")
        && l.tasks.iter().any(|x| {
            x.row.id == *t
                && matches!(
                    x.row.status.as_deref(),
                    Some("done" | "dropped" | "accepted" | "parked" | "superseded")
                )
        })
    {
        return Err(invalid(format!("Task {t} is finished already")));
    }
    // these show or ask: the card stays
    if matches!(action.as_str(), "open" | "edits") {
        return summary(front, &job, false).await;
    }
    if kind == "clash" && action == "discuss" {
        discuss(front, &job, &card, &arg_text(&p.arg)).await?;
        return summary(front, &job, false).await;
    }
    let settled = front
        .writer()
        .write(caller, "cards/settle", {
            let action = action.clone();
            move |tx| card_settle_pending(tx, cid, &action, now())
        })
        .await
        .map_err(fail)?;
    if !settled {
        return Err(invalid(format!("Card {cid} is already settled")));
    }
    // the action is the settle's follow-up: done, or failed (the card then waits on the user again, with why)
    let acted = act(front, caller, &l, &card, &action, &p.arg).await;
    let result = match &acted {
        Ok(_) => FollowUpResult::Done,
        Err(e) => FollowUpResult::Failed(
            norn::lifecycle::Reason::new(&e.message)
                .or_else(|_| norn::lifecycle::Reason::new("the action failed"))
                .map_err(|e| invalid(e.to_string()))?,
        ),
    };
    annall::done(
        front
            .writer()
            .write(caller, "cards/settle", move |tx| {
                card_follow_up(tx, cid, result.clone(), now())
            })
            .await,
        "review",
    );
    acted?;
    if let Some(m) = data.get("message").and_then(Value::as_i64) {
        annall::done(
            front
                .writer()
                .write(caller, "messages/mark", move |tx| {
                    mark(tx, m, "acted", now())
                })
                .await,
            "review",
        );
    }
    front.runs().wake();
    changed(front, &job).await;
    summary(front, &job, false).await
}

async fn act(
    front: &dyn Host,
    caller: &Caller,
    l: &Loaded,
    card: &Card,
    action: &str,
    arg: &Option<StringOrNumber>,
) -> Result<(), Error> {
    let job = l.job.id.as_str();
    let kind = card.kind.as_deref().unwrap_or("");
    let task = card.task.as_deref();
    let need_task = || task.ok_or_else(|| invalid("This card is about no task"));
    let agent_of = |t: &str| {
        l.tasks
            .iter()
            .find(|x| x.row.id == t)
            .and_then(|x| x.row.agent.clone())
    };
    match action {
        "approve" => {
            // the card's amount is dollars: the plan's `usd` limit
            let limits = arg_f64(arg).map(|usd| {
                vec![runstav::methods::matrix::Limit {
                    amount: usd,
                    unit: runstav::methods::matrix::Unit::Usd,
                }]
            });
            super::approve_job(front, caller, job, limits).await
        }
        "reject" if matches!(kind, "permission" | "write") => Err(invalid(
            "A permission is answered with the agent's request, not here",
        )),
        "allow" => Err(invalid(
            "A permission is answered with the agent's request, not here",
        )),
        "reject" | "stop" => {
            let p =
                serde_json::from_value(json!({"id": job})).map_err(|e| invalid(e.to_string()))?;
            super::stop(front, caller, p).await.map(|_| ())
        }
        "retry" => {
            let title = card.title.as_deref().unwrap_or("");
            let note = match kind {
                "merge-conflict" => Some(format!(
                    "Merging your branch into job/{job} conflicted ({title}). Merge job/{job} into your branch, resolve \
                     the conflicts, commit, then call work op=job_complete."
                )),
                "gate" => Some(format!(
                    "The hub's gates hold your merge ({title}). Fix what they name, commit, then call work op=job_complete."
                )),
                _ => None,
            };
            retry(front, job, need_task()?, note).await
        }
        // the user's waiver of the held gates at the tip the card names: recorded as the user's own evidence (the
        // store refuses a waiver from any other connection), then the tick merges
        "waive" => {
            let tid = need_task()?;
            let reason = arg_text(arg);
            if reason.trim().is_empty() {
                return Err(invalid("A waiver needs its reason"));
            }
            let tip = card
                .data
                .as_ref()
                .and_then(|d| d.get("tip"))
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("This card names no tip to waive"))?
                .to_owned();
            let e = vordr::evidence::Evidence {
                kind: "waiver".into(),
                task: tid.to_owned(),
                job: String::new(),
                facts: vordr::facts::Facts {
                    tree_key: tip,
                    env_stamp: String::new(),
                    platform: String::new(),
                    selector: String::new(),
                },
                rows: Vec::new(),
                truncated: false,
                at: now(),
                note: Some(reason),
            };
            front
                .writer()
                .write(caller, "job/card", move |tx| {
                    norn::write::evidence::record(tx, &e).map(|_| ())
                })
                .await
                .map_err(fail)?;
            set_status(front, tid, "in-review", agent_of(tid)).await
        }
        // merge as it is: the tick merges it (the reviewer's pass counts)
        "merge" | "accept" if kind != "clash" => {
            let tid = need_task()?;
            let t2 = tid.to_owned();
            update_data(front, &service(), job, move |d| {
                put_in(d, "passed", &t2, Some(json!(true)));
            })
            .await?;
            end_task_sessions(front, job, tid).await;
            set_status(front, tid, "in-review", agent_of(tid)).await
        }
        // as if its turn had ended
        "review" => {
            let tid = need_task()?;
            end_task_sessions(front, job, tid).await;
            set_status(front, tid, "in-review", agent_of(tid)).await
        }
        // the user carries on without the hook: its point is not asked again for this task
        "dismiss" if kind == "hook" => {
            let tid = need_task()?;
            let point = card
                .data
                .as_ref()
                .and_then(|d| d.get("point"))
                .and_then(Value::as_str)
                .unwrap_or("before-commit")
                .to_owned();
            let (t2, p2) = (tid.to_owned(), point.clone());
            update_data(front, &service(), job, move |d| {
                let round = count(d, "fails", &t2);
                put_in(
                    d,
                    "hook-dismissed",
                    &t2,
                    Some(json!({"point": p2, "round": round})),
                );
                if p2 == "before-commit" {
                    put_in(d, "passed", &t2, Some(json!(true)));
                }
            })
            .await?;
            set_status(front, tid, "in-review", agent_of(tid)).await
        }
        "drop" => {
            let tid = need_task()?;
            end_task_sessions(front, job, tid).await;
            set_status(front, tid, "dropped", None).await
        }
        "resume" => {
            // the card's amount is dollars: the plan's `usd` limit (the card's raise is H5's to widen)
            let p = match arg_f64(arg) {
                Some(usd) => json!({"id": job, "limits": [{"amount": usd, "unit": "usd"}]}),
                None => json!({"id": job}),
            };
            let p = serde_json::from_value(p).map_err(|e| invalid(e.to_string()))?;
            fallback::resume(front, caller, p).await.map(|_| ())
        }
        "accept" | "pick-a" | "pick-b" => {
            let side = match action {
                "pick-a" => "A".to_owned(),
                "pick-b" => "B".to_owned(),
                _ => card
                    .data
                    .as_ref()
                    .and_then(|d| d.pointer("/recommendation/side"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .ok_or_else(|| invalid("The reviewer has not recommended a side"))?,
            };
            settle_clash(front, l, card, &side).await
        }
        _ => Ok(()),
    }
}

/// The user chose SIDE (`A` or `B`) of clash CARD: a decision of the user's, which every agent of the job hears; its
/// reviewer ends (`drgnx-job-clash--settle`).
async fn settle_clash(front: &dyn Host, l: &Loaded, card: &Card, side: &str) -> Result<(), Error> {
    let job = l.job.id.as_str();
    let d = card.data.clone().unwrap_or(Value::Null);
    let sides = d
        .get("sides")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let label = |s: &Value| s.get("label").and_then(Value::as_str).map(str::to_owned);
    let other = sides.iter().find(|s| label(s).as_deref() != Some(side));
    let first = sides.first();
    let decision_of = |s: Option<&Value>| s.and_then(|s| s.get("decision")).and_then(Value::as_i64);
    let subject = d
        .get("subject")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let user_decision = |kind: &str, subject: String, replaces: Option<i64>, reason: &str| Decide {
        kind: kind.to_owned(),
        subject,
        task: None,
        paths: None,
        reason: Some(reason.to_owned()),
        author: "user".into(),
        seen: None,
        replaces,
        job: Some(job.to_owned()),
    };
    let mut decisions = Vec::new();
    match d.get("rule").and_then(Value::as_str) {
        Some("contradiction") => decisions.push(user_decision(
            "replaces",
            subject,
            decision_of(other),
            &format!("the user chose {side}"),
        )),
        Some("proposed") => {
            if let Some(p) = l.decisions.iter().find(|x| Some(x.n) == decision_of(first)) {
                if side == "A" {
                    let mut x = user_decision(
                        p.kind.as_deref().unwrap_or("build"),
                        p.subject.clone().unwrap_or_default(),
                        Some(p.n),
                        "the user recorded it",
                    );
                    x.task = p.task.clone();
                    x.paths = p.paths.clone();
                    decisions.push(x);
                } else {
                    decisions.push(user_decision(
                        "replaces",
                        p.subject.clone().unwrap_or_default(),
                        Some(p.n),
                        "the user left it out",
                    ));
                }
            }
        }
        Some("against-decision") => {
            if side == "A" {
                let files: Vec<&str> = d
                    .get("files")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                if let Some(t) = card.task.as_deref() {
                    let note = format!(
                        "Your branch changes what decision #{} says will not be built ({subject}): revert your \
                         changes to {}, commit, then call work op=job_complete.",
                        decision_of(first).unwrap_or(0),
                        files.join(", ")
                    );
                    retry(front, job, t, Some(note)).await?;
                }
            } else {
                decisions.push(user_decision(
                    "replaces",
                    subject,
                    decision_of(first),
                    "the user let the change stand",
                ));
            }
        }
        _ => {}
    }
    for x in decisions {
        front
            .writer()
            .write(&user(), "decisions/decide", move |tx| {
                decide(tx, x.clone(), now()).map(|_| ())
            })
            .await
            .map_err(fail)?;
    }
    if let Some(sid) = d.get("reviewer").and_then(Value::as_str) {
        annall::done(front.agents().kill(sid).await, "review");
    }
    Ok(())
}

/// The user discusses clash CARD: the reviewer is asked (or a new one starts with the question).
async fn discuss(front: &dyn Host, job: &str, card: &Card, asks: &str) -> Result<(), Error> {
    let alive = card
        .data
        .as_ref()
        .and_then(|d| d.get("reviewer"))
        .and_then(Value::as_str)
        .filter(|sid| {
            front
                .agents()
                .snapshots()
                .iter()
                .any(|s| s.id == *sid && is_alive(s))
        });
    match alive {
        Some(sid) => front.agents().prompt(
            sid,
            crate::cleared::Out::user(format!("The user asks:\n{}", quote(asks))),
            Origin::User,
        ),
        None => start_clash_reviewer(front, job, card.id, Some(asks)).await,
    }
}

/// `job/reply`: the user answers message MID (from an agent) with TEXT; MID is acted on.
pub async fn reply(front: &dyn Host, caller: &Caller, p: ReplyParams) -> Result<bool, Error> {
    let mid = i64::try_from(p.message).map_err(|_| invalid("message"))?;
    let m = front
        .writer()
        .db
        .read(move |c| norn::read::messages::message(c, mid))
        .await
        .map_err(fail)?
        .ok_or_else(|| invalid(format!("No message {mid}")))?;
    let s = Send {
        job: m.job.clone(),
        sender: Some("user".into()),
        recipient: m.sender.clone().unwrap_or_default(),
        text: p.text.as_str().to_owned(),
        seen: None,
        answers: Some(mid),
        question: false,
    };
    front
        .writer()
        .write(caller, "messages/send", move |tx| {
            send(tx, s.clone(), now())?;
            mark(tx, mid, "acted", now())
        })
        .await
        .map_err(fail)?;
    if let Some(j) = &m.job {
        changed(front, j).await;
    }
    Ok(true)
}

/// `job/dismiss`: the user dismisses message MID - a job's message to the user that needs no answer.
pub async fn dismiss(front: &dyn Host, caller: &Caller, p: ByMessage) -> Result<bool, Error> {
    let mid = i64::try_from(p.message).map_err(|_| invalid("message"))?;
    let m = front
        .writer()
        .db
        .read(move |c| norn::read::messages::message(c, mid))
        .await
        .map_err(fail)?
        .ok_or_else(|| invalid(format!("No message {mid}")))?;
    if m.recipient.as_deref() != Some("user") || m.job.is_none() {
        return Err(invalid("Not a message of a job to the user"));
    }
    front
        .writer()
        .write(caller, "messages/mark", move |tx| {
            mark(tx, mid, "acted", now())
        })
        .await
        .map_err(fail)?;
    if let Some(j) = &m.job {
        changed(front, j).await;
    }
    Ok(true)
}

/// Why a task may not be reassigned to profile NAME (FOUND: what the settings have under it), or none.
pub fn profile_refusal(
    name: &str,
    found: Option<&crate::settings::profiles::AgentProfile>,
) -> Option<String> {
    use crate::settings::profiles::Provider;
    match found {
        None => Some(format!("no agent profile {name:?}")),
        Some(p) if p.provider() == Some(Provider::Codex) => Some(format!(
            "{name} cannot run a job's agent: Codex's lock is not proven yet"
        )),
        Some(p) if p.extension.is_some() => Some(format!(
            "{name} cannot run a job's agent: it comes from an extension and can only chat"
        )),
        Some(_) => None,
    }
}

/// `job/reassign`: task TASK goes to an agent of PROFILE from now on; one working on it now (or a card it waits on)
/// ends and the task is ready for a new agent.  A task in review is refused: its reviewer would answer about the
/// next agent's work.
pub async fn reassign(
    front: &dyn Host,
    caller: &Caller,
    p: ReassignParams,
) -> Result<JobSummary, Error> {
    let tid = p.task.as_str().to_owned();
    front.refresh_settings().await;
    if let Some(why) = profile_refusal(
        p.profile.as_str(),
        front.settings().find_profile(p.profile.as_str()).as_ref(),
    ) {
        return Err(invalid(why));
    }
    let (job, task) = super::open_task(front, &tid, true).await?;
    if let Some(what) = front.runs().busy_of(&tid) {
        return Err(invalid(format!(
            "Task {tid} is {what}: try again in a moment"
        )));
    }
    let status = task.row.status.clone().unwrap_or_default();
    if status == "in-review" {
        return Err(invalid(format!(
            "Task {tid} is in review: reassign it once its review is over (from its card, or here)"
        )));
    }
    let profile = p.profile.as_str().to_owned();
    let (t2, p2) = (tid.clone(), profile.clone());
    update_data(front, caller, &job, move |d| {
        put_in(d, "profiles", &t2, Some(json!(p2)));
    })
    .await?;
    if !matches!(status.as_str(), "pending" | "ready") {
        settle_cards(front, caller, &job, |c| {
            (c.task.as_deref() == Some(tid.as_str())
                && !matches!(c.kind.as_deref(), Some("proposal" | "overlap" | "clash")))
            .then_some("reassign")
        })
        .await?;
        retry(front, &job, &tid, None).await?;
    }
    changed(front, &job).await;
    summary(front, &job, false).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_line_is_the_verdict() {
        assert_eq!(verdict("Looks fine.\nVERDICT: pass"), Some(Verdict::Pass));
        assert_eq!(verdict("VERDICT: pass\n\n"), Some(Verdict::Pass));
        assert_eq!(verdict("**VERDICT: pass**"), Some(Verdict::Pass));
        assert_eq!(verdict("> `VERDICT: PASS`"), None);
        assert_eq!(
            verdict("no\n**VERDICT: fail: add a test**"),
            Some(Verdict::Fail("add a test".into()))
        );
        assert_eq!(verdict("VERDICT: fail"), Some(Verdict::Fail(String::new())));
        // only the last line counts, and it must be the verdict
        assert_eq!(verdict("VERDICT: pass\nbut see the notes"), None);
        assert_eq!(verdict("Answer with a last line VERDICT: pass"), None);
        assert_eq!(verdict(""), None);
    }

    #[test]
    fn a_task_is_reassigned_only_to_a_profile_that_can_run_it() {
        assert!(
            profile_refusal("nope", None)
                .unwrap()
                .contains("no agent profile")
        );
        let profiles = crate::settings::defaults().profiles.clone();
        let claude = profiles.iter().find(|p| p.name == "claude").unwrap();
        assert_eq!(profile_refusal("claude", Some(claude)), None);
        let mut codex = claude.clone();
        codex.name = "codex".into();
        codex.provider = Some(crate::settings::profiles::Provider::Codex);
        assert!(
            profile_refusal("codex", Some(&codex))
                .unwrap()
                .contains("Codex")
        );
    }

    #[test]
    fn a_clash_reviewers_recommendation_is_read() {
        assert_eq!(
            recommendation("thinking\nRECOMMEND: A: it was decided"),
            Some((Some("A".into()), "it was decided".into()))
        );
        assert_eq!(
            recommendation("RECOMMEND: B, simpler"),
            Some((Some("B".into()), "simpler".into()))
        );
        assert_eq!(
            recommendation("RECOMMEND: neither: ask the user"),
            Some((None, "ask the user".into()))
        );
        assert_eq!(recommendation("I recommend A"), None);
    }

    // [D] pure: what the gates say of a task in review is shown with it; a task that is not in review waits for no gate
    #[test]
    fn a_task_whose_gates_wait_shows_the_reason() {
        let (runs, hooks) = (super::super::Runs::default(), PlanHooks::default());
        runs.set_hooks(Arc::new(hooks.clone()));
        let shown = |status: &str| super::super::gate_wait(&runs, "j1#1", Some(status));
        assert_eq!(shown("in-review"), None, "the gates said nothing yet");
        let why = "the gates wait: a run in the task's tree has no result yet";
        hooks.said("j1", "j1#1", why.into());
        assert_eq!(shown("in-review").as_deref(), Some(why));
        assert_eq!(shown("running"), None, "its agent works on it again");
    }

    /// git ARGS in DIR, on a blocking thread.
    async fn sh(dir: &Path, args: &[&str]) {
        let dir = dir.to_owned();
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        let out = crate::clock::blocking(move |b| {
            crate::proc::Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(&args)
                .current_dir(&dir)
                .output(b)
                .map(|o| (o, args))
        })
        .await
        .unwrap();
        let (out, args) = out.unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// [D] The job's tree is made once whoever asks: two merges of the run asking at once both get it (a second
    /// `worktree add` failing removed the first one's tree and left it registered, macOS CI), and a tree registered
    /// but missing is made again rather than refused at every merge.
    #[test]
    fn the_jobs_tree_is_made_once_and_made_again_when_missing() {
        saman::Executor::new(2).unwrap().block_on(async move {
            let d = tempfile::tempdir().unwrap();
            let repo = d.path().join("repo");
            eitri::fs::create_dir_all_async(&repo).await.unwrap();
            sh(&repo, &["init", "-q", "-b", "main"]).await;
            sh(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]).await;
            struct NoPolicy;
            impl crate::runner::git::GatePolicy for NoPolicy {
                fn accepted<'a>(
                    &'a self,
                    _: &'a TaskTree,
                ) -> crate::runner::GitFuture<'a, std::collections::BTreeMap<String, String>>
                {
                    Box::pin(async { Ok(Default::default()) })
                }
                fn ci_config<'a>(
                    &'a self,
                    _: &'a TaskTree,
                    _: runstav::methods::matrix::Facts,
                ) -> crate::runner::GitFuture<'a, crate::matrix_gate::Gate> {
                    Box::pin(async {
                        Err(crate::runner::GitError {
                            what: "test".into(),
                            stderr: "no matrix".into(),
                        })
                    })
                }
            }
            // the owners of its turns run on this test's runtime, in a strict tree that outlives `git` (its drop asks them)
            let owners = saman::tree::Tree::strict("test-git", saman::tree::Mode::Together);
            let git = crate::runner::git::HubGit::new(
                d.path().join("runs"),
                crate::runner::TreeMode::Snapshot,
                Box::new(NoPolicy),
                None,
            );
            git.start(&owners);
            for i in 0..8 {
                let job = format!("J{i}");
                sh(&repo, &["branch", &format!("job/{job}")]).await;
                let tree = |n: &str| TaskTree {
                    path: d.path().join("runs").join(&job).join(n),
                    branch: String::new(),
                    base: String::new(),
                    mode: crate::runner::TreeMode::Snapshot,
                };
                let (t1, t2) = (tree("1"), tree("2"));
                let (a, b) = tokio::join!(
                    job_tree(&git, &repo, &job, &t1),
                    job_tree(&git, &repo, &job, &t2)
                );
                let (a, b) = (a.unwrap(), b.unwrap());
                assert_eq!(a, b);
                assert!(
                    eitri::fs::present_async(&a.join(".git")).await,
                    "{job}: the tree is there"
                );
                // its folder gone while git still lists it: made again
                eitri::fs::remove_dir_all_async(&a).await.unwrap();
                assert!(
                    eitri::fs::present_async(
                        &job_tree(&git, &repo, &job, &t1).await.unwrap().join(".git")
                    )
                    .await
                );
            }
        })
    }
}

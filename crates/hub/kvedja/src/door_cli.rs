//! The user's doors to the work the hub holds (`card`, `message`, `task`, `plan`): what the editor did and an outside
//! agent may never do, from a terminal.  A user client of the running hub, `ensure`d first: each subcommand is one
//! hub method or two (`cards/settle`; `messages/send`; `graph/entity` then `tasks/write`; `plans/get` then
//! `plans/write`), so the checks, the validation and the refusals are the hub's, never this process's.
//!
//! - `card list [--open]` reads the cards (`graph/sql`), `card settle CARD CHOICE` answers one (`cards/settle`).
//! - `message send TO TEXT` and `message reply ID TEXT` write as the user (`messages/send`).
//! - `task list`, `task ready` and `task show ID` read the tracker (`tasks/find`, `tasks/ready`, `graph/entity`).
//! - `task status ID STATUS` sets a tracker task's status (`tasks/write update`, at the version just read).
//! - `task approve ID spec|plan` approves a task's spec or plan (`tasks/approve`): the task moves on by itself.
//! - `plan status PLAN TASK STATUS` sets a plan task's status (`plans/write`), the one way into a task of an imported
//!   plan file; `done` ticks the task's steps too, so the file and the graph agree.
//! - `records status [PATH]` lists the record view files and their conflicts, `records conflict ID` shows a conflicted
//!   record's file text and graph version, `records resolve ID --keep file|graph` keeps one (`records/status|conflict|resolve`).
//! - `records adopt PATH... [--root ORG] [--dry-run] [--ledgers]` adopts plans, specs and decision records as mirrors
//!   of their records (`records/adopt`; exit 1 when a file was refused, each problem named; a `*.ledger.md` only with
//!   `--ledgers`), `records mirrors` lists them with their states (`records/mirrors`), `records claim
//!   PATH... [--agent ID]` claims the mirrors a shell command is about to change (`records/claim`, the org hook's,
//!   before the command) and `records release PATH... [--agent ID]` ends the claim after it (`records/release`; with
//!   no path and `--agent ID`, the agent's session ended: all its claims), and
//!   `records edited PATH... --tool T [--agent ID] [--note TEXT]` reports files an edit changed with the tool that made
//!   it (`records/edited`, the edit hook's: `touched` links from the lane that holds them, the note on that lane).
//! - `queue list` shows the merge queue, `queue add BRANCH HEAD TARGET [--task ID]... [--waits-for MERGE]...`,
//!   `queue order MERGE POSITION` and `queue refuse MERGE REASON` change it (`queue/list`, `queue/write`).
//! - `lane list [--plan PLAN]` shows the lanes and `lane brief LANE` one lane's resume brief (`lanes/list`,
//!   `lanes/brief`).
//! - `flake list` shows the flake register, `flake own TEST OWNER` and `flake fixed TEST COMMIT` change it
//!   (`flakes/list`, `flakes/write`).
//!
//! A status is any word of the tracker's status set: this side checks only its shape, and the hub names the set when it
//! refuses one, so a new status needs no change here.
//!
//! Output is text, or the last answer as one JSON line with `--json`.  Exit 0 when the command did what was asked,
//! 1 when it did not (an error, a card that was not open, a conflict), 2 for arguments that do not parse.

use std::ffi::OsString;
use std::time::Duration;

use runstav::methods::coord::PRIVATE_COMMAND;
use runstav::paths::Env;
use serde_json::{Value, json};

use crate::client::Client;
use crate::supervise::ENSURE_TIMEOUT;

const CALL: Duration = Duration::from_secs(30);

pub const USAGE: &str = "usage: drgnx card list [--open] [--json]\n\
    \x20      drgnx card settle CARD CHOICE [--json]\n\
    \x20      drgnx message send TO TEXT [--json]\n\
    \x20      drgnx message reply ID TEXT [--json]\n\
    \x20      drgnx task list [--query WORDS] [--status S] [--assignee A] [--label L]... [--project P] [--cursor C] [--json]\n\
    \x20      drgnx task ready [--label L]... [--project P] [--limit N] [--json]\n\
    \x20      drgnx task show ID [--history] [--json]\n\
    \x20      drgnx task status ID STATUS [--reason TEXT] [--json]\n\
    \x20      drgnx task approve ID spec|plan [--json]\n\
    \x20      drgnx plan status PLAN TASK STATUS [--reason TEXT] [--json]\n\
    \x20      drgnx records status [PATH] [--json]\n\
    \x20      drgnx records conflict ID [--json]\n\
    \x20      drgnx records resolve ID --keep file|graph [--json]\n\
    \x20      drgnx records adopt PATH... [--root ORG] [--dry-run] [--ledgers] [--json]\n\
    \x20      drgnx records mirrors [--json]\n\
    \x20      drgnx records claim PATH... [--agent ID] [--json]\n\
    \x20      drgnx records release PATH... [--agent ID] [--json]\n\
    \x20      drgnx records release --agent ID [--json]\n\
    \x20      drgnx records edited PATH... --tool edit|write|shell|script|formatter|generator [--agent ID] [--note TEXT] [--json]\n\
    \x20      drgnx queue list [--json]\n\
    \x20      drgnx queue add BRANCH HEAD TARGET [--repo DIR] [--task ID]... [--waits-for MERGE]... [--json]\n\
    \x20      drgnx queue order MERGE POSITION [--json]\n\
    \x20      drgnx queue refuse MERGE REASON [--json]\n\
    \x20      drgnx lane list [--plan PLAN] [--json]\n\
    \x20      drgnx lane brief LANE [--json]\n\
    \x20      drgnx decision accept N [--json]\n\
    \x20      drgnx flake list [--json]\n\
    \x20      drgnx flake own TEST OWNER [--json]\n\
    \x20      drgnx flake fixed TEST COMMIT [--json]\n\
    \x20      drgnx flake wontfix TEST REASON [--json]\n\
    \x20      drgnx memory list [--json]\n\
    \x20      drgnx memory candidates [--json]\n\
    \x20      drgnx memory show ID [--json]\n\
    \x20      drgnx memory forget ID REASON [--json]\n\
    \x20      drgnx memory confirm ID [--json]\n\
    \x20      drgnx memory export > FILE\n\
    \x20      drgnx memory check [--recall FILE] [--json]";

#[derive(Debug, PartialEq, Eq)]
pub struct DoorCommand {
    pub sub: Sub,
    pub json: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Sub {
    CardList {
        open: bool,
    },
    CardSettle {
        card: u64,
        choice: String,
    },
    MessageSend {
        to: String,
        text: String,
    },
    MessageReply {
        id: u64,
        text: String,
    },
    /// Tracker tasks by words, status, assignee, labels and project (`tasks/find`), a page.
    TaskList {
        query: Option<String>,
        status: Option<String>,
        assignee: Option<String>,
        labels: Vec<String>,
        project: Option<String>,
        cursor: Option<String>,
    },
    /// The ready tracker tasks (`tasks/ready`).
    TaskReady {
        labels: Vec<String>,
        project: Option<String>,
        limit: Option<u64>,
    },
    /// One entity with its links and notes (`graph/entity`).
    TaskShow {
        id: String,
        history: bool,
    },
    TaskStatus {
        id: String,
        status: String,
        reason: Option<String>,
    },
    /// The user approves a task's spec or plan (`tasks/approve`).
    TaskApprove {
        id: String,
        gate: String,
    },
    PlanStatus {
        plan: String,
        task: String,
        status: String,
        reason: Option<String>,
    },
    /// The record files and where they stand (`records/status`).
    RecordsStatus {
        path: Option<String>,
    },
    /// A conflicted record, both versions (`records/conflict`).
    RecordsConflict {
        id: String,
    },
    /// The file's or the graph's version stays (`records/resolve`).
    RecordsResolve {
        id: String,
        keep: String,
    },
    /// Plans, specs and decision records adopted as views of their records (`records/adopt`).
    RecordsAdopt {
        root: String,
        paths: Vec<String>,
        dry_run: bool,
        /// `*.ledger.md` files adopted too (`--ledgers`).
        ledgers: bool,
    },
    /// The mirrors and their states (`records/mirrors`).
    RecordsMirrors,
    /// Mirror files a shell command is about to change, claimed (`records/claim`); or, after it ran, released
    /// (`records/release`).
    RecordsClaim {
        paths: Vec<String>,
        agent: Option<String>,
        release: bool,
    },
    /// Files an edit changed, reported with the tool that made it (`records/edited`, the org's edit hook).
    RecordsEdited {
        paths: Vec<String>,
        tool: String,
        agent: Option<String>,
        note: Option<String>,
    },
    /// The merge queue (`queue/list`); CURSOR: the older closed merges after it.
    QueueList {
        cursor: Option<String>,
    },
    /// A merge at the queue's end (`queue/write add`), in the repository of REPO (`--repo`, else the folder the
    /// command runs in).
    QueueAdd {
        repo: String,
        branch: String,
        head: String,
        target: String,
        tasks: Vec<String>,
        waits_for: Vec<String>,
    },
    /// A merge moved to POSITION (`queue/write order`).
    QueueOrder {
        id: String,
        position: u64,
    },
    /// A merge taken out of the queue (`queue/write refuse`).
    QueueRefuse {
        id: String,
        reason: String,
    },
    /// The lanes, of a plan or all (`lanes/list`).
    LaneList {
        plan: Option<String>,
    },
    /// A lane's resume brief (`lanes/brief`).
    LaneBrief {
        lane: String,
    },
    /// The user accepts a proposed decision (`decisions/accept`).
    DecisionAccept {
        decision: u64,
    },
    /// The flake register (`flakes/list`).
    FlakeList,
    /// A flake owned (`flakes/write own`).
    FlakeOwn {
        test: String,
        owner: String,
    },
    /// A flake fixed at a commit (`flakes/write fixed`).
    FlakeFixed {
        test: String,
        commit: String,
    },
    /// A flake that will not be fixed, with why (`flakes/write wontfix`).
    FlakeWontfix {
        test: String,
        reason: String,
    },
    /// The memories, or only the candidates waiting for the user (`memory/read list`).
    MemoryList {
        candidates: bool,
    },
    /// One memory (`memory/read show`).
    MemoryShow {
        id: String,
    },
    /// A memory forgotten, or a candidate dropped, with why (`memory/write forget`).
    MemoryForget {
        id: String,
        reason: String,
    },
    /// A candidate confirmed (`memory/write confirm`).
    MemoryConfirm {
        id: String,
    },
    /// Every active memory as text for a person to read (`memory/read list` and `show`): written to the output only; the
    /// hub writes no file.
    MemoryExport,
    /// The weekly check now, with the recall set at FILE when given (`memory/read check`).
    MemoryCheck {
        recall: Option<String>,
    },
}

/// P as an absolute path (from the folder the command runs in), with `.` and `..` left to the hub.
fn absolute(p: &str) -> villa::Result<String> {
    std::path::absolute(p)
        .map(|a| a.to_string_lossy().into_owned())
        .map_err(|e| villa::Error::invalid(format!("{p}: {e}")))
}

/// A status word, as the registry's `Status` type takes it (lowercase letters and `-`, a letter first, at most 32).
fn status_word(s: &str) -> villa::Result<String> {
    let ok = s.len() <= 32
        && s.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && s.chars().all(|c| c.is_ascii_lowercase() || c == '-');
    if ok {
        Ok(s.to_owned())
    } else {
        Err(villa::Error::invalid(format!(
            "a status is lowercase letters and -, a letter first, not {s:?}"
        )))
    }
}

/// The flags of `task list|ready` that take a value.
const TASK_OPTS: [&str; 7] = [
    "query", "status", "assignee", "label", "project", "cursor", "limit",
];

/// The value of the flag NAME given once (the last wins), taken out of OPTS.
fn take_opt(opts: &mut Vec<(String, String)>, name: &str) -> Option<String> {
    let all = take_all(opts, name);
    all.into_iter().next_back()
}

/// Every value of the flag NAME, in order, taken out of OPTS.
fn take_all(opts: &mut Vec<(String, String)>, name: &str) -> Vec<String> {
    let (mine, rest): (Vec<_>, Vec<_>) = opts.drain(..).partition(|(n, _)| n == name);
    *opts = rest;
    mine.into_iter().map(|(_, v)| v).collect()
}

fn whole(v: &str, what: &str) -> villa::Result<u64> {
    v.parse::<u64>()
        .map_err(|_| villa::Error::invalid(format!("{what} takes a whole number, not {v:?}")))
}

/// The arguments after GROUP (`card`, `message`, `task`, `plan` or `records`).
pub fn parse(group: &str, args: impl IntoIterator<Item = OsString>) -> villa::Result<DoorCommand> {
    use lexopt::Arg::{Long, Value as Word};
    use lexopt::ValueExt;
    let mut p = lexopt::Parser::from_args(args);
    let e = |e: lexopt::Error| villa::Error::invalid(e.to_string());
    let (mut json, mut open) = (false, false);
    let mut words: Vec<String> = Vec::new();
    let mut reason: Option<String> = None;
    let mut keep: Option<String> = None;
    let mut opts: Vec<(String, String)> = Vec::new();
    let mut history = false;
    let (mut dry_run, mut ledgers) = (false, false);
    let (mut root, mut agent): (Option<String>, Option<String>) = (None, None);
    while let Some(arg) = p.next().map_err(e)? {
        match arg {
            Long("json") => json = true,
            Long("dry-run") if group == "records" => dry_run = true,
            Long("ledgers") if group == "records" => ledgers = true,
            Long("root") if group == "records" => {
                root = Some(p.value().map_err(e)?.string().map_err(e)?)
            }
            Long("agent") if group == "records" => {
                agent = Some(p.value().map_err(e)?.string().map_err(e)?)
            }
            Long(name @ ("tool" | "note")) if group == "records" => {
                opts.push((name.to_owned(), p.value().map_err(e)?.string().map_err(e)?))
            }
            Long(name @ ("task" | "waits-for" | "repo" | "cursor")) if group == "queue" => {
                opts.push((name.to_owned(), p.value().map_err(e)?.string().map_err(e)?))
            }
            Long("recall") if group == "memory" => opts.push((
                "recall".to_owned(),
                p.value().map_err(e)?.string().map_err(e)?,
            )),
            Long("plan") if group == "lane" => opts.push((
                "plan".to_owned(),
                p.value().map_err(e)?.string().map_err(e)?,
            )),
            Long(name) if group == "task" && TASK_OPTS.contains(&name) => {
                opts.push((name.to_owned(), p.value().map_err(e)?.string().map_err(e)?))
            }
            Long("history") if group == "task" => history = true,
            Long("open") if group == "card" => open = true,
            Long("reason") if group == "plan" || group == "task" => {
                reason = Some(p.value().map_err(e)?.string().map_err(e)?)
            }
            Long("keep") if group == "records" => {
                keep = Some(p.value().map_err(e)?.string().map_err(e)?)
            }
            Word(v) => words.push(v.string().map_err(e)?),
            other => return Err(villa::Error::invalid(other.unexpected().to_string())),
        }
    }
    let w: Vec<&str> = words.iter().map(String::as_str).collect();
    let id_num = |v: &str, what: &str| {
        v.parse::<u64>()
            .map_err(|_| villa::Error::invalid(format!("{what} takes a whole number, not {v:?}")))
    };
    let sub = match (group, w.as_slice()) {
        ("card", ["list"]) => Sub::CardList { open },
        ("card", ["settle", card, choice]) => Sub::CardSettle {
            card: id_num(card, "a card")?,
            choice: (*choice).into(),
        },
        ("message", ["send", to, text]) => Sub::MessageSend {
            to: (*to).into(),
            text: (*text).into(),
        },
        ("message", ["reply", id, text]) => Sub::MessageReply {
            id: id_num(id, "a message")?,
            text: (*text).into(),
        },
        ("task", ["list"]) => Sub::TaskList {
            query: take_opt(&mut opts, "query"),
            status: take_opt(&mut opts, "status")
                .map(|s| status_word(&s))
                .transpose()?,
            assignee: take_opt(&mut opts, "assignee"),
            labels: take_all(&mut opts, "label"),
            project: take_opt(&mut opts, "project"),
            cursor: take_opt(&mut opts, "cursor"),
        },
        ("task", ["ready"]) => Sub::TaskReady {
            labels: take_all(&mut opts, "label"),
            project: take_opt(&mut opts, "project"),
            limit: take_opt(&mut opts, "limit")
                .map(|l| whole(&l, "--limit"))
                .transpose()?,
        },
        ("task", ["show", id]) => Sub::TaskShow {
            id: (*id).into(),
            history: std::mem::take(&mut history),
        },
        ("task", ["status", id, status]) => Sub::TaskStatus {
            id: (*id).into(),
            status: status_word(status)?,
            reason: reason.take(),
        },
        ("task", ["approve", id, gate @ ("spec" | "plan")]) => Sub::TaskApprove {
            id: (*id).into(),
            gate: (*gate).into(),
        },
        ("plan", ["status", plan, task, status]) => Sub::PlanStatus {
            plan: (*plan).into(),
            task: (*task).into(),
            status: status_word(status)?,
            reason: reason.take(),
        },
        ("records", ["status"]) => Sub::RecordsStatus { path: None },
        ("records", ["status", path]) => Sub::RecordsStatus {
            path: Some((*path).into()),
        },
        ("records", ["conflict", id]) => Sub::RecordsConflict { id: (*id).into() },
        ("records", ["adopt", paths @ ..]) if !paths.is_empty() => Sub::RecordsAdopt {
            root: absolute(root.take().as_deref().unwrap_or("."))?,
            paths: paths
                .iter()
                .map(|p| absolute(p))
                .collect::<villa::Result<_>>()?,
            dry_run: std::mem::take(&mut dry_run),
            ledgers: std::mem::take(&mut ledgers),
        },
        ("records", ["mirrors"]) => Sub::RecordsMirrors,
        // a release with no path is the session's end: the agent's every claim, so it names the agent
        ("records", ["release"]) => Sub::RecordsClaim {
            paths: Vec::new(),
            agent: Some(agent.take().ok_or_else(|| {
                villa::Error::invalid("records release with no path needs --agent")
            })?),
            release: true,
        },
        ("records", [word @ ("claim" | "release"), paths @ ..]) if !paths.is_empty() => {
            Sub::RecordsClaim {
                paths: paths
                    .iter()
                    .map(|p| absolute(p))
                    .collect::<villa::Result<_>>()?,
                agent: agent.take(),
                release: *word == "release",
            }
        }
        ("records", ["edited", paths @ ..]) if !paths.is_empty() => Sub::RecordsEdited {
            paths: paths
                .iter()
                .map(|p| absolute(p))
                .collect::<villa::Result<_>>()?,
            tool: take_opt(&mut opts, "tool")
                .ok_or_else(|| villa::Error::invalid("records edited needs --tool"))?,
            agent: agent.take(),
            note: take_opt(&mut opts, "note"),
        },
        ("queue", ["list"]) => Sub::QueueList {
            cursor: take_opt(&mut opts, "cursor"),
        },
        ("queue", ["add", branch, head, target]) => Sub::QueueAdd {
            repo: absolute(&take_opt(&mut opts, "repo").unwrap_or_else(|| ".".into()))?,
            branch: (*branch).into(),
            head: (*head).into(),
            target: (*target).into(),
            tasks: take_all(&mut opts, "task"),
            waits_for: take_all(&mut opts, "waits-for"),
        },
        ("queue", ["order", id, position]) => Sub::QueueOrder {
            id: (*id).into(),
            position: whole(position, "a position")?,
        },
        ("queue", ["refuse", id, reason]) => Sub::QueueRefuse {
            id: (*id).into(),
            reason: (*reason).into(),
        },
        ("lane", ["list"]) => Sub::LaneList {
            plan: take_opt(&mut opts, "plan"),
        },
        ("lane", ["brief", lane]) => Sub::LaneBrief {
            lane: (*lane).into(),
        },
        ("decision", ["accept", n]) => Sub::DecisionAccept {
            decision: id_num(n, "a decision")?,
        },
        ("flake", ["list"]) => Sub::FlakeList,
        ("flake", ["own", test, owner]) => Sub::FlakeOwn {
            test: (*test).into(),
            owner: (*owner).into(),
        },
        ("flake", ["fixed", test, commit]) => Sub::FlakeFixed {
            test: (*test).into(),
            commit: (*commit).into(),
        },
        ("flake", ["wontfix", test, reason]) => Sub::FlakeWontfix {
            test: (*test).into(),
            reason: (*reason).into(),
        },
        ("memory", ["list"]) => Sub::MemoryList { candidates: false },
        ("memory", ["candidates"]) => Sub::MemoryList { candidates: true },
        ("memory", ["show", id]) => Sub::MemoryShow { id: (*id).into() },
        ("memory", ["forget", id, reason]) => Sub::MemoryForget {
            id: (*id).into(),
            reason: (*reason).into(),
        },
        ("memory", ["confirm", id]) => Sub::MemoryConfirm { id: (*id).into() },
        ("memory", ["export"]) => Sub::MemoryExport,
        ("memory", ["check"]) => Sub::MemoryCheck {
            recall: take_opt(&mut opts, "recall")
                .map(|f| absolute(&f))
                .transpose()?,
        },
        ("records", ["resolve", id]) => match keep.take().as_deref() {
            Some(k @ ("file" | "graph")) => Sub::RecordsResolve {
                id: (*id).into(),
                keep: k.into(),
            },
            _ => {
                return Err(villa::Error::invalid(
                    "records resolve needs --keep file|graph",
                ));
            }
        },
        _ => {
            return Err(villa::Error::invalid(format!(
                "{group}: not a command of this kind\n{USAGE}"
            )));
        }
    };
    if keep.is_some() {
        return Err(villa::Error::invalid("--keep goes with records resolve"));
    }
    if dry_run || ledgers || root.is_some() {
        return Err(villa::Error::invalid(
            "--dry-run, --ledgers and --root go with records adopt",
        ));
    }
    if agent.is_some() {
        return Err(villa::Error::invalid(
            "--agent goes with records claim and records edited",
        ));
    }
    if let Some((name, _)) = opts.first() {
        return Err(villa::Error::invalid(format!(
            "--{name} does not go with this command"
        )));
    }
    if history {
        return Err(villa::Error::invalid("--history goes with task show"));
    }
    if open && !matches!(sub, Sub::CardList { .. }) {
        return Err(villa::Error::invalid("--open goes with card list"));
    }
    Ok(DoorCommand { sub, json })
}

/// How a command reaches the hub: one method call, its answer or the hub's error.
pub type Hub<'a> = dyn FnMut(&str, Value) -> villa::Result<Value> + 'a;

const CARDS: &str = "select id, kind, state, title, job, task from card";

/// The method and params of a read-only `graph/sql` over the hub's store.
fn sql(text: &str, params: Value) -> (&'static str, Value) {
    ("graph/sql", json!({"sql": text, "params": params}))
}

/// The answer of a paged read through HUB, every page: the lists named in LISTS of each later page are added to the first
/// page's, and the answer has no `next` and no `remaining` left. A read that is not paged answers as it is.
fn all_pages(
    hub: &mut Hub<'_>,
    method: &str,
    mut params: Value,
    lists: &[&str],
) -> villa::Result<Value> {
    let mut whole = hub(method, params.clone())?;
    while let Some(next) = whole["next"].as_str().map(str::to_owned) {
        params["cursor"] = json!(next);
        let page = hub(method, params.clone())?;
        for l in lists {
            if let Some(more) = page[*l].as_array().cloned()
                && let Some(have) = whole[*l].as_array_mut()
            {
                have.extend(more);
            }
        }
        match page.get("next") {
            Some(n) => whole["next"] = n.clone(),
            None => {
                if let Some(o) = whole.as_object_mut() {
                    o.remove("next");
                }
            }
        }
    }
    if let Some(o) = whole.as_object_mut() {
        o.remove("remaining");
    }
    Ok(whole)
}

/// Runs the command through HUB: its text, its last answer, and whether it did what was asked.
pub fn execute(sub: &Sub, hub: &mut Hub<'_>) -> villa::Result<(String, Value, bool)> {
    match sub {
        Sub::CardList { open } => {
            let text = format!(
                "{CARDS}{} order by id desc",
                if *open { " where state = 'open'" } else { "" }
            );
            let (m, p) = sql(&text, json!([]));
            let a = all_pages(hub, m, p, &["rows"])?;
            let mut out = String::new();
            // the hub tells the user, and no agent, the commands that the rows keep none of
            let private = a["rows"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|r| r[3].as_str().is_some_and(|t| t.ends_with(PRIVATE_COMMAND)));
            let held = match private {
                true => hub("cards/hidden", json!({})).unwrap_or(Value::Null),
                false => Value::Null,
            };
            for r in a["rows"].as_array().into_iter().flatten() {
                let command = held["cards"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|c| c["card"].as_i64() == r[0].as_i64())
                    .and_then(|c| c["command"].as_str());
                let cell = |i: usize| match &r[i] {
                    Value::Null => String::new(),
                    Value::String(s) => match command {
                        Some(c) if i == 3 => s.replace(PRIVATE_COMMAND, c),
                        _ => s.clone(),
                    },
                    other => other.to_string(),
                };
                out.push_str(&format!(
                    "{}  {}  {}  {}\n",
                    cell(0),
                    cell(2),
                    cell(1),
                    cell(3)
                ));
            }
            if out.is_empty() {
                out.push_str("no cards\n");
            }
            Ok((out, a, true))
        }
        Sub::CardSettle { card, choice } => {
            let a = hub("cards/settle", json!({"card": card, "choice": choice}))?;
            let ok = a["settled"] == true;
            let t = if ok {
                format!("card {card}: settled with {choice}\n")
            } else {
                format!("card {card}: not open (nothing happens twice)\n")
            };
            Ok((t, a, ok))
        }
        Sub::MessageSend { to, text } => {
            let a = hub("messages/send", json!({"recipient": to, "text": text}))?;
            Ok(sent(&a))
        }
        Sub::MessageReply { id, text } => {
            let (m, p) = sql("select sender, job from message where id = ?1", json!([id]));
            let row = hub(m, p)?;
            let Some(r) = row["rows"].get(0) else {
                return Err(villa::Error::not_found(format!("no message {id}")));
            };
            let Some(to) = r[0].as_str() else {
                return Err(villa::Error::invalid(format!(
                    "message {id} has no sender to answer"
                )));
            };
            let mut p = json!({"recipient": to, "text": text, "answers": id});
            if let Some(j) = r[1].as_str() {
                p["job"] = json!(j);
            }
            let a = hub("messages/send", p)?;
            Ok(sent(&a))
        }
        Sub::TaskList {
            query,
            status,
            assignee,
            labels,
            project,
            cursor,
        } => {
            let mut p = json!({});
            for (k, v) in [
                ("query", query),
                ("status", status),
                ("assignee", assignee),
                ("project", project),
            ] {
                if let Some(v) = v {
                    p[k] = json!(v);
                }
            }
            if !labels.is_empty() {
                p["labels"] = json!(labels);
            }
            if let Some(c) = cursor {
                p["cursor"] = json!(c);
            }
            let a = hub("tasks/find", p)?;
            Ok((task_rows(&a), a, true))
        }
        Sub::TaskReady {
            labels,
            project,
            limit,
        } => {
            let mut p = json!({});
            if !labels.is_empty() {
                p["labels"] = json!(labels);
            }
            if let Some(v) = project {
                p["project"] = json!(v);
            }
            if let Some(l) = limit {
                p["limit"] = json!(l);
            }
            let a = hub("tasks/ready", p)?;
            Ok((task_rows(&a), a, true))
        }
        Sub::TaskShow { id, history } => {
            let mut include = vec!["links", "notes"];
            if *history {
                include.push("history");
            }
            let a = all_pages(
                hub,
                "graph/entity",
                json!({"id": id, "include": include}),
                &["links", "notes", "history"],
            )?;
            Ok((entity_text(id, &a), a, true))
        }
        Sub::TaskStatus { id, status, reason } => {
            let e = hub("graph/entity", json!({"id": id}))?;
            let Some(ver) = e["entity"]["ver"].as_i64() else {
                return Err(villa::Error::not_found(format!("no task {id}")));
            };
            let a = hub(
                "tasks/write",
                json!({"op": "update", "id": id, "ver": ver, "status": status}),
            )?;
            let done = task_answer(id, status, a);
            // the reason is a note on the task, written after the status took
            match reason {
                Some(r) if done.2 => {
                    hub("tasks/write", json!({"op": "note", "id": id, "note": r}))?;
                    Ok(done)
                }
                _ => Ok(done),
            }
        }
        Sub::TaskApprove { id, gate } => {
            let a = hub("tasks/approve", json!({"task": id, "gate": gate}))?;
            let text = format!(
                "{id}: {gate} approved; stage {}\n",
                a["stage"].as_str().unwrap_or("?")
            );
            Ok((text, a, true))
        }
        Sub::PlanStatus {
            plan,
            task,
            status,
            reason,
        } => {
            let view = all_pages(hub, "plans/get", json!({"plan": plan}), &["tasks"])?;
            let found: Vec<&Value> = view["tasks"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|t| t["number"] == json!(task))
                .collect();
            let t = match found[..] {
                [t] => t,
                [] => {
                    return Err(villa::Error::not_found(format!(
                        "{plan} has no task {task}"
                    )));
                }
                _ => {
                    let ids: Vec<&str> = found.iter().filter_map(|t| t["id"].as_str()).collect();
                    return Err(villa::Error::invalid(format!(
                        "{task} is the number of more than one task of {plan}: {}; give one of their headings \
                         another number",
                        ids.join(" and ")
                    )));
                }
            };
            let mut w = json!({"number": task, "status": status});
            if let Some(r) = reason {
                w["reason"] = json!(r);
            }
            // a task whose steps are all ticked is done in the file: done ticks them, so the two agree
            if status == "done" && t["steps"].as_array().is_some_and(|s| !s.is_empty()) {
                w["steps"] = Value::Array(
                    t["steps"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|s| json!({"done": true, "text": s["text"]}))
                        .collect(),
                );
            }
            let a = hub(
                "plans/write",
                json!({"plan": plan, "base_version": view["version"], "tasks": [w]}),
            )?;
            Ok((format!("{plan} task {task}: {status}\n"), a, true))
        }
        Sub::RecordsStatus { path } => {
            let a = all_pages(
                hub,
                "records/status",
                path.as_ref()
                    .map_or_else(|| json!({}), |p| json!({"path": p})),
                &["views", "skipped"],
            )?;
            let mut out = String::new();
            let mut ok = true;
            for v in a["views"].as_array().into_iter().flatten() {
                let conflicts: Vec<&str> = v["conflicts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                ok &= conflicts.is_empty();
                out.push_str(&format!(
                    "{}  {}{}{}\n",
                    v["path"].as_str().unwrap_or("?"),
                    v["entity"].as_str().unwrap_or("?"),
                    if v["changed"] == true {
                        "  changed"
                    } else {
                        ""
                    },
                    if conflicts.is_empty() {
                        String::new()
                    } else {
                        format!("  conflicts: {}", conflicts.join(", "))
                    }
                ));
            }
            if out.is_empty() {
                out.push_str("no record views\n");
            }
            Ok((out, a, ok))
        }
        Sub::RecordsConflict { id } => {
            let a = hub("records/conflict", json!({"id": id}))?;
            let t = format!(
                "{} ({})\n--- file\n{}\n--- graph\n{}\n",
                a["id"].as_str().unwrap_or(id),
                a["path"].as_str().unwrap_or("?"),
                a["file"].as_str().unwrap_or(""),
                a["graph"].as_str().unwrap_or("")
            );
            Ok((t, a, true))
        }
        Sub::RecordsResolve { id, keep } => {
            let a = hub("records/resolve", json!({"id": id, "keep": keep}))?;
            let t = format!(
                "{}: kept the {keep} version ({})\n",
                a["id"].as_str().unwrap_or(id),
                a["path"].as_str().unwrap_or("?")
            );
            Ok((t, a, true))
        }
        Sub::RecordsAdopt {
            root,
            paths,
            dry_run,
            ledgers,
        } => {
            let mut params = json!({"root": root, "paths": paths, "dry_run": dry_run});
            if *ledgers {
                params["ledgers"] = json!(true);
            }
            let a = hub("records/adopt", params)?;
            let mut out = String::new();
            for f in a["adopted"].as_array().into_iter().flatten() {
                let keys: Vec<&str> = f["not_kept"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                let lost = if keys.is_empty() {
                    String::new()
                } else {
                    format!("; not kept: {}", keys.join(", "))
                };
                out.push_str(&format!(
                    "{}{}  {} pieces{lost}\n",
                    if *dry_run { "would adopt " } else { "adopted " },
                    f["path"].as_str().unwrap_or("?"),
                    f["pieces"]
                ));
                for key in ["created", "updated", "retired"] {
                    let ids: Vec<&str> = f[key]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .collect();
                    if !ids.is_empty() {
                        out.push_str(&format!("  {key}: {}\n", ids.join(", ")));
                    }
                }
            }
            let problems: Vec<&Value> = a["problems"].as_array().into_iter().flatten().collect();
            for p in &problems {
                out.push_str(&format!(
                    "{}:{}: {}{}\n",
                    p["file"].as_str().unwrap_or("?"),
                    p["line"],
                    p["task"]
                        .as_str()
                        .map(|t| format!("task {t}: "))
                        .unwrap_or_default(),
                    p["message"].as_str().unwrap_or("")
                ));
            }
            Ok((out, a.clone(), problems.is_empty()))
        }
        Sub::RecordsMirrors => {
            let a = hub("records/mirrors", json!({}))?;
            let mut out = String::new();
            for v in a["mirrors"].as_array().into_iter().flatten() {
                let state = match v["reason"].as_str() {
                    Some(r) => format!("{} ({r})", v["state"].as_str().unwrap_or("?")),
                    None => v["state"].as_str().unwrap_or("?").to_owned(),
                };
                out.push_str(&format!(
                    "{}  {state}  {}\n",
                    v["path"].as_str().unwrap_or("?"),
                    v["entity"].as_str().unwrap_or("-")
                ));
            }
            if out.is_empty() {
                out.push_str("no mirrors\n");
            }
            Ok((out, a, true))
        }
        Sub::RecordsClaim {
            paths,
            agent,
            release,
        } => {
            let mut p = json!({"paths": paths});
            if let Some(a) = agent {
                p["agent"] = json!(a);
            }
            let (method, did) = if *release {
                ("records/release", "released")
            } else {
                ("records/claim", "claimed")
            };
            let a = hub(method, p)?;
            Ok((format!("{did} {} mirrors\n", a["mirrors"]), a, true))
        }
        Sub::RecordsEdited {
            paths,
            tool,
            agent,
            note,
        } => {
            let mut p = json!({"paths": paths, "tool": tool});
            if let Some(a) = agent {
                p["agent"] = json!(a);
            }
            if let Some(n) = note {
                p["note"] = json!(n);
            }
            let a = hub("records/edited", p)?;
            Ok((format!("reported {} files\n", a["touched"]), a, true))
        }
        Sub::QueueList { cursor } => {
            let p = match cursor {
                Some(c) => json!({"cursor": c}),
                None => json!({}),
            };
            let a = hub("queue/list", p)?;
            let mut out = String::new();
            for m in a["merges"].as_array().into_iter().flatten() {
                let word = |k: &str| m[k].as_str().unwrap_or("");
                let list = |k: &str| {
                    m[k].as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(",")
                };
                out.push_str(&format!(
                    "{}  {}  {}  {} → {}  {}",
                    m["position"],
                    word("state"),
                    word("id"),
                    word("branch"),
                    word("target"),
                    word("head")
                ));
                for (k, label) in [("tasks", "tasks"), ("waits_for", "waits for")] {
                    let l = list(k);
                    if !l.is_empty() {
                        out.push_str(&format!("  {label} {l}"));
                    }
                }
                if let Some(r) = m["reason"].as_str() {
                    out.push_str(&format!("  ({r})"));
                }
                out.push('\n');
            }
            if out.is_empty() {
                out.push_str("the merge queue is empty\n");
            }
            if let Some(next) = a["next"].as_str() {
                out.push_str(&format!("older merges: queue list --cursor {next}\n"));
            }
            Ok((out, a, true))
        }
        Sub::QueueAdd {
            repo,
            branch,
            head,
            target,
            tasks,
            waits_for,
        } => {
            let a = hub(
                "queue/write",
                json!({"op": "add", "repo": repo, "branch": branch, "head": head, "target": target,
                       "tasks": tasks, "waits_for": waits_for}),
            )?;
            let t = format!(
                "queued {} ({branch} into {target})\n",
                a["id"].as_str().unwrap_or("?")
            );
            Ok((t, a, true))
        }
        Sub::QueueOrder { id, position } => {
            let a = hub(
                "queue/write",
                json!({"op": "order", "id": id, "position": position}),
            )?;
            Ok((format!("{id}: position {position}\n"), a, true))
        }
        Sub::QueueRefuse { id, reason } => {
            let a = hub(
                "queue/write",
                json!({"op": "refuse", "id": id, "reason": reason}),
            )?;
            Ok((format!("{id}: refused ({reason})\n"), a, true))
        }
        Sub::LaneList { plan } => {
            let a = hub(
                "lanes/list",
                plan.as_ref()
                    .map_or_else(|| json!({}), |p| json!({"plan": p})),
            )?;
            let mut out = String::new();
            for l in a["lanes"].as_array().into_iter().flatten() {
                let word = |k: &str| l[k].as_str().unwrap_or("");
                out.push_str(&format!(
                    "{}  {}  {}  {}  {}  {}",
                    word("id"),
                    word("name"),
                    word("state"),
                    word("branch"),
                    word("worktree"),
                    l["head"].as_str().unwrap_or("-")
                ));
                if let Some(n) = l["uncommitted"].as_u64().filter(|n| *n > 0) {
                    out.push_str(&format!("  +{n} uncommitted"));
                }
                if let Some(s) = l["next_step"].as_str() {
                    out.push_str(&format!("  next: {s}"));
                }
                out.push('\n');
            }
            if out.is_empty() {
                out.push_str("no lanes\n");
            }
            Ok((out, a, true))
        }
        Sub::LaneBrief { lane } => {
            let a = hub("lanes/brief", json!({"lane": lane}))?;
            let mut t = a["brief"].as_str().unwrap_or("").to_owned();
            if !t.ends_with('\n') {
                t.push('\n');
            }
            Ok((t, a, true))
        }
        Sub::FlakeList => {
            let a = hub("flakes/list", json!({}))?;
            let mut out = String::new();
            for f in a["flakes"].as_array().into_iter().flatten() {
                let word = |k: &str| f[k].as_str().unwrap_or("");
                out.push_str(&format!(
                    "{}  {}  {}x  {}  last {}",
                    word("state"),
                    word("test"),
                    f["count"],
                    f["owner"].as_str().unwrap_or("no owner"),
                    word("last_run")
                ));
                if let Some(c) = f["commit"].as_str() {
                    out.push_str(&format!("  fixed at {c}, {} green", f["greens"]));
                }
                if let Some(r) = f["reason"].as_str() {
                    out.push_str(&format!("  won't fix: {r}"));
                }
                out.push('\n');
            }
            if out.is_empty() {
                out.push_str("no flakes\n");
            }
            Ok((out, a, true))
        }
        Sub::DecisionAccept { decision } => {
            let a = hub(
                "decisions/accept",
                json!({"decision": decision.to_string()}),
            )?;
            Ok((
                format!("decision {decision}: accepted (current)\n"),
                a,
                true,
            ))
        }
        Sub::FlakeOwn { test, owner } => {
            let a = hub(
                "flakes/write",
                json!({"op": "own", "test": test, "owner": owner}),
            )?;
            Ok((format!("{test}: owned by {owner}\n"), a, true))
        }
        Sub::FlakeFixed { test, commit } => {
            let a = hub(
                "flakes/write",
                json!({"op": "fixed", "test": test, "commit": commit}),
            )?;
            Ok((format!("{test}: fixed at {commit}\n"), a, true))
        }
        Sub::FlakeWontfix { test, reason } => {
            let a = hub(
                "flakes/write",
                json!({"op": "wontfix", "test": test, "reason": reason}),
            )?;
            Ok((format!("{test}: won't fix ({reason})\n"), a, true))
        }
        Sub::MemoryList { candidates } => {
            let a = all_pages(
                hub,
                "memory/read",
                json!({"op": "list", "candidates": candidates}),
                &["rows"],
            )?;
            let mut out = String::new();
            for m in a["rows"].as_array().into_iter().flatten() {
                let word = |k: &str| m[k].as_str().unwrap_or("");
                out.push_str(&format!(
                    "{}  {}  {}  {}  {}\n",
                    m["state"].as_str().unwrap_or(word("status")),
                    word("authority"),
                    word("id"),
                    word("name"),
                    word("description")
                ));
            }
            if out.is_empty() {
                out.push_str(if *candidates {
                    "no candidates waiting\n"
                } else {
                    "no memories\n"
                });
            }
            Ok((out, a, true))
        }
        Sub::MemoryShow { id } => {
            let a = hub("memory/read", json!({"op": "show", "id": id}))?;
            let row = a["rows"].get(0).cloned().unwrap_or(Value::Null);
            let mut text = format!(
                "{}\nstate: {}\nauthority: {}\n\n{}\n",
                row["name"].as_str().unwrap_or(id),
                row["state"].as_str().unwrap_or("?"),
                row["authority"].as_str().unwrap_or("?"),
                row["body"].as_str().unwrap_or("")
            );
            if let Some(w) = row["why"].as_str() {
                text.push_str(&format!("\nWhy: {w}\n"));
            }
            Ok((text, a, true))
        }
        Sub::MemoryForget { id, reason } => {
            let a = hub(
                "memory/write",
                json!({"op": "forget", "id": id, "reason": reason}),
            )?;
            Ok((
                format!("{id}: {}\n", a["state"].as_str().unwrap_or("forgotten")),
                a,
                true,
            ))
        }
        Sub::MemoryConfirm { id } => {
            let a = hub("memory/write", json!({"op": "confirm", "id": id}))?;
            Ok((
                format!("{id}: {}\n", a["state"].as_str().unwrap_or("active")),
                a,
                true,
            ))
        }
        Sub::MemoryExport => {
            let a = all_pages(
                hub,
                "memory/read",
                json!({"op": "list", "candidates": false}),
                &["rows"],
            )?;
            let mut out = String::new();
            for m in a["rows"].as_array().into_iter().flatten() {
                if m["state"].as_str() != Some("active") {
                    continue;
                }
                let id = m["id"].as_str().unwrap_or_default();
                let shown = hub("memory/read", json!({"op": "show", "id": id}))?;
                out.push_str(&export_text(&shown["rows"][0]));
            }
            if out.is_empty() {
                out.push_str("no memories\n");
            }
            Ok((out, a, true))
        }
        Sub::MemoryCheck { recall } => {
            let mut p = json!({"op": "check"});
            if let Some(f) = recall {
                p["recall"] = json!(f);
            }
            let a = all_pages(hub, "memory/read", p, &["rows"])?;
            let mut out = String::new();
            for r in a["rows"].as_array().into_iter().flatten() {
                out.push_str(&format!(
                    "{}: {}\n",
                    r["id"].as_str().unwrap_or("?"),
                    r["finding"].as_str().unwrap_or("")
                ));
            }
            if out.is_empty() {
                out.push_str("nothing is stale\n");
            }
            if let Some(r) = a["recall_at_5"].as_f64() {
                out.push_str(&format!("recall@5: {r:.2}\n"));
            }
            Ok((out, a, true))
        }
    }
}

/// One memory as the text of a file (front matter, then the body), for `memory export`.
fn export_text(row: &Value) -> String {
    let word = |k: &str| row[k].as_str().unwrap_or("");
    format!(
        "<!-- file: {name}.md -->\n---\nname: {name}\ndescription: {desc}\nmetadata:\n  type: {kind}\n---\n{body}\n\n",
        name = word("name"),
        desc = json!(word("description")),
        kind = word("type"),
        body = word("body").trim_end(),
    )
}

fn sent(a: &Value) -> (String, Value, bool) {
    if a["held"] == true {
        let t = "held: the decision log moved on; read what changed and send again\n".to_owned();
        (t, a.clone(), false)
    } else {
        let t = format!(
            "message {} {}\n",
            a["id"],
            a["state"].as_str().unwrap_or("sent")
        );
        (t, a.clone(), true)
    }
}

/// A page of tasks as lines `ID  STATUS  TITLE  @ASSIGNEE`, and where the next page starts.
fn task_rows(a: &Value) -> String {
    let mut out = String::new();
    for t in a["tasks"].as_array().into_iter().flatten() {
        let word = |k: &str| t[k].as_str().unwrap_or("");
        out.push_str(&format!(
            "{}  {}  {}",
            word("id"),
            word("status"),
            word("title")
        ));
        if let Some(who) = t["assignee"].as_str() {
            out.push_str(&format!("  @{who}"));
        }
        out.push('\n');
    }
    if out.is_empty() {
        out.push_str("no tasks\n");
    }
    if let Some(c) = a["next"].as_str() {
        out.push_str(&format!("more: --cursor {c}\n"));
    }
    out
}

/// One entity as text: its header, body, links, notes and history, each of the last three one JSON line an item.
fn entity_text(id: &str, a: &Value) -> String {
    let e = &a["entity"];
    let word = |k: &str| e[k].as_str().unwrap_or("");
    let mut out = format!(
        "{}  {}  {}  {}\n",
        e["id"].as_str().unwrap_or(id),
        word("kind"),
        word("status"),
        word("title")
    );
    out.push_str(&format!(
        "project {}  ver {}\n",
        word("project"),
        e["ver"].as_i64().unwrap_or(0)
    ));
    if let Some(b) = e["body"].as_str().filter(|b| !b.is_empty()) {
        out.push_str(&format!("{b}\n"));
    }
    for name in ["links", "notes", "history"] {
        if let Some(items) = a[name].as_array().filter(|i| !i.is_empty()) {
            out.push_str(&format!("{name}:\n"));
            for i in items {
                out.push_str(&format!("  {i}\n"));
            }
        }
    }
    out
}

fn task_answer(id: &str, status: &str, a: Value) -> (String, Value, bool) {
    if a.get("conflict").is_some() {
        let t = format!("{id}: changed since it was read; run the command again\n");
        return (t, a, false);
    }
    if let Some(c) = a["proposed"]["card"].as_u64() {
        let t =
            format!("{id}: a close card ({c}) was raised instead; settle it with `card settle`\n");
        return (t, a, false);
    }
    (format!("{id}: {status}\n"), a, true)
}

/// `card|message|task|plan|records …`: the exit code.
pub fn run(b: &saman::Blocking, env: &Env, cmd: DoorCommand) -> i32 {
    let hub = crate::supervise::ensure_quiet(b, env, ENSURE_TIMEOUT);
    if hub != 0 {
        return hub;
    }
    let mut client = match Client::user(b, env, Duration::from_secs(5)) {
        Ok(c) => c,
        Err(e) => {
            annall::err_line(&format!("drgnx: {e}"));
            return 1;
        }
    };
    let mut call = |m: &str, p: Value| client.call(m, p, CALL);
    match execute(&cmd.sub, &mut call) {
        Ok((text, answer, ok)) => {
            if cmd.json {
                annall::out_line(&answer.to_string());
            } else {
                annall::out_text(&text);
            }
            i32::from(!ok)
        }
        Err(e) => {
            annall::err_line(&format!("drgnx: {e}"));
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(group: &str, args: &[&str]) -> villa::Result<DoorCommand> {
        parse(group, args.iter().map(OsString::from))
    }

    type Calls = Vec<(String, Value)>;
    type Done = villa::Result<(String, Value, bool)>;

    /// SUB run against a hub that records the calls and answers from ANSWERS in order (an `Err` text is the hub's
    /// refusal, as the client hands it over).
    fn run_fake(sub: &Sub, mut answers: Vec<Result<Value, String>>) -> (Done, Calls) {
        let mut seen = Calls::new();
        answers.reverse();
        let r = {
            let mut hub = |m: &str, p: Value| {
                seen.push((m.to_owned(), p));
                answers
                    .pop()
                    .expect("one answer per call")
                    .map_err(villa::Error::refused)
            };
            execute(sub, &mut hub)
        };
        (r, seen)
    }

    #[test]
    fn memory_export_prints_every_active_memory_and_writes_nothing() {
        let c = p("memory", &["export"]).unwrap();
        assert_eq!(c.sub, Sub::MemoryExport);
        let (r, seen) = run_fake(
            &c.sub,
            vec![
                Ok(json!({"rows": [
                    {"id": "memory:a", "state": "active", "name": "a"},
                    {"id": "memory:b", "state": "invalid", "name": "b"},
                ]})),
                Ok(
                    json!({"rows": [{"name": "a", "type": "feedback", "description": "say \"hi\"", "body": "Body.\n"}]}),
                ),
            ],
        );
        let (text, _, ok) = r.unwrap();
        assert!(ok);
        assert!(
            text.contains(
                "name: a\ndescription: \"say \\\"hi\\\"\"\nmetadata:\n  type: feedback\n---\nBody."
            ),
            "{text}"
        );
        assert!(!text.contains("name: b"), "{text}");
        let methods: Vec<&str> = seen.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(methods, ["memory/read", "memory/read"], "reads only");
    }

    #[test]
    fn queue_commands_call_the_hubs_methods() {
        let c = p(
            "queue",
            &[
                "add",
                "task/a",
                "abc",
                "rel/0.1.0",
                "--task",
                "task:x",
                "--waits-for",
                "merge:1",
                "--repo",
                "/w/repo",
            ],
        )
        .unwrap();
        let (r, seen) = run_fake(&c.sub, vec![Ok(json!({"id": "merge:2"}))]);
        assert_eq!(
            seen,
            [(
                "queue/write".into(),
                json!({"op": "add", "repo": "/w/repo", "branch": "task/a", "head": "abc", "target": "rel/0.1.0",
                       "tasks": ["task:x"], "waits_for": ["merge:1"]})
            )]
        );
        assert!(r.unwrap().0.contains("queued merge:2"));
        let c = p("queue", &["list", "--cursor", "9:2"]).unwrap();
        let (_, seen) = run_fake(&c.sub, vec![Ok(json!({"merges": []}))]);
        assert_eq!(seen, [("queue/list".into(), json!({"cursor": "9:2"}))]);
        let c = p("queue", &["list"]).unwrap();
        let row = json!({"id": "merge:2", "branch": "task/a", "head": "abc", "target": "rel/0.1.0",
                         "state": "queued", "position": 1, "tasks": ["task:x"], "waits_for": []});
        let (r, seen) = run_fake(&c.sub, vec![Ok(json!({"merges": [row]}))]);
        assert_eq!(seen, [("queue/list".into(), json!({}))]);
        let text = r.unwrap().0;
        assert!(
            text.contains("1  queued  merge:2  task/a → rel/0.1.0  abc  tasks task:x"),
            "{text}"
        );
        let c = p("queue", &["order", "merge:2", "1"]).unwrap();
        let (_, seen) = run_fake(&c.sub, vec![Ok(json!({"id": "merge:2"}))]);
        assert_eq!(
            seen[0].1,
            json!({"op": "order", "id": "merge:2", "position": 1})
        );
        let c = p("queue", &["refuse", "merge:2", "conflicts"]).unwrap();
        let (_, seen) = run_fake(&c.sub, vec![Ok(json!({"id": "merge:2"}))]);
        assert_eq!(
            seen[0].1,
            json!({"op": "refuse", "id": "merge:2", "reason": "conflicts"})
        );
        assert!(p("queue", &["order", "merge:2", "first"]).is_err());
        assert!(p("records", &["views", "--task", "x"]).is_err());
    }

    #[test]
    fn records_adopt_ledgers_asks_the_hub_for_ledgers() {
        let c = p(
            "records",
            &[
                "adopt",
                "/o/docs/plans/a.ledger.md",
                "--root",
                "/o",
                "--ledgers",
            ],
        )
        .unwrap();
        let (_, seen) = run_fake(
            &c.sub,
            vec![Ok(json!({"dry_run": false, "adopted": [], "problems": []}))],
        );
        assert_eq!(
            seen[0].1,
            json!({"root": "/o", "paths": ["/o/docs/plans/a.ledger.md"], "dry_run": false, "ledgers": true})
        );
        assert!(p("records", &["views", "--ledgers"]).is_err());
    }

    #[test]
    fn records_adopt_mirrors_claim_and_release_call_the_hubs_methods() {
        let c = p(
            "records",
            &["adopt", "/o/docs/plans/a.md", "--root", "/o", "--dry-run"],
        )
        .unwrap();
        let problem =
            json!({"file": "/o/docs/plans/a.md", "task": "3", "line": 9, "message": "wibble"});
        let (r, seen) = run_fake(
            &c.sub,
            vec![Ok(json!({
                "dry_run": true,
                "adopted": [{"path": "/o/kb/memory/m.md", "pieces": 0, "not_kept": ["scope", "tags"]}],
                "problems": [problem],
            }))],
        );
        assert_eq!(
            seen,
            [(
                "records/adopt".into(),
                json!({"root": "/o", "paths": ["/o/docs/plans/a.md"], "dry_run": true})
            )]
        );
        let (text, _, ok) = r.unwrap();
        // a refused file exits non-zero and is named with its task, line and word
        assert!(!ok);
        assert!(
            text.contains("/o/docs/plans/a.md:9: task 3: wibble"),
            "{text}"
        );
        assert!(
            text.contains("/o/kb/memory/m.md  0 pieces; not kept: scope, tags\n"),
            "{text}"
        );
        let c = p(
            "records",
            &["claim", "/o/docs/plans/a.md", "--agent", "ext:claude:1"],
        )
        .unwrap();
        let (r, seen) = run_fake(&c.sub, vec![Ok(json!({"mirrors": 1}))]);
        assert_eq!(
            seen,
            [(
                "records/claim".into(),
                json!({"paths": ["/o/docs/plans/a.md"], "agent": "ext:claude:1"})
            )]
        );
        assert!(r.unwrap().2);
        // the release after the command names the same agent
        let c = p(
            "records",
            &["release", "/o/docs/plans/a.md", "--agent", "ext:claude:1"],
        )
        .unwrap();
        let (r, seen) = run_fake(&c.sub, vec![Ok(json!({"mirrors": 1}))]);
        assert_eq!(
            seen,
            [(
                "records/release".into(),
                json!({"paths": ["/o/docs/plans/a.md"], "agent": "ext:claude:1"})
            )]
        );
        assert!(r.unwrap().0.contains("released 1 mirrors"));
        // the session's end: no path, every claim of the agent; it must name the agent
        let c = p("records", &["release", "--agent", "ext:claude:1"]).unwrap();
        let (_, seen) = run_fake(&c.sub, vec![Ok(json!({"mirrors": 2}))]);
        assert_eq!(
            seen,
            [(
                "records/release".into(),
                json!({"paths": [], "agent": "ext:claude:1"})
            )]
        );
        assert!(p("records", &["release"]).is_err());
        assert_eq!(p("records", &["mirrors"]).unwrap().sub, Sub::RecordsMirrors);
        let (r, seen) = run_fake(
            &Sub::RecordsMirrors,
            vec![Ok(json!({"mirrors": [
                {"path": "/o/docs/plans/a.md", "entity": "plan:rec-a", "state": "held", "reason": "agent-wrote"},
                {"path": "/o/docs/plans/b.md", "entity": "plan:rec-b", "state": "clean"}]}))],
        );
        assert_eq!(seen, [("records/mirrors".into(), json!({}))]);
        let text = r.unwrap().0;
        assert!(
            text.contains("/o/docs/plans/a.md  held (agent-wrote)  plan:rec-a"),
            "{text}"
        );
        assert!(
            text.contains("/o/docs/plans/b.md  clean  plan:rec-b"),
            "{text}"
        );
        assert!(p("records", &["status", "--dry-run"]).is_err());
        assert!(p("records", &["adopt"]).is_err());
    }

    /// [work tracking §5.7] `records edited` reports the files and the tool (with the agent and a rule note when
    /// given) through `records/edited`; it needs a tool and a file, and `--tool`/`--note` go with it alone.
    #[test]
    fn records_edited_reports_the_tool_and_the_note() {
        let c = p(
            "records",
            &[
                "edited",
                "/o/src/a.rs",
                "--tool",
                "script",
                "--agent",
                "claude:s1",
                "--note",
                "edit source with the Edit tool",
            ],
        )
        .unwrap();
        let (r, seen) = run_fake(&c.sub, vec![Ok(json!({"touched": 1}))]);
        assert_eq!(
            seen,
            [(
                "records/edited".into(),
                json!({"paths": ["/o/src/a.rs"], "tool": "script", "agent": "claude:s1",
                       "note": "edit source with the Edit tool"})
            )]
        );
        assert!(r.unwrap().2);
        assert!(p("records", &["edited", "/o/a.rs"]).is_err());
        assert!(p("records", &["edited", "--tool", "edit"]).is_err());
        assert!(p("records", &["views", "--tool", "edit"]).is_err());
        assert!(p("records", &["views", "--note", "x"]).is_err());
    }

    #[test]
    fn decision_accept_calls_the_hubs_method_and_takes_one_number() {
        let c = p("decision", &["accept", "3"]).unwrap();
        let (r, seen) = run_fake(
            &c.sub,
            vec![Ok(json!({"decision": "decision:3", "status": "current"}))],
        );
        assert_eq!(
            seen,
            [("decisions/accept".into(), json!({"decision": "3"}))]
        );
        assert!(r.unwrap().2);
        for bad in [
            &["accept"][..],
            &["accept", "x"],
            &["accept", "3", "4"],
            &["list"],
        ] {
            assert!(p("decision", bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn card_and_message_commands_call_the_hubs_methods() {
        let c = p("card", &["settle", "7", "yes"]).unwrap();
        let (r, seen) = run_fake(&c.sub, vec![Ok(json!({"settled": true}))]);
        assert_eq!(
            seen,
            [("cards/settle".into(), json!({"card": 7, "choice": "yes"}))]
        );
        assert!(r.unwrap().2);
        // a card that was not open exits non-zero
        let (r, _) = run_fake(&c.sub, vec![Ok(json!({"settled": false}))]);
        assert!(!r.unwrap().2);
        // the method's own refusal is the command's error, whole
        let (r, _) = run_fake(&c.sub, vec![Err("invalid-params: unknown choice".into())]);
        assert_eq!(r.unwrap_err().to_string(), "invalid-params: unknown choice");
        let l = p("card", &["list", "--open", "--json"]).unwrap();
        assert!(l.json);
        let (r, seen) = run_fake(
            &l.sub,
            vec![Ok(
                json!({"rows": [[3, "ask", "open", "which?", null, null]]}),
            )],
        );
        assert_eq!(seen[0].0, "graph/sql");
        assert!(
            seen[0].1["sql"]
                .as_str()
                .unwrap()
                .contains("state = 'open'")
        );
        assert_eq!(r.unwrap().0, "3  open  ask  which?\n");
        let (r, _) = run_fake(
            &Sub::CardList { open: false },
            vec![Ok(json!({"rows": []}))],
        );
        assert_eq!(r.unwrap().0, "no cards\n");
        let m = p("message", &["send", "agent:s-1", "go on"]).unwrap();
        let (r, seen) = run_fake(
            &m.sub,
            vec![Ok(json!({"ok": true, "id": 4, "state": "queued"}))],
        );
        assert_eq!(
            seen,
            [(
                "messages/send".into(),
                json!({"recipient": "agent:s-1", "text": "go on"})
            )]
        );
        assert!(r.unwrap().2);
        let (r, _) = run_fake(&m.sub, vec![Ok(json!({"held": true, "version": 3}))]);
        assert!(!r.unwrap().2);
        // a reply goes to the question's sender, naming the question
        let rp = p("message", &["reply", "9", "yes"]).unwrap();
        let (r, seen) = run_fake(
            &rp.sub,
            vec![
                Ok(json!({"rows": [["agent:s-2", "job-1"]]})),
                Ok(json!({"ok": true, "id": 10, "state": "queued"})),
            ],
        );
        assert!(r.unwrap().2);
        assert_eq!(
            seen[1],
            (
                "messages/send".into(),
                json!({"recipient": "agent:s-2", "text": "yes", "answers": 9, "job": "job-1"})
            )
        );
        let (r, _) = run_fake(&rp.sub, vec![Ok(json!({"rows": []}))]);
        assert_eq!(r.unwrap_err().to_string(), "no message 9");
    }

    #[test]
    fn records_commands_call_the_hubs_methods() {
        let st = p("records", &["status"]).unwrap();
        let (r, seen) = run_fake(
            &st.sub,
            vec![Ok(json!({"views": [
                {"path": "/w/a.md", "entity": "plan:a-1", "changed": true, "conflicts": []},
                {"path": "/w/b.md", "entity": "spec:b-1", "changed": false, "conflicts": ["spec:b-1"]}]}))],
        );
        assert_eq!(seen, [("records/status".into(), json!({}))]);
        let (t, _, ok) = r.unwrap();
        // a conflicted view is not a clean status
        assert!(
            !ok && t.contains("/w/a.md  plan:a-1  changed") && t.contains("conflicts: spec:b-1"),
            "{t}"
        );
        let one = p("records", &["status", "/w/a.md"]).unwrap();
        let (r, seen) = run_fake(&one.sub, vec![Ok(json!({"views": []}))]);
        assert_eq!(
            seen,
            [("records/status".into(), json!({"path": "/w/a.md"}))]
        );
        assert_eq!(r.unwrap().0, "no record views\n");
        let c = p("records", &["conflict", "spec:b-1"]).unwrap();
        let (r, seen) = run_fake(
            &c.sub,
            vec![Ok(
                json!({"id": "spec:b-1", "path": "/w/b.md", "file": "F", "graph": "G", "at": 1.0}),
            )],
        );
        assert_eq!(
            seen,
            [("records/conflict".into(), json!({"id": "spec:b-1"}))]
        );
        let t = r.unwrap().0;
        assert!(t.contains("--- file\nF\n--- graph\nG"), "{t}");
        for keep in ["file", "graph"] {
            let r = p(
                "records",
                &["resolve", "spec:b-1", "--keep", keep, "--json"],
            )
            .unwrap();
            assert!(r.json);
            let (res, seen) = run_fake(
                &r.sub,
                vec![Ok(
                    json!({"id": "spec:b-1", "keep": keep, "path": "/w/b.md"}),
                )],
            );
            assert_eq!(
                seen,
                [(
                    "records/resolve".into(),
                    json!({"id": "spec:b-1", "keep": keep})
                )]
            );
            assert!(res.unwrap().2);
        }
        let (r, _) = run_fake(
            &Sub::RecordsResolve {
                id: "x".into(),
                keep: "file".into(),
            },
            vec![Err("not-allowed: no such conflict".into())],
        );
        assert_eq!(r.unwrap_err().to_string(), "not-allowed: no such conflict");
        for bad in [
            &["resolve", "spec:b-1"][..],
            &["resolve", "spec:b-1", "--keep", "both"],
            &["conflict"],
            &["status", "a", "b"],
        ] {
            assert!(p("records", bad).is_err(), "{bad:?} should not parse");
        }
        assert!(p("task", &["status", "task:a", "done", "--keep", "file"]).is_err());
    }

    #[test]
    fn task_and_plan_status_go_through_the_hubs_writes() {
        let t = p("task", &["status", "task:aa-00001", "dropped"]).unwrap();
        let (r, seen) = run_fake(
            &t.sub,
            vec![
                Ok(json!({"entity": {"ver": 5}})),
                Ok(json!({"id": "task:aa-00001", "title": "x", "ver": 6})),
            ],
        );
        assert!(r.unwrap().2);
        assert_eq!(
            seen[0],
            ("graph/entity".into(), json!({"id": "task:aa-00001"}))
        );
        assert_eq!(
            seen[1],
            (
                "tasks/write".into(),
                json!({"op": "update", "id": "task:aa-00001", "ver": 5, "status": "dropped"})
            )
        );
        // a conflict, and a close card, are not success
        let (r, _) = run_fake(
            &t.sub,
            vec![
                Ok(json!({"entity": {"ver": 5}})),
                Ok(json!({"conflict": {"ver": 7}})),
            ],
        );
        assert!(!r.unwrap().2);
        let (r, _) = run_fake(
            &t.sub,
            vec![
                Ok(json!({"entity": {"ver": 5}})),
                Ok(json!({"proposed": {"card": 3}})),
            ],
        );
        assert!(!r.unwrap().2);
        // the hub's refusal of a task that comes from a file reaches the user whole
        let (r, _) = run_fake(
            &t.sub,
            vec![
                Ok(json!({"entity": {"ver": 5}})),
                Err("not-allowed: this comes from /w/p.md; add a note".into()),
            ],
        );
        assert!(
            r.unwrap_err()
                .to_string()
                .contains("this comes from /w/p.md")
        );
        let (r, _) = run_fake(&t.sub, vec![Ok(json!({"entity": null}))]);
        assert_eq!(r.unwrap_err().to_string(), "no task task:aa-00001");

        // done ticks every step; another status leaves the steps as they are
        let view = json!({"version": 12, "tasks": [
            {"number": "1", "steps": [{"done": false, "text": "a"}, {"done": true, "text": "b"}]}]});
        let d = p("plan", &["status", "plan:aa-1", "1", "done"]).unwrap();
        let (r, seen) = run_fake(
            &d.sub,
            vec![Ok(view.clone()), Ok(json!({"plan": "plan:aa-1"}))],
        );
        assert!(r.unwrap().2);
        assert_eq!(seen[0], ("plans/get".into(), json!({"plan": "plan:aa-1"})));
        assert_eq!(
            seen[1],
            (
                "plans/write".into(),
                json!({"plan": "plan:aa-1", "base_version": 12, "tasks": [
                    {"number": "1", "status": "done",
                     "steps": [{"done": true, "text": "a"}, {"done": true, "text": "b"}]}]})
            )
        );
        let o = p("plan", &["status", "plan:aa-1", "1", "blocked"]).unwrap();
        let (_, seen) = run_fake(&o.sub, vec![Ok(view.clone()), Ok(json!({}))]);
        assert_eq!(
            seen[1].1["tasks"],
            json!([{"number": "1", "status": "blocked"}])
        );
        let (r, _) = run_fake(&o.sub, vec![Ok(json!({"version": 1, "tasks": []}))]);
        assert_eq!(r.unwrap_err().to_string(), "plan:aa-1 has no task 1");
    }

    #[test]
    fn a_number_two_tasks_of_a_plan_have_is_refused_with_both_ids() {
        let d = p("plan", &["status", "plan:aa-1", "1", "done"]).unwrap();
        let view = json!({"version": 3, "tasks": [
            {"id": "task:aa-2", "number": "1", "steps": []},
            {"id": "task:aa-3", "number": "1", "steps": []}]});
        let (r, seen) = run_fake(&d.sub, vec![Ok(view), Ok(json!({}))]);
        let e = r.map(|x| x.0).unwrap_err().to_string();
        assert!(e.contains("task:aa-2") && e.contains("task:aa-3"), "{e}");
        assert_eq!(seen.len(), 1, "nothing is written: {seen:?}");
    }

    #[test]
    fn plan_status_carries_its_reason_to_plans_write() {
        let c = p(
            "plan",
            &["status", "plan:aa-1", "2", "parked", "--reason", "after B1"],
        )
        .unwrap();
        let view = json!({"version": 3, "tasks": [{"number": "2", "steps": []}]});
        let (r, seen) = run_fake(&c.sub, vec![Ok(view), Ok(json!({"plan": "plan:aa-1"}))]);
        assert!(r.unwrap().2);
        assert_eq!(
            seen[1].1,
            json!({"plan": "plan:aa-1", "base_version": 3, "tasks": [
                {"number": "2", "status": "parked", "reason": "after B1"}]})
        );
        // a tracker task keeps it as a note, written after the status
        let t = p("task", &["status", "task:aa-1", "parked", "--reason", "x"]).unwrap();
        let (r, seen) = run_fake(
            &t.sub,
            vec![
                Ok(json!({"entity": {"ver": 2}})),
                Ok(json!({"id": "task:aa-1"})),
                Ok(json!({})),
            ],
        );
        assert!(r.unwrap().2);
        assert_eq!(
            seen[2],
            (
                "tasks/write".into(),
                json!({"op": "note", "id": "task:aa-1", "note": "x"})
            )
        );
    }

    #[test]
    fn task_readers_call_the_hubs_methods() {
        // list: only what was asked goes to tasks/find
        let l = p(
            "task",
            &[
                "list", "--query", "doors", "--status", "open", "--label", "a", "--label", "b",
                "--cursor", "7b7d",
            ],
        )
        .unwrap();
        let page = json!({"tasks": [
            {"id": "task:aa-1", "title": "first", "status": "open", "assignee": "agent:s-1"},
            {"id": "task:aa-2", "title": "second", "status": "open", "assignee": null}],
            "next": "ab12"});
        let (r, seen) = run_fake(&l.sub, vec![Ok(page)]);
        assert_eq!(
            seen,
            [(
                "tasks/find".into(),
                json!({"query": "doors", "status": "open", "labels": ["a", "b"], "cursor": "7b7d"})
            )]
        );
        let (t, _, ok) = r.unwrap();
        assert_eq!(
            t,
            "task:aa-1  open  first  @agent:s-1\ntask:aa-2  open  second\nmore: --cursor ab12\n"
        );
        assert!(ok);
        let bare = p("task", &["list"]).unwrap();
        let (r, seen) = run_fake(&bare.sub, vec![Ok(json!({"tasks": []}))]);
        assert_eq!(seen, [("tasks/find".into(), json!({}))]);
        assert_eq!(r.unwrap().0, "no tasks\n");
        // ready
        let rd = p(
            "task",
            &["ready", "--label", "x", "--project", "proj", "--limit", "5"],
        )
        .unwrap();
        let (r, seen) = run_fake(
            &rd.sub,
            vec![Ok(
                json!({"tasks": [{"id": "task:aa-3", "title": "go", "status": "open"}]}),
            )],
        );
        assert_eq!(
            seen,
            [(
                "tasks/ready".into(),
                json!({"labels": ["x"], "project": "proj", "limit": 5})
            )]
        );
        assert_eq!(r.unwrap().0, "task:aa-3  open  go\n");
        // show: the entity with its links and notes; --history asks for the versions too
        let s = p("task", &["show", "task:aa-1"]).unwrap();
        let ent = json!({"entity": {"id": "task:aa-1", "kind": "task", "status": "open", "title": "first",
            "project": "proj", "ver": 3, "body": "do it"},
            "by": {}, "links": [{"kind": "blocks", "src": "task:aa-1", "dst": "task:aa-2"}],
            "notes": [{"text": "hello"}]});
        let (r, seen) = run_fake(&s.sub, vec![Ok(ent.clone())]);
        assert_eq!(
            seen,
            [(
                "graph/entity".into(),
                json!({"id": "task:aa-1", "include": ["links", "notes"]})
            )]
        );
        let (t, _, ok) = r.unwrap();
        assert!(ok);
        for want in [
            "task:aa-1  task  open  first\n",
            "project proj  ver 3\n",
            "do it\n",
            "links:\n  {\"kind\":\"blocks\",\"src\":\"task:aa-1\",\"dst\":\"task:aa-2\"}\n",
            "notes:\n  {\"text\":\"hello\"}\n",
        ] {
            assert!(t.contains(want), "{want:?} in {t:?}");
        }
        let h = p("task", &["show", "task:aa-1", "--history"]).unwrap();
        let (_, seen) = run_fake(&h.sub, vec![Ok(ent)]);
        assert_eq!(seen[0].1["include"], json!(["links", "notes", "history"]));
    }

    #[test]
    fn task_reader_flags_go_with_their_commands() {
        for (g, bad) in [
            ("task", &["ready", "--query", "x"][..]),
            ("task", &["ready", "--limit", "-1"]),
            ("task", &["list", "--history"]),
            ("task", &["show"]),
            ("task", &["show", "a", "b"]),
            ("task", &["status", "t", "done", "--label", "x"]),
            ("card", &["list", "--query", "x"]),
        ] {
            assert!(p(g, bad).is_err(), "{g} {bad:?} should not parse");
        }
    }

    #[test]
    fn bad_lines_are_usage_errors_and_any_status_word_parses() {
        for (g, bad) in [
            ("card", &["settle", "x", "yes"][..]),
            ("card", &["settle", "1"]),
            ("card", &["list", "extra"]),
            ("card", &[]),
            ("message", &["send", "agent:s-1"]),
            ("message", &["reply", "one", "t"]),
            ("task", &["status", "t", "Done"]),
            ("task", &["status", "t", "9done"]),
            ("task", &["status", "t"]),
            ("plan", &["status", "p", "1"]),
            ("task", &["status", "t", "done", "--open"]),
        ] {
            assert!(p(g, bad).is_err(), "{g} {bad:?} should not parse");
        }
        // the status set is the hub's: a word the tracker may gain later parses
        for s in [
            "done",
            "dropped",
            "in-review",
            "accepted",
            "parked",
            "superseded",
        ] {
            assert!(p("task", &["status", "t", s]).is_ok(), "{s}");
        }
    }
}

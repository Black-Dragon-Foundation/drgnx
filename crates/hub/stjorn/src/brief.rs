//! Briefs (Task 22; `docs/guide/agents.md`, "Briefs"): `brief::build(task) -> Brief` from the graph — the plan's
//! section for the task (by its heading, through `saga`), the project's AGENTS.md, the matrix as it applies, the
//! base branch, earlier tasks' reported interfaces, the check, the view path — capped at 16 KiB; an edited brief (a
//! `brief` note, `brief/set`) wins at dispatch.
//!
//! A task is named by its job-task id (`JOB#N`, with or without the `task:` prefix of its entity).  The edited
//! brief is the note `note:brief-<JOB#N>` (label `brief` in its data, an `about` link to the task), so setting it
//! twice replaces it.

use crate::dispatch::Caller;
use crate::host::Host;
use crate::matrix_gate::{ActionCtx, MatrixGate};
use norn::deny::{DenyList, Verdict};
use norn::kept::KeptOut;
use norn::matrix::{Action, Effective, Role, Who};
use norn::recorded::{self, Record};
use norn::store::{CoordError, Tx};
use norn::tracker::tree;
use norn::trust::authored;
use runstav::methods::plans::{Brief, BriefPart, BriefPartText, BriefSet, BriefSetParams, ByTask};
use runstav::wire::{Error, ErrorCode};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use urdr::graph::entity::Home;
use urdr::graph::entity::{self, Origin};

/// What a brief may hold in all.
pub const CAP: usize = 16 * 1024;
/// The project's AGENTS.md is cut here with a pointer (the plan section is the part that gives way to the cap).
const AGENTS_CAP: usize = 6 * 1024;
/// The interfaces of earlier tasks.
const INTERFACES_CAP: usize = 4 * 1024;
/// Room kept for the part headings and the pointer at the cut.
const SLACK: usize = 600;
/// A link's open end (`urdr::graph::schema::SENTINEL`).
const OPEN: i64 = 4_611_686_018_427_387_904;

/// Kept for the agent core's state (briefs are built on demand; nothing is held).
#[derive(Default)]
pub struct Briefs {}

fn err(code: ErrorCode, msg: impl ToString) -> Error {
    Error::new(code, msg.to_string())
}

fn store_err(e: CoordError) -> Error {
    err(ErrorCode::Internal, format!("{e:?}"))
}

/// The job-task id without the entity prefix.
fn bare(task: &str) -> &str {
    task.strip_prefix("task:").unwrap_or(task)
}

fn note_id(task: &str) -> String {
    format!("note:brief-{}", bare(task))
}

fn label_of(p: BriefPart) -> &'static str {
    match p {
        BriefPart::PlanSection => "The task (from the plan)",
        BriefPart::AgentsMd => "The project's AGENTS.md",
        BriefPart::Matrix => "What you may do (the permissions matrix)",
        BriefPart::BaseBranch => "Base branch",
        BriefPart::Interfaces => "Interfaces from earlier tasks",
        BriefPart::Check => "Check to run",
        BriefPart::Gates => "The gates (what the merge checks)",
        BriefPart::Findings => "Recording what you learn",
        BriefPart::ViewPath => "Without drgnx's tools",
    }
}

/// The edited brief of TASK, if the user set one.
pub fn edited(conn: &Tx, task: &str) -> Result<Option<String>, CoordError> {
    let Some(n) = entity::by_id(conn, &note_id(task))? else {
        return Ok(None);
    };
    let labelled = n.data.get("label").and_then(Value::as_str) == Some("brief");
    Ok((n.kind == "note" && n.retired_tx.is_none() && labelled)
        .then_some(n.body)
        .flatten())
}

/// Cut S to at most MAX bytes at the last heading line (a line starting with `#`, never the first line); with none,
/// at the last blank line; with none, at the last char boundary.
fn cut_at_heading(s: &str, max: usize) -> &str {
    let mut end = max.min(s.len());
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    let head = &s[..end];
    if end == s.len() {
        return head;
    }
    let mut at = None;
    let mut pos = 0;
    for line in head.split_inclusive('\n') {
        if pos > 0 && line.starts_with('#') {
            at = Some(pos);
        }
        pos += line.len();
    }
    let at = at.or_else(|| head.rfind("\n\n").filter(|&i| i > 0).map(|i| i + 1));
    &head[..at.unwrap_or(end)]
}

/// The brief's paragraph on conclusions (work-space design §7.2).
pub const FINDINGS: &str = "When you establish a fact that changes what you do next, record it with `work op=note` kind `finding`, naming its sources. When you choose between ways, use `work op=decide`, as before.";

/// The most of S that fits MAX bytes, with a note where it was cut.
fn cut_with_pointer(s: &str, max: usize, pointer: &str) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    let kept = cut_at_heading(s, max).trim_end();
    format!("{kept}\n\n[cut here to fit the brief: {pointer}]")
}

/// The parts, joined, as the brief's text; the plan section is cut at a heading to fit [`CAP`].  The bool says it was.
pub fn assemble(
    task: &str,
    mut parts: Vec<(BriefPart, String)>,
    pointer: &str,
) -> (String, Vec<(BriefPart, String)>, bool) {
    let render = |parts: &[(BriefPart, String)]| {
        let mut out = format!("# Brief for task {task}\n");
        for (p, t) in parts.iter().filter(|(_, t)| !t.trim().is_empty()) {
            out.push_str(&format!("\n## {}\n{}\n", label_of(*p), t.trim_end()));
        }
        out
    };
    let mut cut = false;
    if render(&parts).len() > CAP {
        let others: usize = parts
            .iter()
            .filter(|(p, _)| *p != BriefPart::PlanSection)
            .map(|(_, t)| t.len())
            .sum();
        let room = CAP.saturating_sub(others + SLACK);
        for (p, t) in &mut parts {
            if *p == BriefPart::PlanSection {
                *t = cut_with_pointer(t, room, pointer);
                cut = true;
            }
        }
    }
    (render(&parts), parts, cut)
}

/// The cells that are not Never, one line each.
pub fn matrix_lines(e: &Effective) -> String {
    let word = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    Action::ALL
        .into_iter()
        .filter_map(|a| {
            let c = e.cell(a);
            let verdict = word(&json!(c.verdict));
            if verdict == "never" {
                return None;
            }
            let limit = c
                .limit
                .map(|l| format!(", up to {} {}", l.amount, word(&json!(l.unit))))
                .unwrap_or_default();
            Some(format!("- {}: {verdict}{limit}", a.id()))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// TASK's section of the plan FILE (by the task's number), through saga.
fn section_from_file(b: &saman::Blocking, file: &str, n: i64) -> Option<String> {
    if !Path::new(file).is_absolute() {
        return None;
    }
    let text = eitri::fs::read_to_string(b, file).ok()?;
    let doc = saga::plan::parse(&text);
    let t = doc.tasks.iter().find(|t| t.number == n.to_string())?;
    let mut raw = format!("{}{}", t.heading, t.body);
    for s in &t.after {
        raw.push_str(&s.heading);
        raw.push_str(&s.body);
    }
    Some(raw.trim().to_owned())
}

/// How an agent satisfies the gate of rule ID, in the brief's words.
fn satisfy(id: &str) -> &'static str {
    match id {
        "red-first" => {
            "commit the failing tests first and run them, so the hub records the red at that commit; then the code. A \
             task with no test says `**Red:** none (reason)` in its plan section"
        }
        "author-check" => {
            "before you report: compile, run your own tests and the rule tests at your tip, through the hub's run tools"
        }
        "affected-groups" => {
            "nothing to do: the queue runs the groups your changes affect on the combined tree; a red there comes back \
             to you"
        }
        "merge-notes" => {
            "where your merge resolves a conflict or touches a shared path, record one note per hunk with both sides' \
             intent"
        }
        "push-gate" => {
            "never push yourself: the push waits for one full run on the exact commit, and it is the user's"
        }
        "flake-hold" => "a flaky test holds the merge: fix it at its cause, never retry it",
        "rule-tests" => {
            "run the repo's rule tests (lints, conventions) at your tip with the author check"
        }
        "trailers" => "no Co-authored-by or other attribution trailers in your commits",
        "review" => "the plan's review reads your diff at the plan's end",
        _ => "see the rule's words",
    }
}

/// The Gates block of PACK: its name, each rule that gates the merge (`enforced`, `checked`) with what it checks and
/// how to satisfy it, the pack's test globs (what counts as a test), its procedures by name and, in full, those for
/// ROLE (the task's).  None: empty.
fn gates_block(pack: Option<&vordr::pack::Pack>, role: &str) -> String {
    let Some(p) = pack else {
        return String::new();
    };
    let mut out = format!(
        "The merge checks these under the rule pack {} v{}; a held task gets a card saying why.\n",
        p.name, p.version
    );
    for r in p.rules.iter().filter(|r| p.on(&r.id)) {
        out.push_str(&format!(
            "- {} ({}): {}. To pass: {}.\n",
            r.id,
            r.kind,
            r.doc.trim_end_matches('.'),
            satisfy(&r.id)
        ));
    }
    if !p.test_globs.is_empty() {
        out.push_str(&format!(
            "Tests are the paths {}.\n",
            p.test_globs.join(", ")
        ));
    }
    if !p.procedures.is_empty() {
        let names: Vec<&str> = p.procedures.iter().map(|x| x.name.as_str()).collect();
        out.push_str(&format!(
            "Procedures (read one with `procedure_get`): {}.\n",
            names.join(", ")
        ));
        for x in p
            .procedures
            .iter()
            .filter(|x| x.roles.iter().any(|r| r == role))
        {
            out.push_str(&format!(
                "\n### Procedure: {}\n\n{}\n",
                x.name,
                x.text.trim_end()
            ));
        }
    }
    out
}

/// The line of the section that names the check, if it does.
fn check_of(section: &str) -> Option<String> {
    section
        .lines()
        .map(str::trim)
        .find(|l| {
            let l = l.to_ascii_lowercase();
            l.contains("author check") || l.starts_with("**check")
        })
        .map(str::to_owned)
}

/// The interfaces the reports of TASK's dependencies list (`blocks` links in, `report_of` links in), newest last.
fn interfaces(conn: &Tx, task_n: i64, kept: &KeptOut) -> Result<String, CoordError> {
    let ins = |dst: i64, kind: &str| -> Result<Vec<i64>, CoordError> {
        let mut st = conn.prepare(
            "select src from link where dst = ?1 and kind = ?2 and tx_to = ?3 order by id",
        )?;
        let rows = st.query_map((dst, kind, OPEN), |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    };
    let mut out = String::new();
    for dep in ins(task_n, "blocks")? {
        let Some(d) = entity::by_n(conn, dep)? else {
            continue;
        };
        for r in ins(dep, "report_of")? {
            let Some(r) = entity::by_n(conn, r)? else {
                continue;
            };
            let text = r
                .data
                .get("interfaces")
                .and_then(Value::as_str)
                .unwrap_or("");
            if r.kind == "report"
                && r.retired_tx.is_none()
                && !text.trim().is_empty()
                && !kept.keeps(&d.id)
                && !kept.keeps(&r.id)
            {
                out.push_str(&format!(
                    "- {}: {}\n",
                    d.id.trim_start_matches("task:"),
                    text.trim()
                ));
            }
        }
    }
    Ok(cut_with_pointer(&out, INTERFACES_CAP, "see the reports"))
}

/// The most parents that a brief names.
const ABOVE_MAX: usize = 20;

/// The parents of E in the frame for untrusted text, as the session's brief names them; those of another project, or
/// that the deny list keeps, are counted and not named.
fn part_of(conn: &Tx, e: &entity::Ent, kept: &KeptOut) -> Result<Option<String>, CoordError> {
    let all = tree::above(conn, e.n)?;
    if all.is_empty() {
        return Ok(None);
    }
    let skip = all.len().saturating_sub(ABOVE_MAX);
    let (mut names, mut more) = (Vec::new(), skip);
    for p in &all[skip..] {
        match authored(conn, p, "title")? {
            Some(title) if p.project == e.project && !kept.keeps(&p.id) => {
                names.push(title.render());
            }
            _ => more += 1,
        }
    }
    Ok(Some(tree::part_of(&names, more)))
}

/// Where the files a brief of TASK quotes are, as the store says: its job's plan file, the task's number in it, and the
/// job's repository.
#[derive(Clone, Debug, Default)]
pub struct Where {
    pub plan: Option<String>,
    pub n: Option<i64>,
    pub repo: Option<String>,
}

/// [`Where`] TASK's files are.  A task that is not there has none.
pub fn where_of(conn: &Tx, task: &str) -> Result<Where, CoordError> {
    let Some(ent) = entity::by_id(conn, &format!("task:{}", bare(task)))?
        .filter(|e| e.kind == "task" && e.retired_tx.is_none())
    else {
        return Ok(Where::default());
    };
    let job = match ent.data.get("job").and_then(Value::as_str) {
        Some(j) => norn::read::jobs::job(conn, j)?,
        None => None,
    };
    Ok(Where {
        plan: job.as_ref().and_then(|j| j.plan.clone()),
        n: ent.data.get("n").and_then(Value::as_i64),
        repo: job.and_then(|j| j.repo),
    })
}

/// The files a brief quotes, read outside the store's read (a file read there would stall every read of the store):
/// the task's section of its plan file and the repository's `AGENTS.md`.  None: the file is not there.
#[derive(Clone, Debug, Default)]
pub struct Files {
    pub section: Option<String>,
    pub agents: Option<String>,
    /// The deny list keeps the plan file from the reader: the section is not taken from anywhere else.
    pub plan_kept: bool,
}

impl Files {
    /// The files at AT.  A file that LIST keeps from agents is not read; none: the brief is the user's.  Blocking.
    pub fn read(b: &saman::Blocking, at: &Where, list: Option<&DenyList>) -> Files {
        let out = |p: &Path| list.is_some_and(|l| matches!(l.check(b, p), Verdict::Denied { .. }));
        let plan_kept = at
            .plan
            .as_deref()
            .is_some_and(|p| Path::new(p).is_absolute() && out(Path::new(p)));
        Files {
            section: at
                .plan
                .as_deref()
                .zip(at.n)
                .filter(|_| !plan_kept)
                .and_then(|(f, n)| section_from_file(b, f, n)),
            agents: at
                .repo
                .as_deref()
                .map(|r| Path::new(r).join("AGENTS.md"))
                .filter(|p| !out(p))
                .and_then(|p| eitri::fs::read_to_string(b, p).ok()),
            plan_kept,
        }
    }
}

/// What the graph says about TASK, with FILES read before ([`Files::read`]); the matrix part is what WHO may do in CTX
/// (the session's own, when it has one: the same cells its permission seam checks).
pub fn gather(
    conn: &Tx,
    gate: &MatrixGate,
    task: &str,
    (who, ctx): (Who, ActionCtx),
    now: f64,
    files: Files,
    kept: &KeptOut,
) -> Result<(Vec<(BriefPart, String)>, String), CoordError> {
    let task = bare(task);
    let ent = entity::by_id(conn, &format!("task:{task}"))?
        .filter(|e| e.kind == "task" && e.retired_tx.is_none())
        .ok_or_else(|| CoordError::Refused(format!("no task {task}")))?;
    let job_id = ent
        .data
        .get("job")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let n = ent.data.get("n").and_then(Value::as_i64);
    let job = match &job_id {
        Some(j) => norn::read::jobs::job(conn, j)?,
        None => None,
    };
    let plan_file = job.as_ref().and_then(|j| j.plan.clone());
    let pack = match &job_id {
        Some(j) => norn::read::evidence::pack_of_job(conn, j)?,
        None => None,
    };
    // the section: the plan file through saga, else what the job kept of it, else the task entity's own text
    let job_body = job.as_ref().and_then(|j| j.data.as_ref()).and_then(|d| {
        d.get("tasks")?
            .as_array()?
            .iter()
            .find(|t| t.get("n").and_then(Value::as_i64) == n)?
            .get("body")?
            .as_str()
            .map(str::to_owned)
    });
    let heading = ent.title.clone().unwrap_or_default();
    // what the plan says of the task is the text of a record: none when the list keeps the task or its plan
    let out = files.plan_kept || kept.keeps(&ent.id);
    let section = files
        .section
        .or_else(|| {
            job_body
                .filter(|b| !b.trim().is_empty())
                .map(|b| format!("### Task {}: {heading}\n\n{b}", n.unwrap_or_default()))
        })
        .or_else(|| ent.body.clone().filter(|b| !b.trim().is_empty()))
        .filter(|_| !out)
        .unwrap_or_default();
    // the project's AGENTS.md: the one at the run's repo root
    let agents = files
        .agents
        .map(|t| cut_with_pointer(&t, AGENTS_CAP, "read AGENTS.md in the repo root"))
        .unwrap_or_default();
    let matrix = matrix_lines(&gate.effective_for(conn, &who, &ctx, now));
    let base = match (&job_id, n) {
        (Some(j), Some(n)) => format!(
            "job/{j} (your branch is job/{j}-{n}, in a worktree of your own; commit there, never on the base)"
        ),
        _ => "the repository's HEAD".to_owned(),
    };
    let check = check_of(&section).unwrap_or_else(|| {
        "format and lint what you touched, run your own new tests once, commit, then report"
            .to_owned()
    });
    // after the check is read: a parent's title is a text of somebody and never names it
    let section = match part_of(conn, &ent, kept)? {
        Some(line) => format!("{line}\n\n{section}"),
        None => section,
    };
    let view = plan_file
        .filter(|p| Path::new(p).is_absolute())
        .map(|p| {
            format!(
                "The plan's view is the file {p}; read it for the rest of the plan. End your last message with one \
                 fenced `drgnx-report` JSON block (tip, commits, checks, decisions, differences, interfaces, followups)."
            )
        })
        .unwrap_or_default();
    let pointer = if view.is_empty() {
        "the plan section continues in the graph (work op=plan)".to_owned()
    } else {
        "the rest of the section is in the plan view named below".to_owned()
    };
    let parts = vec![
        (BriefPart::PlanSection, section),
        (BriefPart::AgentsMd, agents),
        (BriefPart::Matrix, matrix),
        (BriefPart::BaseBranch, base),
        (BriefPart::Interfaces, interfaces(conn, ent.n, kept)?),
        (BriefPart::Check, check),
        (
            BriefPart::Gates,
            gates_block(
                pack.as_ref(),
                ent.data
                    .get("role")
                    .and_then(Value::as_str)
                    .unwrap_or("implement"),
            ),
        ),
        (BriefPart::Findings, FINDINGS.to_owned()),
        (BriefPart::ViewPath, view),
    ];
    Ok((parts, pointer))
}

fn now() -> f64 {
    crate::clock::wall_secs()
}

/// The plan and project TASK works under (what a plan run's session is filed under): its job's plan (else the job),
/// and the project of the job's repository.  None for a task without a job.
pub async fn task_scope(front: &dyn Host, task: &str) -> Option<(String, Option<String>)> {
    let t = bare(task).to_owned();
    let (job, plan, repo) = front
        .writer()
        .db
        .read(move |c| {
            let Some(j) = entity::by_id(c, &format!("task:{t}"))?
                .and_then(|e| e.data.get("job").and_then(Value::as_str).map(str::to_owned))
            else {
                return Ok(None);
            };
            let row = norn::read::jobs::job(c, &j).ok().flatten();
            let (plan, repo) = row.map_or((None, None), |r| (r.plan, r.repo));
            Ok(Some((j, plan, repo)))
        })
        .await
        .ok()
        .flatten()?;
    let plan = plan.map_or_else(|| format!("plan:{job}"), |p| format!("plan:{p}"));
    // the project is found by git, off the db's thread
    let project = match repo {
        Some(r) => match crate::graph::project_of(&front.writer().db, Path::new(&r)).await {
            Ok(p) => p.map(|p| p.id),
            // the scope is said without its project, and the log says why
            Err(e) => {
                tracing::warn!("a task's scope: {e}");
                None
            }
        },
        None => None,
    };
    Some((plan, project))
}

/// The brief of TASK as the graph builds it, or the user's edited one.  For session SID its matrix part is what that
/// session may do ([`MatrixGate::effective_for`], as its permission seam checks); without one, a worker on TASK.
/// FOR_AGENT: the brief goes into an agent's prompt, so it carries nothing that the deny list keeps from agents.
pub async fn build(
    front: &dyn Host,
    task: &str,
    sid: Option<&str>,
    for_agent: bool,
) -> Result<Brief, Error> {
    under_one_list(front, task, sid, for_agent)
        .await?
        .ok_or_else(|| err(ErrorCode::NotAllowed, norn::deny::LIST_MOVED.to_owned()))
}

/// [`build`]; none when another list came in force while the brief of an agent was made, or the list gave no answer after
/// it: the brief does not go then, and that is no refusal ([`dispatched`]).
async fn under_one_list(
    front: &dyn Host,
    task: &str,
    sid: Option<&str>,
    for_agent: bool,
) -> Result<Option<Brief>, Error> {
    let deny = for_agent
        .then(|| front.tools().graph().map(|g| g.deny.clone()))
        .flatten()
        .map(|deny| (deny.number(), deny));
    let brief = assembled(front, task, sid, for_agent).await?;
    if let Some((number, deny)) = deny
        && deny.moved_since(number).await
    {
        return Ok(None);
    }
    Ok(Some(brief))
}

async fn assembled(
    front: &dyn Host,
    task: &str,
    sid: Option<&str>,
    for_agent: bool,
) -> Result<Brief, Error> {
    let task = bare(task).to_owned();
    let t = task.clone();
    let db = front.writer().db.clone();
    let list = if for_agent {
        let deny = front
            .tools()
            .graph()
            .map(|g| g.deny.clone())
            .ok_or_else(|| {
                err(
                    ErrorCode::Internal,
                    "the graph store is not open".to_owned(),
                )
            })?;
        Some(deny.look().await.door())
    } else {
        None
    };
    let kept = Arc::new(match &list {
        Some(l) => norn::kept::kept_by(&db, l.clone()),
        None => KeptOut::nothing(),
    });
    let hit = db.read(move |c| edited(c, &t)).await.map_err(store_err)?;
    if hit.is_some() {
        kept.judge(vec![format!("task:{task}")])
            .await
            .map_err(store_err)?;
    }
    if let Some(text) = hit
        && !kept.keeps(&format!("task:{task}"))
    {
        return Ok(Brief {
            task,
            text,
            parts: Vec::new(),
            edited: true,
            cut: false,
        });
    }
    front.matrix().refresh(front);
    let worker = Who {
        role: Some(Role::Worker),
        ..Who::default()
    };
    let sight = match sid {
        Some(s) => (
            front.agents().who(s).unwrap_or(worker),
            ActionCtx::of_session(&front.runs().scopes(), s),
        ),
        None => {
            let (plan, project) = task_scope(front, &task)
                .await
                .map_or((None, None), |(p, j)| (Some(p), j));
            let ctx = ActionCtx {
                project,
                plan,
                ..ActionCtx::default()
            };
            (worker, ctx)
        }
    };
    // the files on a blocking thread, between two reads of the store: never inside one
    let t = task.clone();
    let at = db.read(move |c| where_of(c, &t)).await.map_err(store_err)?;
    let files = crate::clock::blocking(move |b| Files::read(b, &at, list.as_deref()))
        .await
        .map_err(|e| err(ErrorCode::Internal, e.to_string()))?;
    let (gate, t) = (front.matrix().clone(), task.clone());
    let (parts, pointer) = kept
        .read(&db, move |c, kept| {
            gather(c, &gate, &t, sight.clone(), now(), files.clone(), kept)
        })
        .await
        .map_err(|e| match e {
            CoordError::Refused(m) | CoordError::Missing(m) | CoordError::Conflict(m) => {
                err(ErrorCode::InvalidParams, m)
            }
            e => store_err(e),
        })?;
    let (text, parts, cut) = assemble(&task, parts, &pointer);
    let text = kept.noted(text);
    Ok(Brief {
        task,
        text,
        parts: parts
            .into_iter()
            .map(|(part, text)| BriefPartText { part, text })
            .collect(),
        edited: false,
        cut,
    })
}

/// The answer to a question of the hub before it gives a text to an agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked<T> {
    Yes(T),
    /// It may not go, or there is nothing to give, for this reason: the same question has the same answer until the user
    /// changes something.
    No(String),
    /// The question could not be asked, in the words of what failed. It is no refusal: who asks waits for an event and asks
    /// again ([`crate::runner::Steps`]).
    NotNow(String),
}

impl<T> Asked<T> {
    /// What was SAID, as an answer: YES when nothing is kept, and WHY it may not go when something is.
    pub(crate) fn of(said: norn::kept::Said, why: &str, yes: T) -> Asked<T> {
        match said.not_now {
            Some(why) => Asked::NotNow(why),
            None if said.kept.is_empty() => Asked::Yes(yes),
            None => Asked::No(why.to_owned()),
        }
    }
}

const NO_GRAPH: &str = "the graph store is not open";

/// What the list says now of the records IDS.
pub async fn records_now(front: &dyn Host, ids: Vec<String>) -> norn::kept::Said {
    match front.tools().graph() {
        Some(g) => norn::kept::records_now(&front.writer().db, &g.deny, ids).await,
        None => norn::kept::Said::not_now(ids, NO_GRAPH.to_owned()),
    }
}

/// What the list says now of the files PATHS (a relative one lies under ROOT).
pub async fn files_now(
    front: &dyn Host,
    root: Option<String>,
    paths: Vec<String>,
) -> norn::kept::Said {
    match front.tools().graph() {
        Some(g) => norn::kept::paths_now(&g.deny, root, paths).await,
        None if paths.is_empty() => norn::kept::Said::default(),
        None => norn::kept::Said::not_now(paths, NO_GRAPH.to_owned()),
    }
}

/// Which of the records IDS must not go into an agent's prompt now: all of them when the list cannot be asked.
pub async fn held(front: &dyn Host, ids: Vec<String>) -> std::collections::BTreeSet<String> {
    match front.tools().graph() {
        Some(g) => norn::kept::held_of(&front.writer().db, &g.deny, ids).await,
        None => ids.into_iter().collect(),
    }
}

/// Whether one of the files PATHS (a relative one lies under ROOT) must not go into an agent's prompt now.
pub async fn held_files(front: &dyn Host, root: Option<String>, paths: Vec<String>) -> bool {
    !files_now(front, root, paths).await.kept.is_empty()
}

/// The record of TASK.
pub fn record_of_task(task: &str) -> String {
    format!("task:{}", bare(task))
}

/// Whether an agent may be given TASK.
pub async fn task_asked(front: &dyn Host, task: &str) -> Asked<()> {
    let said = records_now(front, vec![record_of_task(task)]).await;
    // a deny file with a problem cannot be asked either, until the user repairs it: that is a No
    let why = "the deny list keeps this task from agents, or it cannot be asked";
    Asked::of(said, why, ())
}

/// Why no agent is given TASK; none when one may be. For who has nothing to wait with: else [`task_asked`].
pub async fn task_held(front: &dyn Host, task: &str) -> Option<String> {
    match task_asked(front, task).await {
        Asked::Yes(()) => None,
        Asked::No(why) => Some(why),
        Asked::NotNow(why) => Some(format!(
            "nobody can say now if an agent may have this task: {why}"
        )),
    }
}

/// What the runner sends a task's worker (session SID): the edited brief if there is one, else the built one.
pub async fn dispatched(front: &dyn Host, task: &str, sid: Option<&str>) -> Asked<String> {
    match task_asked(front, task).await {
        Asked::Yes(()) => {}
        Asked::No(why) => return Asked::No(why),
        Asked::NotNow(why) => return Asked::NotNow(why),
    }
    match under_one_list(front, task, sid, true).await {
        Ok(Some(brief)) => Asked::Yes(brief.text),
        // the same question has another answer as soon as the list holds still: who asks waits for the list's word
        Ok(None) => Asked::NotNow(norn::deny::LIST_MOVED.to_owned()),
        // a read of the store or of a file that failed; every other error is about the task itself
        Err(e) if e.code == ErrorCode::Internal => {
            Asked::NotNow(format!("its brief cannot be read: {}", e.message))
        }
        Err(e) => Asked::No(e.message),
    }
}

/// [`dispatched`], or why there is none. No caller sends a text of its own in its place.
pub async fn for_dispatch(
    front: &dyn Host,
    task: &str,
    sid: Option<&str>,
) -> villa::Result<String> {
    match dispatched(front, task, sid).await {
        Asked::Yes(text) => Ok(text),
        Asked::No(why) => Err(villa::Error::refused(why)),
        Asked::NotNow(why) => Err(villa::Error::unavailable(why)),
    }
}

pub async fn build_method(f: &dyn Host, _: &Caller, p: ByTask) -> Result<Brief, Error> {
    build(f, &p.task.0, None, false).await
}

/// Keep TEXT as TASK's edited brief (the note is made, or its body replaced); the note's id.
pub fn set_in(tx: &mut norn::store::WTx<'_>, t: &str, text: String) -> Result<String, CoordError> {
    let id = note_id(t);
    let task = entity::by_id(tx.sql(), &format!("task:{t}"))?
        .filter(|e| e.kind == "task" && e.retired_tx.is_none())
        .ok_or_else(|| CoordError::Refused(format!("no task {t}")))?;
    match entity::by_id(tx.sql(), &id)?.filter(|e| e.retired_tx.is_none()) {
        Some(cur) => recorded::set_body(tx, cur.n, text)?,
        None => {
            let e = recorded::create(
                tx,
                Record {
                    id: id.clone(),
                    kind: "note".into(),
                    home: Home::like(&task),
                    title: Some(format!("brief for {t}")),
                    status: None,
                    body: Some(text),
                    data: json!({"label": "brief"}),
                    origin: Origin::Recorded,
                    source: None,
                },
            )?;
            recorded::link(tx, e.n, "about", task.n, Origin::Recorded, None)?;
        }
    }
    Ok(id)
}

pub async fn set(f: &dyn Host, c: &Caller, p: BriefSetParams) -> Result<BriefSet, Error> {
    let (task, text) = (bare(&p.task.0).to_owned(), p.text.0);
    let note = f
        .writer()
        .write(c, "brief/set", move |tx| set_in(tx, &task, text))
        .await
        .map_err(|e| match e {
            CoordError::Refused(m) | CoordError::Missing(m) | CoordError::Conflict(m) => {
                err(ErrorCode::InvalidParams, m)
            }
            e => store_err(e),
        })?;
    Ok(BriefSet { note })
}

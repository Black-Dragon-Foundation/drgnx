//! The list of the Agents panel (docs/develop/agents-panel.md): the rows of the agents (live cells, stored rows and
//! connected outside agents), the profiles, the removal of a row from the list and the saved conversations.  Nothing
//! here is kept: a row is read from its cell or its stored row when it is asked, and the bus store `agents` only says
//! which ids to ask again.
//!
//! test-pattern: table (a session's life and holds, and what a row says of them)

use crate::agent_names::{self as names, Label};
use crate::dispatch::Caller;
use crate::host::Host;
use crate::running;
use crate::session::life::{self, ErrorKind, Hold, Life, Source, WheelHold};
use crate::session::{self, RowFacts, store};
use crate::transcript;
use fylgja::past::Now;
use runstav::methods::agent_rows::{
    AgentRow, Conversation, Conversations, ConversationsParams, DeleteParams, Deleted, Elsewhere,
    ProfileRow, Profiles, ProfilesParams, RefusalData, RowClosed, RowEnded, RowFail, RowHold,
    RowLife, RowLimit, RowMoves, RowNow, RowOption, RowPauser, RowQueued, RowRequest, RowSwap,
    RowWhere, Rows, RowsParams, StartFolder,
};
use runstav::methods::agents::SessionStatus;
use runstav::wire::Error;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use stofn::errors::{internal, invalid_at as invalid};
use tokio::sync::watch;

/// The most conversations one answer holds.
const CONVERSATIONS: usize = 1000;
/// The most last error lines a row shows.
/// How many of the last lines of a program that ended a row has when `agents.panel.last-lines` does not say.
const LAST_LINES: usize = 4;
/// What a row says of a step that works on a private file.
const PRIVATE: &str = "Reading a private file";

/// The hub's part of the list: the bus store, the starts that run now, and the saved conversations that views hold.
#[derive(Default)]
pub struct AgentList {
    bus: OnceLock<straumr::Volatile>,
    /// `agents/start`'s request ids whose session is being made: a second start of one waits for the first.
    starting: Mutex<HashMap<String, watch::Receiver<()>>>,
    pub(crate) saved: session::talk::SavedTalks,
    /// The files of each session with a change not reviewed, set by the one writer of the operation list
    /// ([`AgentList::set_review`]).
    review: Mutex<HashMap<String, u32>>,
}

/// One start's claim of its request id; its drop lets the next one look.
pub struct StartClaim<'a> {
    list: &'a AgentList,
    request: String,
    _done: watch::Sender<()>,
}

impl Drop for StartClaim<'_> {
    fn drop(&mut self) {
        saman::lock(&self.list.starting).remove(&self.request);
    }
}

impl AgentList {
    /// The rows are the store `agents` on BUS from now on (INSTANCE: this run of the hub).
    pub fn publish_to(&self, bus: &straumr::Bus, instance: String) {
        annall::done(
            self.bus.set(straumr::Volatile::new(
                bus,
                runstav::methods::agent_rows::STORE,
                instance,
            )),
            "agents",
        );
    }

    /// SID has N files with a change not reviewed; its row changes when the number does.
    pub fn set_review(&self, sid: &str, n: u32) {
        let before = {
            let mut review = saman::lock(&self.review);
            if n == 0 {
                review.remove(sid).unwrap_or(0)
            } else {
                review.insert(sid.to_owned(), n).unwrap_or(0)
            }
        };
        if before != n {
            self.changed([sid.to_owned()]);
        }
    }

    fn review_of(&self, sid: &str) -> u32 {
        saman::lock(&self.review).get(sid).copied().unwrap_or(0)
    }

    /// The rows IDS changed, came or left.
    pub fn changed(&self, ids: impl IntoIterator<Item = String>) {
        let ids: BTreeSet<String> = ids.into_iter().collect();
        if let Some(bus) = self.bus.get()
            && !ids.is_empty()
        {
            bus.transition(straumr::Delta::Agents { ids });
        }
    }

    /// A view, or a connection with all its views, let go of what it held: a saved conversation that no view of EDITORS
    /// holds is not kept.
    pub fn views_ended(&self, editors: &kall::editors::Editors) {
        self.saved.keep_held(editors);
    }

    /// REQUEST is the caller's to start from now on; while another start holds it, this waits for that start's end.
    pub async fn claim_start(&self, request: &str) -> StartClaim<'_> {
        loop {
            let mut running = {
                let mut all = saman::lock(&self.starting);
                match all.get(request) {
                    Some(running) => running.clone(),
                    None => {
                        let (done, running) = watch::channel(());
                        all.insert(request.to_owned(), running);
                        return StartClaim {
                            list: self,
                            request: request.to_owned(),
                            _done: done,
                        };
                    }
                }
            };
            // the sender only drops, with its claim
            while running.changed().await.is_ok() {}
        }
    }

    /// The place of the store now (empty before the hub serves).
    fn cursor(&self) -> (String, u64) {
        self.bus.get().map_or_else(
            || (String::new(), 0),
            |b| {
                let at = b.cursor();
                (at.instance_id, at.version)
            },
        )
    }
}

fn db(hub: &crate::Hub) -> Result<&urdr::Handle, Error> {
    hub.db()
        .ok_or_else(|| internal("the hub has no store of its sessions"))
}

pub(crate) async fn project_of(front: &dyn Host, folder: &str) -> String {
    norn::project::folder::workspace_of(front.tools().db(), Path::new(folder)).await
}

/// The label that a row keeps, else its profile's word with no number.
fn label_of(listed: &store::Listed) -> Label {
    serde_json::from_value(listed.meta["label"].clone()).unwrap_or_else(|_| Label {
        base: listed.rec.2.clone(),
        number: 1,
        sign: names::sign_of(&listed.rec.2, &[]),
    })
}

fn project_in(listed: &store::Listed) -> String {
    listed.meta["project"]
        .as_str()
        .map_or_else(|| listed.rec.4.clone(), str::to_owned)
}

pub(crate) fn redact(text: &str) -> String {
    transcript::redact(text)
}

/// The words of TEXT, each of which can name a file.
fn path_words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '(' | ')' | ','))
        .map(|w| {
            w.trim_end_matches(['.', ':', ';'])
                .trim_start_matches("./")
                .to_owned()
        })
        .filter(|w| !w.is_empty())
}

/// What a card says instead of the change of a private file.
const PRIVATE_CHANGE: &str = "A private file: its text is not shown here.";

/// The line `name: value` with its name alone, for a request that names a private file.
fn private_value(line: &str) -> String {
    let name = line.split(':').next().unwrap_or_default();
    format!("{name}: not shown, the request names a private file")
}

/// Whether TITLE or PATHS name a file that no list may show (a secret file, or one of the deny list). A list that cannot
/// be asked hides what names a file.
async fn private(front: &dyn Host, folder: &str, title: &str, paths: &[String]) -> bool {
    let all: Vec<String> = paths.iter().cloned().chain(path_words(title)).collect();
    if all.iter().any(|p| stig::secret::named(p)) {
        return true;
    }
    match front.tools().graph() {
        Some(g) => !norn::kept::paths_now(&g.deny, Some(folder.to_owned()), all)
            .await
            .kept
            .is_empty(),
        None => !all.is_empty(),
    }
}

/// The branch of the repository FOLDER is in (none: no repository, or no branch).
fn branch_of(b: &saman::Blocking, folder: &Path) -> Option<String> {
    let (gitdir, _) = folder
        .ancestors()
        .find_map(|at| stofn::gitdirs::git_dirs(b, at))?;
    let head = eitri::read_string(b, &gitdir.join("HEAD"), 4096).ok()?;
    head.trim_end()
        .strip_prefix("ref: refs/heads/")
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
}

fn row_life(life: &Life, last_lines: usize) -> RowLife {
    match life {
        Life::Starting { .. } => RowLife::Starting,
        Life::Live { .. } => RowLife::Live,
        Life::Detached { swap, .. } => RowLife::Changes {
            swap: match swap {
                life::SwapKind::Rewind => RowSwap::Rewind,
                life::SwapKind::Rotate => RowSwap::Rotate,
                life::SwapKind::Move => RowSwap::Move,
            },
        },
        Life::Resuming { tries, .. } => RowLife::StartsAgain {
            attempt: tries.saturating_add(1),
            of: u32::try_from(life::RESUME_BACKOFF.len() + 1).unwrap_or(u32::MAX),
        },
        Life::Closed { why } => RowLife::Closed {
            why: match why {
                life::CloseWhy::IdleOnJob => RowClosed::IdleOnJob,
                life::CloseWhy::Detached => RowClosed::Detached,
            },
        },
        Life::Exited { exit, .. } => {
            let lines: Vec<&str> = exit
                .stderr_tail
                .lines()
                .filter(|l| !l.trim().is_empty())
                .collect();
            RowLife::ProgramEnded {
                code: exit.status(),
                last: lines[lines.len().saturating_sub(last_lines)..]
                    .iter()
                    .map(|l| redact(l))
                    .collect(),
            }
        }
        Life::LaunchFailed { why, .. } => RowLife::DidNotStart {
            why: redact(&match why {
                life::LaunchFail::ProfileGone { name } => format!("no agent profile {name:?}"),
                life::LaunchFail::Refused { why } | life::LaunchFail::CopyGone { why } => {
                    why.clone()
                }
                life::LaunchFail::Unrestorable { why, .. } => why.clone(),
            }),
        },
        Life::Ended { reason, .. } => RowLife::Ended {
            reason: row_ended(reason),
        },
    }
}

fn row_ended(reason: &life::EndReason) -> RowEnded {
    use life::EndReason as E;
    match reason {
        E::UserStop => RowEnded::UserStop,
        E::UserKill => RowEnded::UserKill,
        E::LockBroken { why } => RowEnded::LockBroken {
            detail: redact(why),
        },
        E::AgentExit { exit } => RowEnded::AgentExit {
            code: exit.status(),
        },
        E::ResumeFailed { tries, why } => RowEnded::ResumeFailed {
            tries: *tries,
            detail: redact(why),
        },
        E::ProfileGone { name } => RowEnded::ProfileGone { name: name.clone() },
        E::Unreadable { why } => RowEnded::Unreadable {
            detail: redact(why),
        },
    }
}

fn row_hold(hold: &Hold) -> RowHold {
    let (source, pausing) = match hold {
        Hold::Pausing { source } => (*source, true),
        Hold::Held { source } => (*source, false),
        Hold::Error { kind } => {
            return RowHold::Failed {
                kind: match kind {
                    ErrorKind::Prompt => RowFail::Refused,
                    ErrorKind::Cancelled => RowFail::Cut,
                    ErrorKind::NotSent => RowFail::NotSent,
                },
            };
        }
        Hold::Wheel { wheel } => {
            return RowHold::TookOver {
                pausing: matches!(wheel, WheelHold::Taking),
            };
        }
    };
    match source {
        Source::Wheel => RowHold::TookOver { pausing },
        Source::Budget => RowHold::Budget {
            pausing,
            limits: Vec::new(),
        },
        Source::Stop | Source::User => RowHold::Stopped { pausing },
        Source::Manager => RowHold::Paused {
            by: RowPauser::Manager,
            pausing,
        },
        Source::Supervisor => RowHold::Paused {
            by: RowPauser::Supervisor,
            pausing,
        },
        Source::Move => RowHold::Moves {
            why: RowMoves::Move,
            pausing,
        },
        Source::Revert => RowHold::Moves {
            why: RowMoves::Revert,
            pausing,
        },
        Source::Hub => RowHold::WaitsForJob { pausing },
    }
}

/// The place of HOLD in a row: first what only the user can end, of one reason the one that rests.
fn place(hold: &RowHold) -> (u8, u8, bool) {
    match hold {
        RowHold::TookOver { pausing } => (0, 0, *pausing),
        RowHold::Budget { pausing, .. } => (1, 0, *pausing),
        RowHold::Failed { kind } => (2, *kind as u8, false),
        RowHold::Stopped { pausing } => (3, 0, *pausing),
        RowHold::Paused { by, pausing } => (4, *by as u8, *pausing),
        RowHold::Moves { why, pausing } => (5, *why as u8, *pausing),
        RowHold::WaitsForJob { pausing } => (6, 0, *pausing),
    }
}

/// The holds as a row shows them: each reason once, first what only the user can end.
fn row_holds<'a>(holds: impl IntoIterator<Item = &'a Hold>) -> Vec<RowHold> {
    let mut rows: Vec<RowHold> = holds.into_iter().map(row_hold).collect();
    rows.sort_by_key(place);
    rows.dedup();
    rows
}

/// The limits that are used up and hold SID: each open budget card that names it, with the limit as it is now.
async fn used_up(front: &dyn Host, sid: &str) -> Vec<RowLimit> {
    let of = sid.to_owned();
    let cards = front
        .writer()
        .db
        .read(move |c| norn::read::cards::budget_cards_of(c, &of))
        .await;
    let cards = cards.unwrap_or_else(|e| {
        tracing::warn!("the budget cards of session {sid} were not read: {e}");
        Vec::new()
    });
    let limit = |card: norn::read::cards::Card| {
        let (scope, unit) = stjorn::budget::about(&card)?;
        let now = front.budgets().limit_now(&scope, unit)?;
        Some(RowLimit {
            card: u64::try_from(card.id).ok()?,
            scope,
            unit,
            limit: now.limit,
            spent: now.spent,
        })
    };
    cards.into_iter().filter_map(limit).collect()
}

pub(crate) fn row_option(option: &Value) -> Option<RowOption> {
    let word = |key: &str| option.get(key).and_then(Value::as_str).map(str::to_owned);
    Some(RowOption {
        id: word("optionId")?,
        name: redact(&word("name").unwrap_or_default()),
        kind: word("kind").unwrap_or_default(),
    })
}

/// LISTED's row as it is now: of its cell when the hub holds it, else of its stored row.
async fn row(
    front: &dyn Host,
    hub: &crate::Hub,
    listed: &store::Listed,
    last_lines: usize,
) -> AgentRow {
    let sid = &listed.rec.0;
    let folder = listed.rec.4.clone();
    let cell = hub.find_cell(sid).ok();
    // the cell owns a live session's state; the stored row is what a restart reads
    let (stored, core) = match &cell {
        Some(c) => c.now(),
        None => {
            let core = life::core_of(&listed.row);
            (listed.row.clone(), (core.turn(), core.status()))
        }
    };
    let facts: Option<RowFacts> = cell
        .as_ref()
        .and_then(|c| c.process())
        .map(|p| p.row_facts());
    let jobs = session::running_ids(front.jobs(), sid);
    let waits = cell
        .as_ref()
        .is_some_and(|c| c.status(!jobs.is_empty()) == SessionStatus::Waiting);
    let (turn, working) = facts.as_ref().map_or_else(
        || (core.0, core.1 == SessionStatus::Busy),
        |f| (f.turn, f.working),
    );

    let mut holds = row_holds(&stored.holds);
    if holds.iter().any(|h| matches!(h, RowHold::Budget { .. })) {
        let now = used_up(front, sid).await;
        for hold in &mut holds {
            if let RowHold::Budget { limits, .. } = hold {
                limits.clone_from(&now);
            }
        }
    }

    let mut doing = None;
    let mut requests = Vec::new();
    let mut files = 0;
    if let Some(facts) = &facts {
        files = facts.files;
        if let Some((title, paths)) = &facts.doing {
            doing = Some(if private(front, &folder, title, paths).await {
                PRIVATE.to_owned()
            } else {
                redact(title)
            });
        }
        // a question shows its full text, so that the user knows what is allowed (only `redact`; nothing is stored)
        for r in &facts.requests {
            // a private file never gives its text, in a card too
            let (change, note) =
                if !r.change.is_empty() && private(front, &folder, &r.title, &r.paths).await {
                    (Vec::new(), Some(PRIVATE_CHANGE.to_owned()))
                } else {
                    (r.change.iter().map(|l| redact(l)).collect(), r.note.clone())
                };
            // the values that the card does not show can name a private file that its title does not
            let mut unshown = r.unshown.clone();
            let values = unshown.values.iter();
            let values = values.chain(unshown.outside_sandbox.iter().flatten());
            let words: Vec<&str> = values.map(String::as_str).collect();
            let words = format!("{} {}", r.title, words.join(" "));
            if unshown != session::NotShown::default()
                && private(front, &folder, &words, &r.paths).await
            {
                let outside = unshown.outside_sandbox.iter_mut().flatten();
                for v in unshown.values.iter_mut().chain(outside) {
                    *v = private_value(v);
                }
            }
            requests.push(RowRequest {
                unshown: unshown.values,
                outside_sandbox: unshown.outside_sandbox,
                change,
                note,
                id: r.id.clone(),
                title: redact(&r.title),
                kind: r.kind.clone(),
                detail: (!r.paths.is_empty()).then(|| redact(&r.paths.join(", "))),
                options: r.options.iter().filter_map(row_option).collect(),
            });
        }
    }
    let at = PathBuf::from(&folder);
    let branch = crate::clock::blocking(move |b| branch_of(b, &at))
        .await
        .unwrap_or_default();
    let label = label_of(listed);
    let needs_you =
        !requests.is_empty() || holds.iter().any(|h| matches!(h, RowHold::Budget { .. }));
    AgentRow {
        id: sid.clone(),
        name: label.name(),
        sign: label.sign,
        number: label.number,
        project: Some(project_in(listed)),
        folder,
        branch,
        task: listed.rec.5.clone(),
        life: row_life(&stored.life, last_lines),
        holds,
        turn,
        working,
        since: stored.since as f64 / 1000.0,
        doing,
        waiting_on: waits.then(|| jobs.join(",")),
        files,
        review: hub.list.review_of(sid),
        requests,
        queue: stored
            .queue
            .items()
            .map(|q| RowQueued {
                item: q.id,
                text: redact(&q.text),
            })
            .collect(),
        parent: listed.rec.8.clone(),
        title: None,
        program: None,
        needs_you,
    }
}

/// The rows of the agents of other programs: each session that runs in a terminal, and each agent connected from
/// there. A connected one and the session of the same process are one row, whose id stays `WORD:SESSION` when the
/// connection comes or goes. Numbered among the rows of their project in the list.
async fn outside_rows(front: &dyn Host, listed: &[store::Listed]) -> Vec<AgentRow> {
    let live = running::terminals(front).await;
    let mut bridges = front.outside().list();
    bridges.retain(|a| running::below(&live, a.peer).is_none());
    let mut projects = Vec::new();
    for t in &live {
        let folder = t.run.cwd.clone().unwrap_or_default();
        let project = match folder.is_empty() {
            true => String::new(),
            false => project_of(front, &folder).await,
        };
        projects.push((folder, project));
    }
    let mut labels: BTreeMap<String, Vec<Label>> = BTreeMap::new();
    for l in listed {
        labels.entry(project_in(l)).or_default().push(label_of(l));
    }
    let mut rows: Vec<AgentRow> = bridges
        .into_iter()
        .map(|a| {
            let folder = a.root.to_string_lossy().into_owned();
            let project = a.project.clone().unwrap_or_else(|| folder.clone());
            let base = names::base_of_kind(&a.kind);
            let others = labels.entry(project.clone()).or_default();
            let label = names::label(&base, others);
            others.push(label.clone());
            AgentRow {
                id: a.id,
                name: label.name(),
                sign: label.sign,
                number: label.number,
                project: Some(project),
                folder,
                branch: None,
                task: None,
                life: RowLife::Outside {
                    at: RowWhere::Terminal,
                    now: RowNow::Unknown,
                },
                holds: Vec::new(),
                turn: 0,
                working: false,
                since: a.since as f64,
                doing: None,
                waiting_on: None,
                files: 0,
                review: 0,
                requests: Vec::new(),
                queue: Vec::new(),
                parent: None,
                title: None,
                program: None,
                needs_you: false,
            }
        })
        .collect();
    for (t, (folder, project)) in live.into_iter().zip(projects) {
        let program = fylgja::past::program_of(t.provider);
        let others = labels.entry(project.clone()).or_default();
        let label = names::label(&program.name, others);
        others.push(label.clone());
        let now = match t.run.now {
            Now::Works => RowNow::Works,
            Now::Waits => RowNow::Waits,
            Now::Ready => RowNow::Ready,
            Now::Unknown => RowNow::Unknown,
        };
        let at = match t.run.background {
            true => RowWhere::Background,
            false => RowWhere::Terminal,
        };
        let since = i32::try_from(t.run.pid)
            .ok()
            .and_then(|p| stofn::peer::start_of(p).ok());
        rows.push(AgentRow {
            id: format!("{}:{}", program.word, t.run.session),
            name: label.name(),
            sign: label.sign,
            number: label.number,
            project: Some(project),
            folder,
            branch: None,
            task: None,
            life: RowLife::Outside { at, now },
            holds: Vec::new(),
            turn: 0,
            // drgnx does not count another program's work as its own
            working: false,
            since: since.unwrap_or_default(),
            doing: None,
            waiting_on: None,
            files: 0,
            review: 0,
            requests: Vec::new(),
            queue: Vec::new(),
            parent: None,
            title: t.title,
            program: Some(program),
            needs_you: false,
        });
    }
    rows
}

/// `agents/rows`.
pub async fn rows(front: &dyn Host, p: RowsParams) -> Result<Rows, Error> {
    let hub = front.agent_hub();
    // the place before the read, so that no change is missed
    let (instance, version) = hub.list.cursor();
    let project = match &p.project {
        Some(folder) => Some(project_of(front, folder.as_str()).await),
        None => None,
    };
    let ids: Option<BTreeSet<&str>> = p
        .ids
        .as_ref()
        .map(|ids| ids.0.iter().map(|i| i.as_str()).collect());
    let listed = store::listed(db(hub)?, true).await.map_err(internal)?;
    let mut here = Vec::new();
    let mut others: BTreeMap<String, Elsewhere> = BTreeMap::new();
    let mut take = |row: AgentRow, others: &mut BTreeMap<String, Elsewhere>| {
        let of = row.project.clone().unwrap_or_default();
        if project.as_ref().is_some_and(|p| *p != of) {
            if row.needs_you {
                others
                    .entry(of.clone())
                    .or_insert_with(|| Elsewhere {
                        project: of,
                        folder: row.folder.clone(),
                        needs_you: 0,
                    })
                    .needs_you += 1;
            }
        } else if ids.as_ref().is_none_or(|ids| ids.contains(row.id.as_str())) {
            here.push(row);
        }
    };
    let last_lines = front
        .settings()
        .defined_value("agents.panel.last-lines")
        .and_then(|v| v.as_u64())
        .map_or(LAST_LINES, |n| n as usize);
    for l in &listed {
        take(row(front, hub, l, last_lines).await, &mut others);
    }
    for outside in outside_rows(front, &listed).await {
        take(outside, &mut others);
    }
    Ok(Rows {
        instance,
        version,
        project,
        rows: here,
        others: others.into_values().collect(),
        unwatched: front.past().unwatched(),
    })
}

/// The checkouts of the repository that FOLDER is in, FOLDER first, then the linked worktrees that are there; only FOLDER
/// when it is in none.
fn checkouts(b: &saman::Blocking, folder: &Path) -> Vec<StartFolder> {
    let mut all = vec![folder.to_path_buf()];
    let git = folder
        .ancestors()
        .find_map(|at| stofn::gitdirs::git_dirs(b, at));
    let linked = git.and_then(|(_, common)| eitri::fs::read_dir(b, common.join("worktrees")).ok());
    let mut linked: Vec<PathBuf> = linked
        .into_iter()
        .flatten()
        .filter_map(|e| eitri::read_string(b, &e.ok()?.path().join("gitdir"), 4096).ok())
        .filter_map(|text| Some(Path::new(text.trim_end()).parent()?.to_path_buf()))
        .filter(|at| at != folder && eitri::fs::is_dir(b, at))
        .collect();
    linked.sort();
    all.append(&mut linked);
    all.into_iter()
        .map(|at| StartFolder {
            branch: branch_of(b, &at),
            path: at.to_string_lossy().into_owned(),
            last: false,
        })
        .collect()
}

/// The profile and the folder of the last session that the user started in PROJECT, as its row has them.
async fn last_start(hub: &crate::Hub, project: &str) -> Option<(String, String)> {
    let listed = match store::listed(hub.db()?, false).await {
        Ok(listed) => listed,
        Err(e) => {
            tracing::warn!("the last agent of a project not read: {e}");
            return None;
        }
    };
    let last = listed
        .into_iter()
        .rev()
        .find(|l| l.rec.3 == "chat" && l.rec.8.is_none() && project_in(l) == project)?;
    Some((last.rec.2, last.rec.4))
}

/// `agents/profiles`: read from the settings, and for a project from its folders and its last session; no program is
/// started.
pub async fn profiles(front: &dyn Host, p: ProfilesParams) -> Result<Profiles, Error> {
    /// The agent's own program, when PROGRAM is one that drgnx talks to it with.
    fn bridge_of(program: &str) -> Option<&'static str> {
        match program.rsplit('/').next()? {
            "claude-agent-acp" => Some("claude"),
            "codex-acp" => Some("codex"),
            _ => None,
        }
    }

    let (mut folders, mut last) = (Vec::new(), None);
    if let Some(folder) = p.project {
        let project = project_of(front, folder.as_str()).await;
        last = last_start(front.agent_hub(), &project).await;
        folders = crate::clock::blocking(move |b| checkouts(b, Path::new(folder.as_str())))
            .await
            .map_err(internal)?;
        let at = last
            .as_ref()
            .and_then(|(_, cwd)| folders.iter().position(|f| f.path == *cwd));
        if let Some(first) = folders.get_mut(at.unwrap_or_default()) {
            first.last = true;
        }
    }
    let all = front.settings().all_profiles();
    let login = front.login_env();
    let no_key: Vec<Option<String>> = all
        .iter()
        .map(|p| {
            let chain = front.settings().gateway_chain(p);
            let chain: Vec<String> = chain.into_iter().map(|(provider, _)| provider).collect();
            let keyless = front.keyless(&chain);
            (!keyless.is_empty()).then(|| keyless.join(", "))
        })
        .collect();
    let search = front.shell_env().var_os("PATH");
    let programs: Vec<Option<String>> = all.iter().map(|p| p.command.first().cloned()).collect();
    let (installed, bridged): (Vec<bool>, Vec<bool>) = crate::clock::blocking(move |b| {
        let found = |p: &str| {
            if p.contains('/') {
                eitri::fs::is_file(b, p)
            } else {
                crate::net::on_path(b, search.clone(), p).is_some()
            }
        };
        programs
            .iter()
            .map(|p| {
                let here = p.as_deref().is_some_and(found);
                let own = p.as_deref().and_then(bridge_of);
                (here, !here && own.is_some_and(found))
            })
            .unzip()
    })
    .await
    .unwrap_or_default();
    // whether the keyring's guard can serve a keyring sign-in: one question for all such profiles, and only when the
    // program of one is there
    let asks = all
        .iter()
        .zip(&installed)
        .any(|(p, here)| *here && crate::lock::keyring_sign_in(p));
    let keyring = if asks {
        let shell = front.shell_env();
        let vars = crate::agy_guard::bus_vars(|k| shell.var_os(k));
        let hub = std::env::current_exe().map_err(internal)?;
        crate::agy_guard::check(hub, vars).await.err()
    } else {
        None
    };
    let cannot: Vec<Option<String>> = all
        .iter()
        .map(|p| {
            if crate::lock::no_sign_in(p) {
                Some(crate::agy_guard::no_sign_in_why().to_owned())
            } else if crate::lock::keyring_sign_in(p) {
                keyring.map(str::to_owned)
            } else {
                None
            }
        })
        .collect();
    let named = |name: &str| all.iter().position(|p| p.name == name);
    // the one that the user started last, else Claude, else the first: of the ones that can start
    let here = |i: &usize| installed.get(*i).copied().unwrap_or_default();
    let signs = |i: &usize| cannot.get(*i).is_some_and(Option::is_none);
    let can = |i: &usize| here(i) && signs(i) && no_key.get(*i).is_some_and(Option::is_none);
    let last = last.and_then(|(profile, _)| named(&profile));
    let claude = named("claude");
    let default = last
        .filter(can)
        .or_else(|| claude.filter(can))
        .or_else(|| (0..all.len()).find(can))
        .or(last)
        .or(claude)
        .unwrap_or_default();
    Ok(Profiles {
        folders,
        reading: login.first,
        unread: login.unread,
        profiles: all
            .iter()
            .zip(installed)
            .zip(no_key)
            .zip(bridged)
            .zip(&cannot)
            .enumerate()
            .map(
                |(i, ((((p, installed), no_key), bridged), cannot))| ProfileRow {
                    name: p.name.clone(),
                    word: names::base_of(p),
                    sign: names::sign_of(&names::base_of(p), &[]),
                    provider: p
                        .provider()
                        .and_then(|v| serde_json::to_value(v).ok())
                        .and_then(|v| v.as_str().map(str::to_owned)),
                    model: p.model.clone(),
                    default: i == default,
                    installed,
                    program: p.command.first().filter(|_| !installed).cloned(),
                    bridged,
                    no_key,
                    no_sign_in: cannot.clone(),
                },
            )
            .collect(),
    })
}

/// `agents/forget`: an ended session's row leaves the list.
pub async fn forget(front: &dyn Host, sid: &str) -> Result<bool, Error> {
    let hub = front.agent_hub();
    let db = db(hub)?;
    let listed = store::listed(db, true).await.map_err(internal)?;
    let Some(found) = listed.iter().find(|l| l.rec.0 == sid) else {
        return Ok(false);
    };
    if hub.find_cell(sid).is_ok() || !matches!(found.row.life, Life::Ended { .. }) {
        return Err(invalid(
            "session",
            "the session has not ended: end it first",
        ));
    }
    let left = store::set_meta_key(db, sid, "unlisted", Value::Bool(true))
        .await
        .map_err(internal)?;
    hub.list.changed([sid.to_owned()]);
    Ok(left)
}

/// The session SID, when it has ended, is one with no process again, in the list: its user goes on with its conversation.
/// Nothing happens for a session that has not ended. One whose conversation is being deleted stays ended.
pub(crate) async fn reopen(front: &dyn Host, sid: &str) -> Result<(), Error> {
    let hub = front.agent_hub();
    if hub.find_cell(sid).is_ok() {
        return Ok(());
    }
    let db = db(hub)?;
    // a second one that comes meanwhile finds the row as this one leaves it
    let _claim = hub.list.claim_start(sid).await;
    let Some(row) = store::read(db, sid).await.map_err(internal)? else {
        return Err(session::no_session(sid));
    };
    let Some(row) = life::reopened(&row, session::now_ms()) else {
        return Ok(());
    };
    let meta = store::read_meta(db, sid).await.map_err(internal)?;
    if meta["deleting"].as_bool() == Some(true) {
        return Err(session::no_session(sid));
    }
    store::relist(db, sid).await.map_err(internal)?;
    store::write(db, sid, &row, None).await.map_err(internal)?;
    hub.list.changed([sid.to_owned()]);
    Ok(())
}

/// The rows with no label (made before rows had one, or by a start that was cut off): each gets its own.
pub(crate) async fn label_unlabelled(front: &dyn Host) {
    let hub = front.agent_hub();
    let Some(db) = hub.db() else { return };
    let listed = match store::listed(db, true).await {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!("the sessions' names not made: {e}");
            return;
        }
    };
    let profiles = front.settings().all_profiles();
    for l in listed.iter().filter(|l| l.meta["label"].is_null()) {
        let sid = l.rec.0.clone();
        let naming = store::Naming {
            project: project_of(front, &l.rec.4).await,
            base: profiles
                .iter()
                .find(|p| p.name == l.rec.2)
                .map_or_else(|| l.rec.2.clone(), names::base_of),
            request: None,
        };
        if let Err(e) = db.write(move |c| store::label_row(c, &sid, naming)).await {
            tracing::warn!(sid = l.rec.0, "the session's name not made: {e}");
        }
    }
}

/// The transcripts of this hub.
pub(crate) fn transcripts(front: &dyn Host) -> Result<transcript::Store, Error> {
    let writes = front.agent_hub().transcript_writes.clone();
    front
        .dirs()
        .get()
        .map(|d| transcript::Store::new(&d.hub, writes))
        .ok_or_else(|| internal("the hub has no state folder"))
}

/// Every saved conversation, the newest first: each transcript file, with its row when it has one.
pub(crate) async fn saved(front: &dyn Host) -> Result<Vec<Conversation>, Error> {
    let hub = front.agent_hub();
    let store_of = transcripts(front)?;
    let listed = store::listed(db(hub)?, false).await.map_err(internal)?;
    let rows: HashMap<String, store::Listed> =
        listed.into_iter().map(|l| (l.rec.0.clone(), l)).collect();
    let files = crate::clock::blocking(move |b| -> std::io::Result<Vec<(String, f64, String)>> {
        Ok(store_of
            .sessions(b)?
            .into_iter()
            .map(|(sid, at)| {
                let title = store_of.first_message(b, &sid).unwrap_or_default();
                (sid, at, title)
            })
            .collect())
    })
    .await
    .map_err(internal)?
    .map_err(internal)?;
    let mut all: Vec<Conversation> = files
        .into_iter()
        .map(|(sid, at, title)| {
            let row = rows.get(&sid);
            let lives = hub.find_cell(&sid).is_ok()
                || row.is_some_and(|l| !matches!(l.row.life, Life::Ended { .. }));
            let label = row.filter(|l| !l.meta["label"].is_null()).map(label_of);
            Conversation {
                title,
                name: label.as_ref().map(Label::name),
                number: label.as_ref().map(|l| l.number),
                sign: label.map(|l| l.sign),
                project: row.map(project_in),
                folder: row.map(|l| l.rec.4.clone()),
                task: row.and_then(|l| l.rec.5.clone()),
                at,
                lives,
                session: sid,
            }
        })
        .collect();
    all.sort_by(|a, b| {
        b.at.total_cmp(&a.at)
            .then_with(|| a.session.cmp(&b.session))
    });
    Ok(all)
}

/// `agents/conversation/list`.
pub async fn conversations(
    front: &dyn Host,
    c: &Caller,
    p: ConversationsParams,
) -> Result<Conversations, Error> {
    // the titles of saved conversations are the user's
    crate::past::users_only(c)?;
    let mut all = saved(front).await?;
    if p.none == Some(true) {
        all.retain(|c| c.project.is_none());
    } else if let Some(folder) = &p.project {
        let project = project_of(front, folder.as_str()).await;
        all.retain(|c| c.project.as_deref() == Some(&project));
    }
    let count = u32::try_from(all.len()).unwrap_or(u32::MAX);
    all.truncate(CONVERSATIONS);
    Ok(Conversations {
        conversations: all,
        count,
    })
}

/// SID's conversation and its row, gone.  The row is marked first and goes last: a crash between them is finished at
/// the next start ([`finish_deletes`]).
async fn erase(front: &dyn Host, sid: &str) -> Result<(), Error> {
    let db = db(front.agent_hub())?;
    store::set_meta_key(db, sid, "deleting", Value::Bool(true))
        .await
        .map_err(internal)?;
    let store_of = transcripts(front)?;
    let id = sid.to_owned();
    crate::clock::blocking(move |b| store_of.delete(b, &id))
        .await
        .map_err(internal)?
        .map_err(internal)?;
    crate::session::retire_grants(&front.writer().db, sid).await;
    // the program's files of a conversation that went on here
    if let Some(dirs) = front.dirs().get() {
        let kept = dromi::kept_dir(&dirs.hub, sid);
        let note = dromi::not_kept(&dirs.hub, sid);
        crate::clock::blocking(move |b| {
            // most conversations have no note of a copy that failed
            let _absent = eitri::fs::remove_file(b, &note);
            match eitri::fs::remove_dir_all(b, &kept) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            }
        })
        .await
        .map_err(internal)?
        .map_err(internal)?;
    }
    // the answers of the conversation keep no command
    let session = sid.to_owned();
    front
        .writer()
        .write(&crate::runner::user(), "cards/empty", move |tx| {
            norn::write::cards::card_empty_session(tx, &session)
        })
        .await
        .map_err(internal)?;
    store::delete_session(db, sid).await.map_err(internal)
}

/// `agents/conversation/delete`, the one end of a conversation.
pub async fn delete(front: &dyn Host, p: DeleteParams) -> Result<Deleted, Error> {
    let all = saved(front).await?;
    let chosen: Vec<&Conversation> = if let Some(ids) = &p.sessions {
        let ids: BTreeSet<&str> = ids.0.iter().map(|i| i.as_str()).collect();
        let chosen: Vec<&Conversation> = all
            .iter()
            .filter(|c| ids.contains(c.session.as_str()))
            .collect();
        if chosen.iter().any(|c| c.lives) {
            return Err(invalid(
                "sessions",
                "a session that has not ended keeps its conversation",
            ));
        }
        chosen
    } else {
        let project = match &p.project {
            Some(folder) => Some(project_of(front, folder.as_str()).await),
            None => None,
        };
        all.iter()
            .filter(|c| !c.lives)
            .filter(|c| project.is_none() || c.project == project)
            .collect()
    };
    let count = u32::try_from(chosen.len()).unwrap_or(u32::MAX);
    if count != p.count {
        let error = invalid(
            "count",
            format!("there are {count} conversations to delete"),
        );
        return Err(
            match serde_json::to_value(RefusalData::CountChanged { count }) {
                Ok(data) => error.with_data(data),
                Err(_) => error,
            },
        );
    }
    let ids: Vec<String> = chosen.iter().map(|c| c.session.clone()).collect();
    for sid in &ids {
        erase(front, sid).await?;
    }
    front.agent_hub().list.changed(ids);
    Ok(Deleted { deleted: count })
}

/// The deletes that a crash cut off are finished.
pub(crate) async fn finish_deletes(front: &dyn Host) {
    let Some(db) = front.agent_hub().db() else {
        return;
    };
    let cut = match store::listed(db, false).await {
        Ok(l) => l
            .into_iter()
            .filter(|l| l.meta["deleting"].as_bool() == Some(true)),
        Err(e) => {
            tracing::warn!("the conversations being deleted not read: {e}");
            return;
        }
    };
    for l in cut {
        if let Err(e) = erase(front, &l.rec.0).await {
            tracing::warn!(sid = l.rec.0, "a conversation not deleted: {}", e.message);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(source: Source) -> Hold {
        Hold::Held { source }
    }

    fn budget(pausing: bool) -> RowHold {
        RowHold::Budget {
            pausing,
            limits: Vec::new(),
        }
    }

    #[test]
    fn each_hold_has_its_own_reason_in_the_row() {
        let error = |kind| Hold::Error { kind };
        let holds = [
            (held(Source::Wheel), RowHold::TookOver { pausing: false }),
            (
                Hold::Wheel {
                    wheel: WheelHold::Taking,
                },
                RowHold::TookOver { pausing: true },
            ),
            (held(Source::Budget), budget(false)),
            (held(Source::Stop), RowHold::Stopped { pausing: false }),
            (held(Source::User), RowHold::Stopped { pausing: false }),
            (
                held(Source::Manager),
                RowHold::Paused {
                    by: RowPauser::Manager,
                    pausing: false,
                },
            ),
            (
                held(Source::Supervisor),
                RowHold::Paused {
                    by: RowPauser::Supervisor,
                    pausing: false,
                },
            ),
            (
                held(Source::Move),
                RowHold::Moves {
                    why: RowMoves::Move,
                    pausing: false,
                },
            ),
            (
                held(Source::Revert),
                RowHold::Moves {
                    why: RowMoves::Revert,
                    pausing: false,
                },
            ),
            (held(Source::Hub), RowHold::WaitsForJob { pausing: false }),
            (
                Hold::Pausing {
                    source: Source::Budget,
                },
                budget(true),
            ),
            (
                error(ErrorKind::Prompt),
                RowHold::Failed {
                    kind: RowFail::Refused,
                },
            ),
            (
                error(ErrorKind::Cancelled),
                RowHold::Failed { kind: RowFail::Cut },
            ),
            (
                error(ErrorKind::NotSent),
                RowHold::Failed {
                    kind: RowFail::NotSent,
                },
            ),
        ];
        for (hold, row) in holds {
            assert_eq!(row_holds([&hold]), [row], "{hold:?}");
        }
    }

    #[test]
    fn of_two_holds_the_one_that_only_you_can_end_shows_first() {
        let holds = [
            held(Source::Hub),
            held(Source::Stop),
            held(Source::Budget),
            held(Source::Wheel),
        ];
        assert_eq!(
            row_holds(&holds),
            [
                RowHold::TookOver { pausing: false },
                budget(false),
                RowHold::Stopped { pausing: false },
                RowHold::WaitsForJob { pausing: false },
            ]
        );
    }

    #[test]
    fn a_detached_session_says_what_it_does() {
        for (swap, said) in [
            (life::SwapKind::Rewind, RowSwap::Rewind),
            (life::SwapKind::Rotate, RowSwap::Rotate),
            (life::SwapKind::Move, RowSwap::Move),
        ] {
            let life = Life::Detached {
                epoch: 1,
                swap,
                deadline: 2,
            };
            assert_eq!(row_life(&life, LAST_LINES), RowLife::Changes { swap: said });
        }
    }

    #[test]
    fn an_ended_program_shows_as_many_last_lines_as_the_setting() {
        let text: String = (1..=12).map(|n| format!("line {n}\n")).collect();
        // made here, so that no file has the shape of a key
        let key = ["ghp_", "abcdefghijklmnopqrstuvwxyz0123456789"].concat();
        let life = Life::Exited {
            exit: crate::session::life::AgentExit {
                stderr_tail: format!("{text}token {key}\n"),
                ..Default::default()
            },
            at: 0,
        };
        let RowLife::ProgramEnded { last, .. } = row_life(&life, 10) else {
            panic!("not an ended program");
        };
        assert_eq!(last.len(), 10);
        assert_eq!(last[0], "line 4");
        assert!(!last[9].contains("ghp_"), "{}", last[9]);
    }
}

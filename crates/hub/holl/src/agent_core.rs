//! The agent core's methods, routed: every method of the agent system, and `agents/*` and `job/*` (which the hub now
//! serves itself), go to the function of the module that serves it.  A module fills its own functions and state
//! ([`Core`]'s field), never this match.
//!
//! | Methods | Module |
//! |---|---|
//! | `agents/{list,start,get,stop,kill,permission,do}` | [`crate::agents::session`] |
//! | `agents/send` | [`crate::agents::session`] |
//! | `agents/move` | [`crate::agents::session`] |
//! | `agents/probe` | [`crate::agents::probe`] |
//! | `messages/retract` | [`crate::agents::deliver`] |
//! | `agents/role`, `agents/slice` | [`crate::manager`] |
//! | `exec/*` | [`crate::exec`] |
//! | `job/{propose,start-task,approve,order,block,unblock,stop,status}` | [`crate::runner`] |
//! | `job/{card,reply,dismiss,reassign,resume}` | [`crate::runner`] |
//! | `matrix/*`, `presence/set` | [`crate::matrix_gate`] |
//! | `plans/*`, `reports/get`, `decisions/effects` | [`crate::runner::effects`] |
//! | `brief/*` | [`crate::brief`] |
//! | `timeline/get` | [`crate::timeline`] |
//! | `budget/*`, `pace/get` | [`crate::budget`] |
//! | `forecast/*` | [`crate::forecast`] |
//! | `say/*` | [`crate::say`] |
//! | `records/{import,status}` | [`crate::records`] |
//! | `records/{proposals,decide}` | [`crate::records`] |
//! | `outside/{bind,unbind,bindings}` | [`crate::outside`] |
//! | `machines/{report,list}` | [`crate::work::machines`] |
//! | `comments/{add,reply,list,resolve}` | [`crate::work::comments`] |
//! | `runners/*` | [`crate::runners::methods`] |
//! | `plugins/*` | [`crate::plugins`] |
//! | `work/conclusions` | [`crate::work::conclusions`] |
//! | `agents/presence/{subscribe,get}` | [`crate::work::presence`] |
//! | `agents/buffer/{watch,unwatch}` | [`crate::editor`] |
//! | `work/{files,hunks,file-at}` | [`crate::work::edits`] |
//! | `work/target/set` | [`crate::work::target`] |

use crate::dispatch::Caller;
use crate::front::Front;
use runstav::methods::Params;
use runstav::registry::Class;
use runstav::wire::Error;
use serde::Serialize;
use serde_json::{Value, json};
use stofn::arm;

/// The agent core's state, one part per module; each task fills its own part (its `Default` stays the way the
/// front makes it: a part that needs the store or the settings takes them from the [`Front`] its functions get).
#[derive(Default)]
pub struct Core {
    /// The operation list of the review and the undo, opened at its first use ([`crate::review`]).
    pub operations: std::sync::Arc<laekr::ops::Slot>,
    pub agents: crate::agents::Hub,
    pub exec: crate::exec::Runner,
    /// The job keys the user handed over, in memory only, and their audit (`runners/keys`).
    pub job_keys: std::sync::Arc<crate::runners::keys::Keys>,
    /// Their names as the jobs service is told them.
    pub job_key_names: std::sync::Arc<crate::runners_port::keys::Names>,
    /// Moves with each change of the environment that the jobs service is told ([`crate::runners_port::shell`]).
    pub shell_moved: std::sync::Arc<tokio::sync::watch::Sender<u64>>,
    /// The hub's own reads of the login shell, which put its variables into the shell environment.
    pub(crate) login_env: crate::login_env::LoginEnv,
    pub runs: crate::runner::Runs,
    pub matrix: crate::matrix_gate::MatrixGate,
    pub timeline: crate::timeline::Timeline,
    pub budgets: crate::budget::Budgets,
    pub supervisor: crate::supervisor::Supervisor,
    pub briefs: crate::brief::Briefs,
    pub manager: crate::manager::Managers,
    pub records: crate::records::Mirrors,
    /// The other CLIs' past sessions ([`crate::agents::past`]).
    pub past: std::sync::Arc<crate::agents::past::History>,
    pub machines: crate::work::machines::Machines,
    /// The runners' registry ([`crate::runners::methods`]).
    pub runners: crate::runners::methods::Hub,
    /// The installed plugins and the user's approvals ([`crate::plugins`]).
    pub plugins: crate::plugins::Plugins,
    /// The sessions' current asks and what links to them ([`crate::work::asks`]).
    pub asks: crate::work::asks::Asks,
    /// The conclusions' step stamps ([`crate::work::conclusions`]).
    pub stamps: std::sync::Arc<crate::work::conclusions::Stamps>,
    /// Who is in which file now ([`crate::work::presence`]).
    pub presence: std::sync::Arc<crate::work::presence::Live>,
    /// The remote git commands running ([`laekr::git_actions`]).
    pub git: laekr::git_actions::Remotes,
    /// The editors' buffer views: the agents in each watched buffer ([`crate::editor`]).
    pub buffers: std::sync::Arc<crate::editor::Buffers>,
    /// The files shell steps opened, from Gleipnir's tracer ([`crate::work::trace`]).
    pub traces: std::sync::Arc<crate::work::trace::Traces>,
    /// The conflict predictor: two worktrees' changes to one file merged ahead of time ([`crate::runner::predict`]).
    pub predict: std::sync::Arc<crate::runner::predict::Live>,
    /// The huddles: two agents' positions on a clash, for the user ([`crate::runner::huddle`]).
    pub huddles: std::sync::Arc<crate::runner::huddle::Huddles>,
    /// The worktrees a revert, a redo or a take runs in, one at a time each ([`laekr::undo`]).
    pub reverts: laekr::undo::revert::Reverts,
    /// How far the task is that keeps the held checkouts in their projects' watchers ([`laekr::streams::tap`]).
    pub followed: laekr::streams::tap::Followed,
    /// The planning sessions of Say it and the channel to their shell ([`crate::say`]).
    pub say: crate::say::Say,
    /// The terminals' workers and where their patches go ([`crate::term`]).
    pub terms: crate::term::Terms,
    /// The outside bridges attached now: every gate and scope lookup of an `ext:` caller asks it ([`crate::outside`]).
    pub outside: crate::outside::Bound,
}

fn answer<T: Serialize>(r: Result<T, Error>) -> Result<Value, Error> {
    r.map(|v| json!(v))
}

/// `agents/list`, without the sessions that C may not see.
async fn listed(
    f: &Front,
    c: &Caller,
    reader: &Caller,
    p: runstav::methods::Empty,
) -> Result<Value, Error> {
    let mut list = crate::agents::session::list(f, c, p).await?;
    if let Some(sessions) = list.get_mut("sessions") {
        crate::agents::past::seen_by(f, reader, sessions).await?;
    }
    Ok(list)
}

/// `agents/rows`, without the rows that C may not see.
async fn rows(
    f: &Front,
    reader: &Caller,
    p: runstav::methods::agent_rows::RowsParams,
) -> Result<Value, Error> {
    let mut all = json!(crate::agents::agents_list::rows(f, p).await?);
    if let Some(rows) = all.get_mut("rows") {
        crate::agents::past::seen_by(f, reader, rows).await?;
    }
    Ok(all)
}

/// `agents/huddle/get`: not a huddle of a session whose text the reader may not read, since its replies are of that
/// session.
async fn huddle(
    f: &Front,
    c: &Caller,
    reader: &Caller,
    p: runstav::methods::agents::ById,
) -> Result<Value, Error> {
    let huddle = crate::runner::huddle::get(f, c, p).await?;
    for sid in &huddle.participants {
        crate::agents::past::may_read_session(f, reader, sid).await?;
    }
    Ok(json!(huddle))
}

/// The session whose text P asks for.
fn read_of(p: &Params) -> Option<&str> {
    match p {
        Params::AgentsGet(p) => Some(p.id.as_str()),
        Params::AgentsSlice(p) => Some(p.id.as_str()),
        Params::AgentsEntriesSubscribe(p) => Some(p.session.as_str()),
        Params::AgentsToolInput(p) => Some(p.session.as_str()),
        Params::AgentsToolOutput(p) => Some(p.id.as_str()),
        Params::AgentsBackgroundOutput(p) => Some(p.id.as_str()),
        Params::AgentsTalkOpen(p) => Some(p.session.as_str()),
        Params::AgentsTalkPage(p) => Some(p.session.as_str()),
        Params::AgentsTalkBlock(p) => Some(p.session.as_str()),
        Params::AgentsExplain(p) => Some(p.id.as_str()),
        Params::AgentsCompactPreview(p) => Some(p.id.as_str()),
        Params::AgentsGrants(p) => Some(p.id.as_str()),
        Params::HistoryFork(p) => Some(p.session.as_str()),
        Params::AgentsFollow(p) => Some(p.session.as_str()),
        _ => None,
    }
}

/// Who reads what the call P of session S asks for: a program of an agent reads as an agent does, also when its
/// connection is the user's (it proved the hub's key file). The origin is asked only for a call that reads sessions.
pub(crate) fn reader(front: &Front, s: &crate::hello::Session, c: &Caller, p: &Params) -> Caller {
    let reads = read_of(p).is_some()
        || matches!(
            p,
            Params::AgentsList(_) | Params::AgentsRows(_) | Params::AgentsHuddleGet(_)
        );
    let mut reader = c.clone();
    if reads && c.class == Class::User && front.origin(s).agent_behind().is_some() {
        reader.class = Class::Agent;
    }
    reader
}

/// P served by the agent core for a call that no connection's origin stands behind, or handed back.
pub async fn serve(
    front: &Front,
    caller: &Caller,
    p: Params,
) -> Result<Result<Value, Error>, Box<Params>> {
    serve_for(front, caller, caller, p).await
}

/// P served by the agent core, or handed back (not one of its methods). READER is who gets what a session says
/// ([`reader`]).
pub(crate) async fn serve_for(
    front: &Front,
    caller: &Caller,
    reader: &Caller,
    p: Params,
) -> Result<Result<Value, Error>, Box<Params>> {
    use crate::{
        agents, brief, budget, forecast, manager, matrix_gate, records, runner, runners, say,
        timeline, work,
    };
    let (f, c) = (front, caller);
    // the old undo is switched off until the new one is built (step 5 of the edit system design removes this)
    if matches!(
        p,
        Params::HistoryRevertPreview(_)
            | Params::HistoryRevertApply(_)
            | Params::HistoryRevertHunk(_)
            | Params::HistoryTake(_)
            | Params::HistoryRedo(_)
    ) && let Some(off) = laekr::undo::old_undo_refusal()
    {
        return Ok(Err(off));
    }
    // what a session says, for a program: not one that went on from a terminal
    if let Some(sid) = read_of(&p)
        && let Err(e) = agents::past::may_read_session(f, reader, sid).await
    {
        return Ok(Err(e));
    }
    Ok(match p {
        Params::AgentsList(p) => arm!(answer(listed(f, c, reader, p).await)),
        Params::AgentsRows(p) => {
            // the rows carry each session's files to review, which the open of the list says
            if let Err(e) = crate::review::operations(f).await {
                tracing::warn!("the operation list is not open: {}", e.message());
            }
            arm!(rows(f, reader, p).await)
        }
        p @ (Params::ReviewFilesOf(_)
        | Params::ReviewFile(_)
        | Params::ReviewKeep(_)
        | Params::ReviewUnkeep(_)
        | Params::ReviewUndo(_)
        | Params::ReviewTakeBack(_)
        | Params::ReviewKeptTexts(_)
        | Params::ReviewKeptText(_)
        | Params::UndoCard(_)
        | Params::UndoStart(_)
        | Params::UndoStop(_)
        | Params::UndoContinue(_)
        | Params::UndoState(_)
        | Params::UndoRunsOf(_)
        | Params::UndoSeen(_)
        | Params::UndoTurns(_)
        | Params::UndoTold(_)
        | Params::UndoUntell(_)) => arm!(answer(laekr::review::serve(f, p).await)),
        Params::AgentsProfiles(p) => {
            arm!(answer(agents::agents_list::profiles(f, p).await))
        }
        Params::AgentsForget(p) => arm!(answer(
            agents::agents_list::forget(f, p.session.as_str()).await
        )),
        Params::AgentsConversationList(p) => {
            arm!(answer(agents::agents_list::conversations(f, c, p).await))
        }
        Params::AgentsEnded(p) => arm!(answer(agents::ended::ended(f, c, p).await)),
        Params::AgentsConversationDelete(p) => {
            arm!(answer(agents::agents_list::delete(f, p).await))
        }
        Params::AgentsConversationClean(p) => {
            arm!(answer(agents::transcript_clean::clean(f, p).await))
        }
        Params::AgentsTalkOpen(p) => arm!(answer(agents::session::talk_open(f, c, p).await)),
        Params::AgentsTalkPage(p) => arm!(answer(agents::session::talk_page(f, c, p).await)),
        Params::AgentsTalkBlock(p) => arm!(answer(agents::session::talk_block(f, c, p).await)),
        Params::AgentsTalkClose(p) => answer(agents::session::talk_close(f, c, p)),
        Params::AgentsTalkFocus(p) => answer(agents::session::talk_focus(f, c, p)),
        Params::AgentsStart(p) => arm!(answer(agents::session::start(f, c, p).await)),
        Params::AgentsGet(p) => arm!(answer(agents::session::get(f, c, p).await)),
        Params::AgentsSend(p) => arm!(answer(agents::session::send(f, c, p).await)),
        Params::AgentsStop(p) => arm!(answer(agents::session::stop(f, c, p).await)),
        Params::AgentsKill(p) => arm!(answer(agents::session::kill(f, c, p).await)),
        Params::AgentsResume(p) => arm!(answer(agents::session::resume(f, c, p).await)),
        Params::AgentsPermission(p) => arm!(answer(agents::session::permission(f, c, p).await)),
        Params::AgentsDo(p) => arm!(answer(agents::session::do_op(f, c, p).await)),
        Params::AgentsMove(p) => arm!(answer(agents::session::move_to(f, c, p).await)),
        Params::AgentsProbe(p) => arm!(answer(agents::probe::probe(f, c, p).await)),
        Params::AgentsHookSession(p) => {
            arm!(answer(crate::workbench::hook_session(f, c, p).await))
        }
        Params::AgentsHookCall(p) => {
            arm!(answer(crate::workbench::hook_call(f, c, p).await))
        }
        Params::AgentsIdCheck(_) => arm!(answer(crate::workbench::id_check(f).await)),
        Params::MessagesRetract(p) => arm!(answer(agents::deliver::retract(f, c, p).await)),
        Params::AgentsRole(p) => arm!(answer(manager::role(f, c, p).await)),
        Params::AgentsSlice(p) => arm!(answer(manager::slice(f, c, p).await)),
        Params::AgentsEntriesSubscribe(p) => answer(agents::session::entries_subscribe(f, c, p)),
        Params::AgentsEntriesUnsubscribe(p) => {
            answer(agents::session::entries_unsubscribe(f, c, p))
        }
        Params::AgentsToolInput(p) => answer(agents::session::tool_input(f, c, p)),
        Params::AgentsToolOutput(p) => answer(agents::session::tool_output(f, c, p)),
        Params::AgentsPause(p) => answer(agents::session::pause(f, c, p)),
        Params::AgentsBackgroundCancel(p) => {
            arm!(answer(
                agents::session::panel::background_cancel(f, c, p).await
            ))
        }
        Params::AgentsBackgroundOutput(p) => {
            answer(agents::session::panel::background_output(f, c, p))
        }
        Params::AgentsContextDrop(p) => {
            arm!(answer(agents::session::panel::context_drop(f, c, p).await))
        }
        Params::AgentsContextPin(p) => {
            arm!(answer(agents::session::panel::context_pin(f, c, p).await))
        }
        Params::AgentsConfig(p) => arm!(answer(agents::session::panel::config(f, c, p).await)),
        Params::AgentsExplain(p) => arm!(answer(agents::session::panel::explain(f, c, p).await)),
        Params::AgentsCompactPreview(p) => {
            arm!(answer(
                agents::session::panel::compact_preview(f, c, p).await
            ))
        }
        Params::AgentsHuddleStart(p) => arm!(answer(crate::runner::huddle::start(f, c, p).await)),
        Params::AgentsHuddleGet(p) => arm!(huddle(f, c, reader, p).await),
        Params::AgentsGrants(p) => answer(f.core.agents.grants(c, p.id.as_str())),
        Params::AgentsGrantsRevoke(p) => {
            arm!(answer(
                f.core.agents.revoke_grant(c, p.id.as_str(), &p.grant).await
            ))
        }
        Params::AgentsWheelTake(p) => arm!(answer(agents::session::wheel_take(f, c, p).await)),
        Params::AgentsWheelGive(p) => arm!(answer(agents::session::wheel_give(f, c, p).await)),
        Params::AgentsWheelSaved(p) => answer(agents::session::wheel_saved(f, c, p)),
        Params::AgentsPair(p) => arm!(answer(agents::session::pair(f, c, p).await)),
        Params::AgentsFollow(p) => answer(crate::editor::follow(f, c, p)),
        Params::AgentsUnfollow(p) => answer(crate::editor::unfollow(f, c, p)),
        Params::JobPropose(p) => arm!(answer(runner::propose(f, c, p).await)),
        Params::JobStartTask(p) => arm!(answer(runner::start_task(f, c, p).await)),
        Params::JobApprove(p) => arm!(answer(runner::approve(f, c, p).await)),
        Params::JobOrder(p) => arm!(answer(runner::order(f, c, p).await)),
        Params::JobBlock(p) => arm!(answer(runner::block(f, c, p).await)),
        Params::JobUnblock(p) => arm!(answer(runner::unblock(f, c, p).await)),
        Params::JobStop(p) => arm!(answer(runner::stop(f, c, p).await)),
        Params::JobStatus(p) => arm!(answer(runner::status(f, c, p).await)),
        Params::JobCard(p) => arm!(answer(runner::card(f, c, p).await)),
        Params::JobReply(p) => arm!(answer(runner::reply(f, c, p).await)),
        Params::JobDismiss(p) => arm!(answer(runner::dismiss(f, c, p).await)),
        Params::JobReassign(p) => arm!(answer(runner::reassign(f, c, p).await)),
        Params::JobResume(p) => arm!(answer(runner::resume(f, c, p).await)),
        Params::MatrixGet(p) => arm!(answer(matrix_gate::get(f, c, p).await)),
        Params::MatrixCheck(p) => arm!(answer(matrix_gate::check_method(f, c, p).await)),
        Params::PresenceSet(p) => arm!(answer(matrix_gate::presence(f, c, p).await)),
        Params::PlansGet(p) => arm!(answer(runner::effects::plans_get(f, c, p).await)),
        Params::PlansWrite(p) => arm!(answer(runner::effects::plans_write(f, c, p).await)),
        Params::ReportsGet(p) => arm!(answer(runner::effects::reports_get(f, c, p).await)),
        Params::DecisionsEffects(p) => {
            arm!(answer(runner::effects::decision_effects(f, c, p).await))
        }
        Params::DecisionsAccept(p) => {
            arm!(answer(runner::effects::decision_accept(f, c, p).await))
        }
        Params::BriefBuild(p) => arm!(answer(brief::build_method(f, c, p).await)),
        Params::BriefSet(p) => arm!(answer(brief::set(f, c, p).await)),
        Params::TimelineGet(p) => arm!(answer(timeline::get(f, c, p).await)),
        Params::BudgetGet(p) => arm!(answer(budget::get(f, c, p).await)),
        Params::BudgetTreePage(p) => arm!(answer(budget::tree(f, c, p).await)),
        Params::BudgetSet(p) => arm!(answer(budget::set(f, c, p).await)),
        Params::BudgetRaise(p) => arm!(answer(budget::raise(f, c, p).await)),
        Params::PaceGet(p) => arm!(answer(budget::pace(f, c, p).await)),
        Params::ForecastGet(p) => arm!(answer(forecast::get(f, c, p).await)),
        Params::ForecastPlan(p) => arm!(answer(forecast::plan(f, p).await)),
        Params::ForecastStart(p) => arm!(answer(forecast::start(f, c, p).await)),
        Params::ForecastSession(p) => arm!(answer(forecast::session(f, p).await)),
        Params::ForecastAccuracy(p) => arm!(answer(forecast::accuracy(f, p).await)),
        Params::SayStart(p) => arm!(answer(say::start(f, c, p).await)),
        Params::SayRevise(p) => arm!(answer(say::revise(f, c, p).await)),
        Params::SayEnd(p) => arm!(answer(say::end(f, c, p).await)),
        Params::RecordsImport(p) => arm!(answer(records::import(f, c, p).await)),
        Params::PastSearch(p) => arm!(answer(crate::agents::past::search(f, c, p).await)),
        Params::PastOpen(p) => arm!(answer(crate::agents::past::open(f, c, p).await)),
        Params::PastResume(p) => arm!(answer(crate::agents::past::resume(f, c, p).await)),
        Params::PastStatus(p) => arm!(answer(crate::agents::past::status(f, c, p).await)),
        Params::PastRescan(p) => arm!(answer(crate::agents::past::rescan(f, c, p).await)),
        Params::RecordsStatus(p) => arm!(answer(records::status(f, c, p).await)),
        Params::RecordsConflict(p) => arm!(answer(records::conflict(f, c, p).await)),
        Params::RecordsResolve(p) => arm!(answer(records::resolve(f, c, p).await)),
        Params::RecordsWrite(p) => arm!(answer(records::write::records_write(f, c, p).await)),
        Params::RecordsRead(p) => arm!(answer(records::read::records_read(f, c, p).await)),
        Params::RecordsForgetRoot(p) => arm!(answer(records::forget_root(f, c, p).await)),
        Params::RecordsAdopt(p) => arm!(answer(records::adopt_files(f, c, p).await)),
        Params::RecordsMirrors(p) => arm!(answer(records::mirrors(f, c, p).await)),
        Params::RecordsSaved(p) => arm!(answer(records::saved(f, c, p).await)),
        Params::RecordsWriteRefusal(p) => arm!(answer(records::only::write_refusal(f, c, p).await)),
        Params::RecordsClaim(p) => arm!(answer(records::claim(f, c, p).await)),
        Params::RecordsRelease(p) => arm!(answer(records::release(f, c, p).await)),
        Params::RecordsEdited(p) => arm!(answer(records::edited(f, c, p).await)),
        Params::QueueList(p) => arm!(answer(stjorn::merges::list(f, c, p).await)),
        Params::QueueWrite(p) => arm!(answer(stjorn::merges::write(f, c, p).await)),
        Params::LanesList(p) => arm!(answer(stjorn::lanes::list(f, c, p).await)),
        Params::LanesBrief(p) => arm!(answer(starf::work::brief::wire(f, c, p).await)),
        Params::FlakesList(p) => arm!(answer(stjorn::flakes::list(f, c, p).await)),
        Params::FlakesWrite(p) => arm!(answer(stjorn::flakes::write(f, c, p).await)),
        Params::RecordsMirrorKind(p) => arm!(answer(stjorn::memory::mirror_kind(f, c, p).await)),
        Params::MemoryWriteOp(p) => arm!(answer(stjorn::memory::write(f, c, p).await)),
        Params::MemoryReadOp(p) => arm!(answer(stjorn::memory::read(f, c, p).await)),
        Params::OutsideBind(p) => arm!(answer(crate::outside::bind(f, c, p).await)),
        Params::OutsideUnbind(p) => arm!(answer(crate::outside::unbind(f, c, p).await)),
        Params::OutsideBindings(p) => arm!(answer(crate::outside::list(f, c, p).await)),
        Params::MachinesReport(p) => arm!(answer(work::machines::report(f, c, p).await)),
        Params::MachinesMove(p) => arm!(answer(work::machines::move_to(f, c, p).await)),
        Params::CommentsAdd(p) => arm!(answer(work::comments::add(f, c, p).await)),
        Params::CommentsReply(p) => arm!(answer(work::comments::reply(f, c, p).await)),
        Params::CommentsList(p) => arm!(answer(work::comments::list(f, c, p).await)),
        Params::CommentsResolve(p) => arm!(answer(work::comments::resolve(f, c, p).await)),
        Params::MachinesList(p) => arm!(answer(work::machines::list(f, c, p).await)),
        Params::HistoryRevertPreview(p) => {
            arm!(answer(laekr::undo::revert::preview(f, c, p).await))
        }
        Params::HistoryRevertApply(p) => {
            arm!(answer(laekr::undo::revert::apply(f, c, p).await))
        }
        Params::HistoryFork(p) => arm!(answer(laekr::undo::branches::fork(f, c, p).await)),
        Params::HistoryForkDrop(p) => {
            arm!(answer(laekr::undo::branches::drop_fork(f, c, p).await))
        }
        Params::HistoryCompare(p) => arm!(answer(laekr::undo::branches::compare(f, c, p).await)),
        Params::HistoryBlame(p) => arm!(answer(laekr::streams::views::blame(f, c, p).await)),
        Params::HistoryMarks(p) => arm!(answer(laekr::streams::views::marks(f, c, p).await)),
        Params::HistoryForgetText(p) => {
            arm!(answer(laekr::streams::forget::forget_text(f, c, p).await))
        }
        Params::HistoryHunks(p) => arm!(answer(laekr::streams::views::hunks(f, c, p).await)),
        Params::GitBlame(p) => arm!(answer(laekr::streams::views::git_blame(f, c, p).await)),
        Params::GitBlameLine(p) => {
            arm!(answer(laekr::streams::views::git_blame_line(f, c, p).await))
        }
        Params::HistoryEolFit(p) => arm!(answer(laekr::streams::views::eol_fit(f, c, p).await)),
        Params::HistoryLinePositions(p) => {
            arm!(answer(laekr::streams::views::line_positions(f, c, p).await))
        }
        Params::GitStageHunk(p) => arm!(answer(laekr::streams::views::stage_hunk(f, c, p).await)),
        Params::HistoryHunksHead(p) => {
            arm!(answer(laekr::streams::views::hunks_head(f, c, p).await))
        }
        Params::HistoryTake(p) => arm!(answer(laekr::undo::branches::take(f, c, p).await)),
        Params::HistoryRedo(p) => arm!(answer(laekr::undo::branches::redo(f, c, p).await)),
        Params::HistoryOpHunks(p) => arm!(answer(laekr::streams::views::op_hunks(f, c, p).await)),
        Params::HistoryProvenance(p) => {
            arm!(answer(laekr::streams::views::provenance(f, c, p).await))
        }
        Params::HistoryRevertHunk(p) => {
            arm!(answer(laekr::streams::views::revert_hunk(f, c, p).await))
        }
        Params::PluginsList(p) => arm!(answer(crate::plugins::list(f, c, p).await)),
        Params::PluginsApprove(p) => arm!(answer(crate::plugins::approve(f, c, p).await)),
        Params::PluginsDisable(p) => arm!(answer(crate::plugins::disable(f, c, p).await)),
        Params::RunnersKeys(p) => arm!(answer(runners::methods::keys(f, c, p).await)),
        Params::RunnersKeysHeld(p) => arm!(answer(runners::methods::keys_held(f, c, p).await)),
        Params::WorkConclusions(p) => arm!(answer(work::conclusions::get(f, c, p).await)),
        Params::ReviewEffects(p) => arm!(answer(work::task_effects::effects(f, c, p).await)),
        Params::AgentsPresenceSubscribe(p) => {
            arm!(answer(work::presence::subscribe(f, c, p).await))
        }
        Params::AgentsPresenceGet(p) => arm!(answer(work::presence::get(f, c, p).await)),
        Params::AgentsBufferWatch(p) => arm!(answer(crate::editor::watch(f, c, p).await)),
        Params::AgentsBufferUnwatch(p) => answer(crate::editor::unwatch(f, c, p)),
        Params::WorkTargetSet(p) => arm!(answer(work::target::target_set(f, c, p).await)),
        Params::WorkFiles(p) => arm!(answer(work::edits::files(f, c, p).await)),
        Params::WorkHunks(p) => arm!(answer(work::edits::hunks(f, c, p).await)),
        Params::WorkFileAt(p) => arm!(answer(work::edits::file_at(f, c, p).await)),
        Params::StreamsOpen(p) => arm!(answer(laekr::streams::methods::open(f, c, p).await)),
        Params::StreamsFork(p) => arm!(answer(laekr::streams::methods::fork(f, c, p).await)),
        Params::StreamsMerge(p) => arm!(answer(laekr::streams::methods::merge(f, c, p).await)),
        Params::StreamsList(p) => arm!(answer(laekr::streams::methods::list(f, c, p).await)),
        Params::StreamsStatus(p) => arm!(answer(laekr::streams::methods::status(f, c, p).await)),
        Params::StreamsEvents(p) => arm!(answer(laekr::streams::methods::events(f, c, p).await)),
        Params::StreamsText(p) => arm!(answer(laekr::streams::methods::text(f, c, p).await)),
        Params::StreamsUndo(p) => arm!(answer(laekr::streams::methods::undo(f, c, p).await)),
        Params::StreamsResolve(p) => {
            arm!(answer(laekr::streams::methods::resolve(f, c, p).await))
        }
        Params::StreamsJournal(p) => {
            arm!(answer(laekr::streams::methods::journal(f, c, p).await))
        }
        Params::StreamsSettingsSet(p) => {
            arm!(answer(laekr::streams::methods::setting_set(f, c, p).await))
        }
        Params::StreamsSettings(p) => {
            arm!(answer(laekr::streams::methods::settings(f, c, p).await))
        }
        Params::StreamsEdit(p) => arm!(answer(laekr::streams::methods::edit(f, c, p).await)),
        // the workbench (`change/*`, `tx/*`): the user's door to a session's overlay
        Params::ChangeEdit(p) => arm!(answer(
            crate::workbench::tree::user_call(f, "change", "edit", p).await
        )),
        Params::ChangeReplace(p) => arm!(answer(
            crate::workbench::tree::user_call(f, "change", "replace", p).await
        )),
        Params::ChangeRename(p) => arm!(answer(
            crate::workbench::tree::user_call(f, "change", "rename", p).await
        )),
        Params::ChangeImports(p) => arm!(answer(
            crate::workbench::tree::user_call(f, "change", "imports", p).await
        )),
        Params::ChangeSignature(p) => arm!(answer(
            crate::workbench::tree::user_call(f, "change", "signature", p).await
        )),
        Params::ChangeMove(p) => arm!(answer(
            crate::workbench::tree::user_call(f, "change", "move", p).await
        )),
        Params::ChangePatch(p) => arm!(answer(
            crate::workbench::tree::user_call(f, "change", "patch", p).await
        )),
        Params::TxCheck(p) => arm!(answer(
            crate::workbench::tree::user_call(f, "tx", "check", p).await
        )),
        Params::TxCommit(p) => arm!(answer(
            crate::workbench::tree::user_call(f, "tx", "commit", p).await
        )),
        Params::TxDiscard(p) => arm!(answer(
            crate::workbench::tree::user_call(f, "tx", "discard", p).await
        )),
        Params::TxRebase(p) => arm!(answer(
            crate::workbench::tree::user_call(f, "tx", "rebase", p).await
        )),
        Params::TxHolds(p) => arm!(answer(laekr::overlay::serve::holds(f, p).await)),
        Params::AgentsCanAnswer(p) => {
            arm!(answer(crate::workbench::tree::can_answer(f, p).await))
        }
        Params::TxStatus(p) => arm!(answer(
            crate::workbench::tree::user_call(f, "tx", "status", p).await
        )),
        other => return Err(Box::new(other)),
    })
}

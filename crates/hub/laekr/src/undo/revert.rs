//! Revert to here (`docs/develop/hub.md`, "Revert to here"): `history/revert/preview` and `history/revert/apply`, the
//! shell over [`super::revert_core`].  The core says what to do next; this does it.
//!
//! The files go back to the step's checkpoint (`timeline::snapshot`), one path at a time, and a revert never loses the
//! user's work: a path someone changed after the agent's last step (its newest checkpoint) is the user's.  Where the
//! user's edit and the agent's do not meet, the revert merges them (`git merge-file`: base the agent's last version,
//! ours the user's, theirs the step's) and keeps the user's edit; where they meet, the path is an overlap the user
//! answers (keep mine, the default; take the reverted file; or an edited text).  A text file the streams hold as it is now
//! takes the streams' own keep mine instead (`streams::revert`: its takes tell the agent's events from the user's
//! typing, also typing done between two agent steps, which a later checkpoint holds).  `roll-back-mine` writes every
//! path back.  What the files held before is kept under `refs/drgnx/undone/<row id>` in the shadow repository either
//! way.  The revert is one row of the streams' store: the card is planned, the user's choices are kept when it runs, and
//! the revert's own writes are takes with the cause `revert:<row id>`, so the streams go on holding the files as they
//! are.

use super::Left;
pub use super::revert_core::RevertStep;
use super::revert_core::{Pending, RevertCore, RevertEffect, RevertEvent};
use crate::host::Host;
use crate::snapshot;
use einherjar::HoldSource;
use einherjar::rewind::{self, Target};
use einherjar::session::{self, internal, invalid};
use runstav::methods::history::{self as w, RestoreLevel, RevertChoice, RevertMode};
use runstav::page::{Multi, Page};
use runstav::registry::Class;
use runstav::wire::Error;
use serde::{Deserialize, Serialize};
use serde_json::json;
use spor::RevertEvent as RevertEventRow;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use stofn::caller::Caller;

/// A preview made against an older state of the files or the session.
pub(crate) const STALE: &str = "stale";
/// Another session's work rests on what the revert would undo.
pub(crate) const BLOCKED: &str = "blocked";
/// The step cannot be reverted: no checkpoint (older than the history), no tree, or the caller may not.
pub(crate) const NOT_REVERTIBLE: &str = "not-revertible";
/// What a finished worker's card says of its conversation.
pub const FINISHED: &str = "conversation not restored: the agent has finished";

/// A file the revert merges with the user's later edit: the merged text and the file's mode.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Merge {
    pub path: PathBuf,
    pub text: String,
    pub mode: u32,
}

/// What a revert does, worked out by the preview and kept (in memory, then in the pending record) until it is done.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub sid: String,
    pub seq: i64,
    pub cwd: PathBuf,
    /// The checkpoints' folder (`<state>/hub/checkpoints`).
    pub root: PathBuf,
    /// The session has a row: its conversation can be restored.
    pub live: bool,
    /// The manager the session is a worker of: told once the revert is done.
    #[serde(default)]
    pub manager: Option<String>,
    pub level: RestoreLevel,
    pub needs_message: bool,
    pub blocked: bool,
    /// The step's checkpoint, and the tree the files were when previewed.
    pub checkpoint: String,
    pub now: String,
    /// The session's newest step when previewed, the step's head and when it began.
    pub last_seq: i64,
    /// The step whose checkpoint the revert goes back to: the session's takes after it are its scope in the streams.
    #[serde(default)]
    pub anchor: i64,
    pub head: Option<String>,
    pub start: f64,
    /// Paths only the agent changed after the step: written back from the checkpoint.
    pub restore: Vec<PathBuf>,
    /// Paths the user edited too, where the edits do not meet.
    pub merges: Vec<Merge>,
    /// Paths the user edited where the edits meet, with the file's mode now.
    pub overlaps: Vec<(PathBuf, u32)>,
    pub skipped: Vec<(PathBuf, String)>,
}

/// A pending revert's record: the plan and the user's answers, and the conversation before the rewind.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Saved {
    /// The revert's row in the streams' store (the card's id).
    #[serde(default)]
    pub id: i64,
    pub plan: Plan,
    pub mode: RevertMode,
    pub choices: Vec<RevertChoice>,
    pub message: Option<String>,
    pub acp_before: Option<String>,
}

/// The worktrees a revert runs in (one at a time each).  The previews and the runners' patches kept meanwhile are the
/// revert's row in the streams' store (`streams::revert`), not here.
#[derive(Default)]
pub struct Reverts {
    running: Mutex<HashSet<PathBuf>>,
    /// The test hook: the next revert parks after a step.
    #[cfg(any(test, feature = "revert-park"))]
    pub park: Mutex<Option<Park>>,
}

/// Where the next revert parks (test-only): after step AFTER it says so on REACHED and waits for GO, true to go on,
/// false (or the sender dropped) to end there as a hub that dies does.
#[cfg(any(test, feature = "revert-park"))]
pub struct Park {
    pub after: RevertStep,
    pub reached: tokio::sync::oneshot::Sender<()>,
    pub go: tokio::sync::oneshot::Receiver<bool>,
}

/// Whether a revert goes on after step AT (test-only): the parked hook's answer, or true.
#[cfg(any(test, feature = "revert-park"))]
async fn goes_on(f: &dyn Host, at: RevertStep) -> bool {
    let park = {
        let mut g = lock(&f.reverts().park);
        match g.as_ref() {
            Some(p) if p.after == at => g.take(),
            _ => None,
        }
    };
    let Some(p) = park else { return true };
    annall::done(p.reached.send(()), "reached send");
    p.go.await.unwrap_or(false)
}

/// What a planned row holds: the plan, and the card the user saw (its lists whole).  The row is the one owner of both; a
/// page of the card is read from here, and the card is never worked out again.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Kept {
    plan: Plan,
    card: w::RevertCard,
}

/// Why a card ends: a newer preview of its session replaced it.
const REPLACED: &str = "replaced by a newer preview of the session";
/// Why a card ends: its session ended.
pub const SESSION_ENDED: &str = "the session ended";

/// PLAN and CARD kept as a revert row in the streams' store, a card under a new id (the row's).  The session's older
/// cards that no revert used end first: a session has one card at a time.
async fn keep(f: &dyn Host, plan: &Plan, card: &w::RevertCard) -> Result<i64, Error> {
    let svc =
        crate::streams::service_of(f).ok_or_else(|| internal("the streams are not started"))?;
    let branch = svc
        .repo_branch_at(&plan.cwd)
        .await
        .ok_or_else(|| internal(format!("{} follows no branch", plan.cwd.display())))?;
    let kept = Kept {
        plan: plan.clone(),
        card: card.clone(),
    };
    let json = serde_json::to_string(&kept).map_err(|e| internal(e.to_string()))?;
    crate::streams::revert::end_cards(&svc, &plan.sid, REPLACED).await;
    crate::streams::revert::plan(&svc, &branch, &plan.sid, plan.seq, &json)
        .await
        .map_err(|e| internal(e.to_string()))
}

/// The row of card ID while it has not been applied (a card is applied once: the row leaves `Planned` at its first step).
async fn kept(f: &dyn Host, id: i64) -> Option<Kept> {
    let svc = crate::streams::service_of(f)?;
    let json = crate::streams::revert::planned(&svc, id).await?;
    serde_json::from_str(&json)
        .map_err(|e| tracing::warn!(id, "a stored card cannot be read: {e}"))
        .ok()
}

/// The plan of card ID while it has not been applied.
pub async fn take(f: &dyn Host, id: i64) -> Option<Plan> {
    kept(f, id).await.map(|k| k.plan)
}

/// The session SID ended: its cards that no revert used end with it (the card's `preview_id` is stale from then on).
/// The thread that ends them: the host's hook lets it go, a test joins it.
pub fn session_ended(f: &dyn Host, sid: &str) -> Option<std::thread::JoinHandle<()>> {
    let svc = crate::streams::service_of(f)?;
    let sid = sid.to_owned();
    saman::spawn_thread("revert-cards", move |b| {
        crate::streams::revert::end_cards_sync(b, &svc, &sid, SESSION_ENDED);
    })
    .map_err(|e| tracing::warn!("the cards of an ended session are not ended: {e}"))
    .ok()
}

/// A page of the lists of card `CARD`, read from the card the row holds (nothing is worked out again).
fn page_of_card(
    mut card: w::RevertCard,
    p: &w::RevertPreviewParams,
) -> Result<w::RevertCard, Error> {
    let scope = format!("history/revert/preview|{}", card.preview_id);
    let page = Page::resolve(
        p.limit,
        p.cursor.as_ref(),
        w::PREVIEW_DEFAULT_LIMIT,
        w::PREVIEW_MAX_LIMIT,
        &scope,
    )?;
    let mut pager = Multi::new(&page, 5)?;
    card.files = pager.take_indexed("files", std::mem::take(&mut card.files))?;
    card.overlaps = pager.take_indexed("overlaps", std::mem::take(&mut card.overlaps))?;
    card.non_overlapping_files = pager.take_indexed(
        "non_overlapping_files",
        std::mem::take(&mut card.non_overlapping_files),
    )?;
    card.blocked = pager.take_indexed("blocked", std::mem::take(&mut card.blocked))?;
    card.skipped = pager.take_indexed("skipped", std::mem::take(&mut card.skipped))?;
    let info = pager.finish(&scope);
    card.next = info.next;
    card.remaining = info.remaining;
    Ok(card)
}

/// A runner returned job JOB's patch for session SID: true when a revert of the session runs, and then the patch is
/// kept on the revert's row and listed in its `kept_patches`, never applied.  The returned-patch path (the job layer's
/// `take_back`) asks this before it applies anything (a patch after the revert is refused anyway: its files are not
/// what the runner changed).
pub fn patch_returned(b: &saman::Blocking, f: &dyn Host, sid: &str, job: &str) -> bool {
    crate::streams::service_of(f)
        .is_some_and(|svc| crate::streams::revert::hold_patch(b, &svc, sid, job))
}

/// The worktree a revert holds, given back when it ends.
pub(crate) struct Held<'a>(&'a Reverts, PathBuf);

impl Drop for Held<'_> {
    fn drop(&mut self) {
        lock(&self.0.running).remove(&self.1);
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    saman::lock(m)
}

impl Reverts {
    /// CWD held for one revert, redo or take at a time; none while another holds it.
    pub(crate) fn hold(&self, cwd: &Path) -> Option<Held<'_>> {
        lock(&self.running)
            .insert(cwd.to_path_buf())
            .then(|| Held(self, cwd.to_path_buf()))
    }
}

pub(crate) fn refused(reason: &str, why: impl std::fmt::Display) -> Error {
    invalid("preview_id", format!("{reason}: {why}"))
}

/// Only the user reverts or forks an agent's work (the registry refuses other connections; this keeps an agent's own
/// call out too).
pub(crate) fn user_only(c: &Caller) -> Result<(), Error> {
    if c.class == Class::Agent {
        return Err(refused(NOT_REVERTIBLE, "an agent cannot revert"));
    }
    Ok(())
}

/// The step P names: SESSION's SEQ, or the step DECISION was recorded in.
async fn target_of(f: &dyn Host, p: &w::RevertPreviewParams) -> Result<Target, Error> {
    match (&p.session, p.seq, p.decision) {
        (Some(s), Some(seq), None) => Ok(Target {
            sid: s.trim_start_matches("session:").to_owned(),
            seq,
        }),
        (None, None, Some(n)) => {
            let id = format!("decision:{n}");
            let found = f
                .writer()
                .db
                .read(move |c| {
                    let Some(e) = urdr::graph::entity::by_id(c, &id)? else {
                        return Ok(None);
                    };
                    let Some(step) = e.data["step"].as_i64() else {
                        return Ok(None);
                    };
                    Ok(
                        c.query_row("select session, seq from step where id = ?1", [step], |r| {
                            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                        })
                        .ok(),
                    )
                })
                .await
                .map_err(|e| internal(format!("the decision's step: {e}")))?;
            let (s, seq) =
                found.ok_or_else(|| invalid("decision", format!("decision {n} names no step")))?;
            Ok(Target {
                sid: s.trim_start_matches("session:").to_owned(),
                seq,
            })
        }
        _ => Err(invalid(
            "session",
            "name a session and a step, or a decision",
        )),
    }
}

/// The plan for reverting to T, from the session's steps and checkpoints and the files now.
async fn plan_for(f: &dyn Host, t: &Target) -> Result<(Plan, Vec<w::RevertOverlap>), Error> {
    let (profile, cwd, _) = rewind::source_of(f.agent_hub(), f, &t.sid).await?;
    let recovered = recover_writes(&cwd).await;
    let row = session::read_rows(f.agent_hub(), Some(&t.sid))
        .await
        .into_iter()
        .next();
    let (live, manager) = (row.is_some(), row.and_then(|r| r.8));
    let key = format!("session:{}", t.sid);
    let steps = f
        .writer()
        .db
        .read(move |c| norn::read::steps::for_session(c, &key, 0))
        .await
        .map_err(|e| internal(format!("the session's steps: {e}")))?;
    let step = steps
        .iter()
        .find(|s| s.seq == t.seq)
        .ok_or_else(|| invalid("seq", format!("session {} has no step {}", t.sid, t.seq)))?
        .clone();
    let last_seq = steps.last().map_or(t.seq, |s| s.seq);
    let newest = steps.iter().rev().find_map(|s| s.snapshot.clone());
    // the step whose checkpoint the revert goes back to: the session's records after its end are what keep mine undoes
    let anchor = steps
        .iter()
        .rev()
        .find(|s| s.seq <= t.seq && s.snapshot.is_some())
        .unwrap_or(&step);
    // the typing that waits in an editor's journal is taken first: keep mine counts it
    let anchor_seq = anchor.seq;
    let history = match crate::streams::service_of(f) {
        Some(svc) => {
            if let Err(e) = svc.intake_once().await {
                tracing::warn!(sid = t.sid, "the typing before a revert is not taken: {e}");
            }
            Some(FromStreams {
                svc,
                after_step: anchor_seq,
            })
        }
        None => None,
    };
    let root = checkpoints(f)?;
    let caps = f
        .agent_hub()
        .find_process(&t.sid)
        .ok()
        .and_then(|s| s.capabilities().cloned());
    let provider = session::find_profile(f, &profile).and_then(|p| p.provider());
    let level = rewind::planned_level(provider, caps.as_ref());
    // the cut the rewind will make: a summary it tells (a subagent's step, a step inside a turn) needs a message
    let summary = rewind::planned_point(f, t, level)
        .await
        .map_or(level == RestoreLevel::Summary, |p| {
            rewind::tells_a_summary(&p)
        });
    let (sid, seq) = (t.sid.clone(), t.seq);
    let (mut plan, cards) = crate::clock::blocking(move |b| {
        classify(
            b,
            root,
            cwd,
            sid,
            seq,
            (live, summary),
            level,
            step,
            last_seq,
            (newest, history, recovered),
        )
    })
    .await
    .map_err(|e| internal(e.to_string()))??;
    plan.manager = manager;
    plan.anchor = anchor_seq;
    Ok((plan, cards))
}

/// The checkpoints of the hub's state folder, where the trees of an undo are written.
pub(crate) fn checkpoints(f: &dyn Host) -> Result<snapshot::Checkpoints, Error> {
    f.dirs()
        .get()
        .map(|d| d.checkpoints.clone())
        .ok_or_else(|| internal("the hub has no state folder"))
}

/// The streams a revert reads its keep-mine text from: the service, and the step whose checkpoint the revert goes back to
/// (the session's takes after it are its scope).
struct FromStreams {
    svc: std::sync::Arc<crate::streams::Service>,
    after_step: i64,
}

/// Whether the user is asked about a file before a revert writes it: the streams fail (`None`), or they have it and
/// cannot say that its change is the agent's alone, or their text is neither the disk's nor the one of the agent's last
/// step (typing that is in no file beside a change on disk, or a change that they have not seen). A change on disk after
/// the agent's last step, with the streams still at that step, is the user's: the merge below keeps it. Line ends are not
/// a difference: the streams hold LF.
fn asks(
    entry: Option<Option<&crate::streams::revert::Kept>>,
    disk: Option<&str>,
    last: Option<&str>,
) -> bool {
    let differs = |t: Option<&str>, now: &str| t.unwrap_or_default().replace("\r\n", "\n") != now;
    match entry {
        None => true,
        Some(None) => false,
        Some(Some(k)) => k.unsure || (differs(disk, &k.now) && differs(last, &k.now)),
    }
}

/// The plan's paths: every path the checkpoint and the files now differ in, each the agent's alone (restored), the
/// user's too and mergeable (merged), or the user's where the edits meet (an overlap).  A text file whose history
/// holds the text now takes the history's keep mine: its records name the agent's operations, so the user's edit made
/// between two agent steps (in a checkpoint the agent made later) is kept too.  SUMMARY: the rewind tells the
/// conversation a summary, so a live session's revert needs the user's message.
#[allow(clippy::too_many_arguments)]
fn classify(
    b2: &saman::Blocking,
    root: snapshot::Checkpoints,
    cwd: PathBuf,
    sid: String,
    seq: i64,
    (live, summary): (bool, bool),
    level: RestoreLevel,
    step: norn::read::steps::Step,
    last_seq: i64,
    (newest, history, recovered): (Option<String>, Option<FromStreams>, Vec<(PathBuf, String)>),
) -> Result<(Plan, Vec<w::RevertOverlap>), Error> {
    let checkpoint = step
        .snapshot
        .clone()
        .or_else(|| snapshot::tree_at(b2, &root, &cwd, &sid, seq))
        .ok_or_else(|| {
            refused(
                NOT_REVERTIBLE,
                format!("step {seq} is older than the history: it has no checkpoint"),
            )
        })?;
    let agent_last = newest.or_else(|| snapshot::tree_at(b2, &root, &cwd, &sid, i64::MAX));
    let now = snapshot::tree_now(b2, &root, &cwd, &cwd, &[])
        .map_err(|e| refused(NOT_REVERTIBLE, format!("the tree cannot be read: {e}")))?;
    let changes = snapshot::changed(b2, &root, &cwd, &now, &checkpoint).map_err(internal)?;
    let users: BTreeSet<PathBuf> = match &agent_last {
        Some(al) => snapshot::changed(b2, &root, &cwd, al, &now)
            .map_err(internal)?
            .into_iter()
            .map(|c| c.path)
            .collect(),
        None => BTreeSet::new(),
    };
    let text = |tree: Option<&str>, p: &str| {
        tree.and_then(|t| snapshot::blob(b2, &root, &cwd, t, p).ok())
            .and_then(|b| String::from_utf8(b).ok())
    };
    let regular = |m: u32| m == 0o100644 || m == 0o100755;
    let mut plan = Plan {
        sid,
        seq,
        cwd: cwd.clone(),
        root: root.to_path_buf(),
        live,
        manager: None,
        level,
        needs_message: live && summary,
        blocked: false,
        checkpoint: checkpoint.clone(),
        now: now.clone(),
        last_seq,
        anchor: seq,
        head: step.head.clone(),
        start: step.start,
        restore: Vec::new(),
        merges: Vec::new(),
        overlaps: Vec::new(),
        // what a write that a crash cut short set aside is told on the card
        skipped: recovered,
    };
    let mut cards = Vec::new();
    // a stream's paths are from the top of the checkout, a checkpoint's from the session's folder
    let top = bru::Top::of(b2, &cwd);
    let prefix = top.prefix_of(&cwd);
    let kept = history
        .as_ref()
        .map(|h| crate::streams::revert::kept(b2, &h.svc, &plan.sid, h.after_step))
        .transpose()
        .map(Option::unwrap_or_default);
    if let Err(e) = &kept {
        tracing::warn!(
            sid = plan.sid,
            "the streams cannot say whose the changes are: {e}"
        );
    }
    for c in changes {
        let p = c.path.to_string_lossy().into_owned();
        if c.no_copy || !super::tree::restorable(&c.path, &[]) {
            plan.skipped.push((c.path, "protected".into()));
            continue;
        }
        if c.from_mode == 0o160000 || c.to_mode == 0o160000 {
            plan.skipped.push((c.path, "gitlink".into()));
            continue;
        }
        // the streams hold this file as it is now (LF text, no outside change they have not seen): their keep mine.  Not
        // a file they took whole from the agent's claim (they never saw the text before it: keep mine would empty a file
        // the checkpoint holds): its checkpoint is the base
        let theirs = text(Some(&checkpoint), &p);
        let based = |k: &crate::streams::revert::Kept| {
            !(k.after.is_empty() && theirs.as_deref().is_some_and(|t| !t.is_empty()))
        };
        // where the streams cannot say that the change is the agent's alone, the user decides
        let entry = kept.as_ref().ok().map(|k| k.get(&prefix.join(&c.path)));
        let last = text(agent_last.as_deref(), &p);
        if asks(entry, text(Some(&now), &p).as_deref(), last.as_deref()) {
            cards.push(w::RevertOverlap {
                path: p.clone(),
                users: text(Some(&now), &p),
                reverted: theirs,
            });
            plan.overlaps.push((c.path, c.from_mode & 0o777));
            continue;
        }
        if regular(c.from_mode)
            && regular(c.to_mode)
            && let Some(Some(k)) = entry
            && based(k)
            && text(Some(&now), &p).as_deref() == Some(k.now.as_str())
        {
            if k.overlap {
                cards.push(w::RevertOverlap {
                    path: p,
                    users: Some(k.now.clone()),
                    reverted: theirs,
                });
                plan.overlaps.push((c.path, c.from_mode & 0o777));
            } else if theirs.as_deref() == Some(k.after.as_str()) {
                plan.restore.push(c.path);
            } else {
                plan.merges.push(Merge {
                    path: c.path,
                    text: k.after.clone(),
                    mode: c.from_mode & 0o777,
                });
            }
            continue;
        }
        if !users.contains(&c.path) {
            plan.restore.push(c.path);
            continue;
        }
        // changed after the agent's last step: the user's
        let ours = text(Some(&now), &p);
        if regular(c.from_mode)
            && regular(c.to_mode)
            && let (Some(base), Some(o), Some(t)) =
                (text(agent_last.as_deref(), &p), &ours, &theirs)
            && let Some(merged) = spor::coarse::merge_clean(&base, o, t)
        {
            plan.merges.push(Merge {
                path: c.path,
                text: merged,
                mode: c.from_mode & 0o777,
            });
            continue;
        }
        cards.push(w::RevertOverlap {
            path: p,
            users: ours,
            reverted: theirs,
        });
        plan.overlaps.push((c.path, c.from_mode & 0o777));
    }
    Ok((plan, cards))
}

/// The other sessions' commits that rest on SID's decisions after its step and are merged already.
async fn blocked_of(f: &dyn Host, t: &Target) -> Result<Vec<w::Blocked>, Error> {
    let (sid, seq) = (t.sid.clone(), t.seq);
    let after = f
        .writer()
        .db
        .read(move |c| starf::work::conclusions::after(c, &sid, seq))
        .await
        .map_err(|e| internal(format!("the conclusions after the step: {e}")))?;
    let mut out = Vec::new();
    for c in after {
        if let starf::work::conclusions::Concluded::Decision(n) = c {
            let deps = stjorn::runner::effects::dependents(f, n).await?;
            out.extend(starf::timeline::effects::blocked(f, &deps, &t.sid).await?);
        }
    }
    Ok(out)
}

/// `history/revert/preview`: the card.  Changes nothing but the previews kept.
pub async fn preview(
    f: &dyn Host,
    c: &Caller,
    p: w::RevertPreviewParams,
) -> Result<w::RevertCard, Error> {
    user_only(c)?;
    if let Some(id) = p.preview_id {
        if p.session.is_some() || p.seq.is_some() || p.decision.is_some() {
            return Err(invalid(
                "preview_id",
                "a card made before takes no session, seq or decision",
            ));
        }
        let k = kept(f, id)
            .await
            .ok_or_else(|| refused(STALE, format!("no preview {id}: preview the revert again")))?;
        return page_of_card(
            w::RevertCard {
                preview_id: id,
                ..k.card
            },
            &p,
        );
    }
    if p.cursor.is_some() {
        return Err(invalid(
            "cursor",
            "a cursor goes with the preview_id of its card",
        ));
    }
    let t = target_of(f, &p).await?;
    let (mut plan, overlaps) = plan_for(f, &t).await?;
    let effects = starf::timeline::effects::of(f, &t).await?;
    let blocked = blocked_of(f, &t).await?;
    plan.blocked = !blocked.is_empty();
    let conversation = if plan.live {
        w::ConversationRestore::Restored
    } else {
        w::ConversationRestore::NotRestored {
            label: FINISHED.into(),
        }
    };
    let card = w::RevertCard {
        preview_id: 0,
        session: t.sid.clone(),
        seq: t.seq,
        files: plan
            .restore
            .iter()
            .chain(plan.merges.iter().map(|m| &m.path))
            .chain(plan.overlaps.iter().map(|(p, _)| p))
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
        overlaps,
        non_overlapping_files: plan
            .merges
            .iter()
            .map(|m| m.path.to_string_lossy().into_owned())
            .collect(),
        effects,
        level: plan.level,
        needs_message: plan.needs_message,
        fork: !plan.live || !blocked.is_empty(),
        blocked,
        skipped: skipped_of(&plan.skipped),
        conversation,
        next: None,
        remaining: None,
    };
    let id = keep(f, &plan, &card).await?;
    page_of_card(
        w::RevertCard {
            preview_id: id,
            ..card
        },
        &p,
    )
}

fn skipped_of(v: &[(PathBuf, String)]) -> Vec<w::RevertSkipped> {
    v.iter()
        .map(|(p, r)| w::RevertSkipped {
            path: p.to_string_lossy().into_owned(),
            reason: r.clone(),
        })
        .collect()
}

/// `history/revert/apply`.
pub async fn apply(f: &dyn Host, c: &Caller, p: w::RevertApplyParams) -> Result<w::Applied, Error> {
    user_only(c)?;
    let reverts = f.reverts();
    let plan = take(f, p.preview_id).await.ok_or_else(|| {
        refused(
            STALE,
            format!("no preview {}: preview the revert again", p.preview_id),
        )
    })?;
    if plan.blocked {
        return Err(refused(
            BLOCKED,
            "another session's merged work rests on it: fork from the step instead",
        ));
    }
    if plan.needs_message && p.message.is_none() {
        return Err(invalid(
            "message",
            format!(
                "{}: the conversation is restored by a summary, which goes with a message of yours",
                rewind::NEEDS_MESSAGE
            ),
        ));
    }
    let Some(_held) = reverts.hold(&plan.cwd) else {
        return Err(refused("busy", "a revert of this tree runs"));
    };
    let acp_before = session::read_rows(f.agent_hub(), Some(&plan.sid))
        .await
        .into_iter()
        .next()
        .map(|r| r.7);
    let saved = Saved {
        id: p.preview_id,
        plan,
        mode: p.mode.unwrap_or(RevertMode::KeepMine),
        choices: p.choices,
        message: p.message,
        acp_before,
    };
    run(f, saved, false).await
}

/// The paths S writes or removes, in a fixed order (the commit's, the broadcast's, the pending record's).
fn targets(s: &Saved) -> Vec<PathBuf> {
    let p = &s.plan;
    let mut v: Vec<PathBuf> = p.restore.clone();
    v.extend(p.merges.iter().map(|m| m.path.clone()));
    for (i, (path, _)) in p.overlaps.iter().enumerate() {
        let take = s.mode == RevertMode::RollBackMine
            || matches!(
                s.choices.get(i),
                Some(RevertChoice::TakeReverted | RevertChoice::Edited { .. })
            );
        if take {
            v.push(path.clone());
        }
    }
    v
}

/// The paths a write wrote, those it left with the reason, and those it wrote that have a text set aside to tell of.
type Wrote = (Vec<PathBuf>, Vec<(PathBuf, String)>, Vec<(PathBuf, String)>);

/// The files written by S's mode and choices, by content (a second run writes the same): the written paths and the
/// skipped ones. Each file goes through the safe write, over the text it had at the preview: a file that got another
/// text since (also while the hub was stopped) is left as it is and listed.
fn write_files(
    b: &saman::Blocking,
    trees: &snapshot::Checkpoints,
    s: &Saved,
) -> villa::Result<Wrote> {
    use std::os::fd::AsFd;
    const KEPT: &str = "changed after the preview; kept";
    let p = &s.plan;
    let mut skipped = p.skipped.clone();
    let mut written = Vec::new();
    // the files that are written, and whose write set a text aside
    let mut aside = Vec::new();
    if s.mode != RevertMode::RollBackMine {
        for (i, (path, _)) in p.overlaps.iter().enumerate() {
            if matches!(s.choices.get(i), Some(RevertChoice::KeepUsers) | None) {
                skipped.push((path.clone(), "edited-later".into()));
            }
        }
    }
    // what each file holds is read before the tree of now: a file that changes after that tree is refused by its write
    let targets = targets(s);
    let held: Vec<villa::Result<Option<Vec<u8>>>> = targets
        .iter()
        .map(|rel| held_at(b, &p.cwd.join(rel)))
        .collect();
    let current = snapshot::tree_now(b, trees, &p.cwd, &p.cwd, &[])?;
    let moved: HashSet<PathBuf> = snapshot::changed(b, &p.root, &p.cwd, &p.now, &current)?
        .into_iter()
        .map(|c| c.path)
        .collect();
    let entries: HashMap<PathBuf, snapshot::TreeChange> =
        snapshot::changed(b, &p.root, &p.cwd, &current, &p.checkpoint)?
            .into_iter()
            .map(|c| (c.path.clone(), c))
            .collect();
    let dir = eitri::fs::open(b, &p.cwd)
        .map_err(|e| villa::Error::io(format!("{}: {e}", p.cwd.display())))?;
    let mut links = Vec::new();
    for (rel, held) in targets.into_iter().zip(held) {
        let (new, mode) = match goes(s, &rel) {
            Goes::Stays => continue,
            Goes::Text(text) => (Some(text.into_bytes()), Some(text_mode(p, &rel))),
            Goes::Checkpoint => {
                let Some(c) = entries.get(&rel) else {
                    continue;
                };
                if c.no_copy || !crate::undo::tree::restorable(&rel, &[]) {
                    skipped.push((rel, "protected".into()));
                    continue;
                }
                // a link is no text: the restore of the snapshots writes it, when it did not change since the preview
                if c.from_mode == 0o120000 || c.to_mode == 0o120000 {
                    if moved.contains(&rel) {
                        skipped.push((rel, KEPT.into()));
                    } else {
                        links.push(rel);
                    }
                    continue;
                }
                match c.to_mode {
                    0 => (None, None),
                    0o100644 | 0o100755 => {
                        let name = rel.to_string_lossy();
                        let blob = snapshot::blob(b, &p.root, &p.cwd, &p.checkpoint, &name)?;
                        (Some(blob), Some(c.to_mode & 0o777))
                    }
                    0o160000 => {
                        skipped.push((rel, "gitlink".into()));
                        continue;
                    }
                    m => {
                        skipped.push((rel, format!("mode {m:o}")));
                        continue;
                    }
                }
            }
        };
        let held = match held {
            Ok(held) => held,
            Err(e) => {
                skipped.push((rel, e.to_string()));
                continue;
            }
        };
        if moved.contains(&rel) {
            // a run that a crash cut short wrote it already, or another program did
            if held == new {
                written.push(rel);
            } else {
                tracing::warn!(file = %p.cwd.join(&rel).display(), "a revert leaves a file: {KEPT}");
                skipped.push((rel, KEPT.into()));
            }
            continue;
        }
        if held.is_none() && new.is_none() {
            continue;
        }
        // no link in the path leads the write out of the tree
        if let Err(e) = snapshot::make_parents(b, dir.as_fd(), &rel) {
            skipped.push((rel, e.to_string()));
            continue;
        }
        let abs = p.cwd.join(&rel);
        let op = format!("revert-{}", s.id);
        let request = eitri::safe::Request {
            path: &abs,
            expected: held.as_deref().map(eitri::safe::id),
            new: new.as_deref(),
            mode,
            op: &op,
            root: Some(&p.cwd),
        };
        match eitri::safe::write(b, &request) {
            Ok(done) => {
                if let Some(note) = eitri::safe::kept_note(&done.into_parts().1) {
                    aside.push((rel.clone(), format!("written, and {note}")));
                }
                written.push(rel);
            }
            // a run that a crash cut short wrote it, or another program did
            Err(e)
                if new.as_deref().map_or_else(
                    || e.why == eitri::safe::Why::Gone && e.kept.is_empty(),
                    |n| e.is_saved_already(eitri::safe::id(n)),
                ) =>
            {
                written.push(rel);
            }
            // the new text is in the file and a later step failed: the file is reverted, and the words are told
            Err(e) if e.written => {
                aside.push((rel.clone(), e.to_string()));
                written.push(rel);
            }
            Err(e) => {
                tracing::warn!("a revert leaves a file: {e}");
                let why = match e.why {
                    eitri::safe::Why::ChangedBefore
                    | eitri::safe::Why::ChangedAtTheWrite
                    | eitri::safe::Why::Gone
                        if e.kept.is_empty() =>
                    {
                        KEPT.to_owned()
                    }
                    _ => e.to_string(),
                };
                skipped.push((rel, why));
            }
        }
    }
    if !links.is_empty() {
        let r = snapshot::restore_links(b, trees, &p.cwd, &p.now, &p.checkpoint, &links)?;
        written.extend(r.written);
        skipped.extend(r.skipped);
    }
    Ok((written, skipped, aside))
}

/// The bytes of the regular file at PATH; none for a file that is not there and for a link.
fn held_at(b: &saman::Blocking, path: &Path) -> villa::Result<Option<Vec<u8>>> {
    if eitri::fs::symlink_metadata(b, path).is_ok_and(|m| m.is_symlink()) {
        return Ok(None);
    }
    match eitri::read_file(b, path, 1 << 30) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(eitri::FsError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// The permission bits of the text that the revert puts at PATH: a merge's, or the edited answer's.
fn text_mode(p: &Plan, path: &Path) -> u32 {
    let merged = p.merges.iter().find(|m| m.path == path).map(|m| m.mode);
    let edited = p.overlaps.iter().find(|(at, _)| at == path).map(|o| o.1);
    match merged.or(edited) {
        Some(mode) if mode != 0 => mode & 0o777,
        _ => 0o644,
    }
}

/// What S leaves at each path it writes: the merged or edited text, or the checkpoint's entry by its mode (a file's
/// bytes, a link's target, nothing where the checkpoint has none).  A gitlink, or a checkpoint the shadow repository
/// cannot read, is left out.
fn written_by(b2: &saman::Blocking, s: &Saved) -> Vec<(String, Left)> {
    let p = &s.plan;
    let entries: HashMap<PathBuf, snapshot::TreeChange> =
        snapshot::changed(b2, &p.root, &p.cwd, &p.now, &p.checkpoint)
            .unwrap_or_default()
            .into_iter()
            .map(|c| (c.path.clone(), c))
            .collect();
    let mut out = Vec::new();
    for path in targets(s) {
        let rel = path.to_string_lossy().into_owned();
        let seen = match goes(s, &path) {
            Goes::Stays => continue,
            Goes::Text(t) => Left::Bytes(t.into_bytes()),
            Goes::Checkpoint => {
                let Some(c) = entries.get(&path) else {
                    continue;
                };
                let bytes = || snapshot::blob(b2, &p.root, &p.cwd, &p.checkpoint, &rel).ok();
                match c.to_mode {
                    0 => Left::Gone,
                    0o100644 | 0o100755 => match bytes() {
                        Some(b) => Left::Bytes(b),
                        None => continue,
                    },
                    0o120000 => match bytes() {
                        Some(_) => Left::Link,
                        None => continue,
                    },
                    _ => continue,
                }
            }
        };
        out.push((rel, seen));
    }
    out
}

/// The streams' service of the revert.
fn streams_of(f: &dyn Host) -> villa::Result<std::sync::Arc<crate::streams::Service>> {
    crate::streams::service_of(f)
        .ok_or_else(|| villa::Error::unavailable("the streams are not started"))
}

/// The writes of the checkout at ROOT that a crash cut short, ended before anything reads its files: with each file
/// whose recovery set a text aside, what to tell of it.
#[must_use = "a text that a recovered write set aside must be told of"]
pub(crate) async fn recover_writes(root: &Path) -> Vec<(PathBuf, String)> {
    let at = root.to_path_buf();
    let ran = crate::clock::blocking(move |b| {
        eitri::safe::recover_checkout(b, &at)
            .into_iter()
            .filter_map(|(path, done)| Some((path, eitri::safe::kept_note(&done.kept)?)))
            .collect::<Vec<_>>()
    })
    .await;
    ran.unwrap_or_else(|e| {
        tracing::warn!("the unfinished writes of a checkout were not ended: {e}");
        Vec::new()
    })
}

/// What the streams hold of files a revert or a redo leaves: a path and its text, none where the file is gone.  A link, a
/// binary or a file too big is no text of the streams.
pub(crate) fn finals_of(left: Vec<(String, Left)>) -> Vec<(PathBuf, Option<String>)> {
    left.into_iter()
        .filter_map(|(rel, left)| match left {
            Left::Bytes(b) => String::from_utf8(b)
                .ok()
                .map(|t| (PathBuf::from(rel), Some(t))),
            Left::Gone => Some((PathBuf::from(rel), None)),
            Left::Link => None,
        })
        .collect()
}

/// The revert's takes in the streams, made with the files: the session's takes after the step taken back as the user's
/// events, and each file the revert wrote put right where the stream differs (so the streams hold the files as the revert
/// leaves them; a SKIPPED file is not one of them), after the files as they were are kept under
/// `refs/drgnx/undone/<row id>`.  Run again after a restart it writes nothing twice.  The revert's record: the list
/// index of its first take.
async fn record_takes(
    f: &dyn Host,
    s: &Saved,
    skipped: Vec<(PathBuf, String)>,
) -> villa::Result<i64> {
    let svc = streams_of(f)?;
    let p = s.plan.clone();
    let (s2, key) = (s.clone(), format!("refs/drgnx/undone/{}", s.id));
    let finals =
        crate::clock::blocking(move |b| -> villa::Result<Vec<(PathBuf, Option<String>)>> {
            snapshot::keep(b, &p.root, &p.cwd, &key, &p.now)?;
            let top = bru::Top::of(b, &p.cwd);
            let prefix = top.prefix_of(&p.cwd);
            let finals = finals_of(written_by(b, &s2))
                .into_iter()
                .filter(|(rel, _)| !skipped.iter().any(|(left, _)| left == rel));
            Ok(finals.map(|(rel, text)| (prefix.join(rel), text)).collect())
        })
        .await
        .map_err(|e| villa::Error::internal(e.to_string()))??;
    let branch = svc.repo_branch_at(&s.plan.cwd).await.ok_or_else(|| {
        villa::Error::invalid(format!("{} follows no branch", s.plan.cwd.display()))
    })?;
    crate::streams::revert::record(&svc, &branch, s.id, &s.plan.sid, s.plan.anchor, finals).await
}

/// What the revert writes at a path.
enum Goes {
    /// The checkpoint's version (or nothing, where the checkpoint has none).
    Checkpoint,
    /// This text: a merge with the user's later edit, or the user's edited answer.
    Text(String),
    /// Nothing: the user's file stays.
    Stays,
}

/// What S writes at PATH, by its mode and the user's answers.
fn goes(s: &Saved, path: &Path) -> Goes {
    let p = &s.plan;
    if s.mode == RevertMode::RollBackMine || p.restore.iter().any(|r| r == path) {
        return Goes::Checkpoint;
    }
    if let Some(m) = p.merges.iter().find(|m| m.path == path) {
        return Goes::Text(m.text.clone());
    }
    match p.overlaps.iter().position(|(o, _)| o == path) {
        Some(i) => match s.choices.get(i) {
            Some(RevertChoice::TakeReverted) => Goes::Checkpoint,
            Some(RevertChoice::Edited { text }) => Goes::Text(text.clone()),
            Some(RevertChoice::KeepUsers) | None => Goes::Stays,
        },
        None => Goes::Stays,
    }
}

/// The steps after the target marked undone by OP, and the session's conclusions after it withdrawn.
async fn graph(f: &dyn Host, p: &Plan, op: i64) -> villa::Result<()> {
    let (sid, seq) = (p.sid.clone(), p.seq);
    let after = f
        .writer()
        .db
        .read(move |c| starf::work::conclusions::after(c, &sid, seq))
        .await
        .map_err(|e| villa::Error::internal(e.to_string()))?;
    let (key, seq, now) = (
        format!("session:{}", p.sid),
        p.seq,
        crate::clock::wall_secs(),
    );
    let why = format!("reverted: step {seq} of {key} went back");
    f.writer()
        .write(
            &starf::work::asks::hub(),
            "history/revert/apply",
            move |tx| {
                norn::write::steps::mark_undone(tx, &key, seq, op)?;
                for c in &after {
                    match c {
                        starf::work::conclusions::Concluded::Decision(n) => {
                            norn::write::decisions::withdraw(tx, *n, &why, "revert", now)?;
                        }
                        starf::work::conclusions::Concluded::Finding(id) => {
                            norn::write::notes::withdraw(tx, id, &why, "revert", now)?;
                        }
                    }
                }
                Ok(())
            },
        )
        .await
        .map_err(|e| villa::Error::internal(e.to_string()))
}

/// The session's jobs stopped: every one it runs or queued here or on a runner. The queued ones first: a running job
/// that ends frees its slot, and the queue would start the next one before its turn to be stopped came.
async fn stop_jobs(f: &dyn Host, sid: &str) -> Result<(), String> {
    let mut rows = f.jobs().live().await.map_err(|e| e.message)?;
    rows.retain(|r| r.session.as_deref() == Some(sid));
    rows.sort_by_key(|r| r.status != runstav::methods::exec::ExecStatus::Queued);
    for row in rows {
        if let Err(e) = f.jobs().stop(&row.id).await {
            tracing::warn!(
                sid,
                job = row.id,
                "a job is not stopped for the revert: {}",
                e.message
            );
        }
    }
    Ok(())
}

/// S done step by step as the core says, from the start or (RESUME), after a restart, from its running row.  The row of
/// the streams' store is the revert's one state: it begins here (what the user chose is kept on it), follows each step,
/// holds the runners' patches that come back, and ends done when the core clears.
async fn run(f: &dyn Host, s: Saved, resume: bool) -> Result<w::Applied, Error> {
    let svc = streams_of(f).map_err(|e| internal(e.to_string()))?;
    if !resume {
        let json = serde_json::to_string(&s).map_err(|e| internal(e.to_string()))?;
        let begin = RevertEventRow::Begin {
            step: "Begin".into(),
            saved: json,
        };
        crate::streams::revert::event(&svc, s.id, begin)
            .await
            .map_err(|e| refused(STALE, format!("preview {}: {e}", s.id)))?;
    }
    // a step that fails leaves the row running: the next start finishes the revert from it
    steps(f, &svc, s, resume).await
}

/// The core's steps of S, each told to the row as it is done.
async fn steps(
    f: &dyn Host,
    svc: &crate::streams::Service,
    s: Saved,
    resume: bool,
) -> Result<w::Applied, Error> {
    use RevertEffect as E;
    use RevertEvent as V;
    use RevertStep as S;
    let p = s.plan.clone();
    let paths = targets(&s);
    let pending = Pending {
        op: 0,
        sid: p.sid.clone(),
        seq: p.seq,
        level: p.level,
        message: s.message.clone(),
        paths: paths.clone(),
        acp_before: s.acp_before.clone(),
        live: p.live,
    };
    let mut core = RevertCore::new();
    let first = if resume {
        V::Resume(pending)
    } else {
        V::Begin(pending)
    };
    let mut q: VecDeque<RevertEffect> = core.step(first).into();
    let mut out = w::Applied {
        op: 0,
        session: p.sid.clone(),
        level: None,
        commit: None,
        skipped: Vec::new(),
        conversation: w::ConversationRestore::Restored,
        kept_patches: Vec::new(),
        undone: String::new(),
    };
    let mut why = String::new();
    let mut rewound = false;
    let target = Target {
        sid: p.sid.clone(),
        seq: p.seq,
    };
    let mut seen: HashSet<String> = HashSet::new();
    loop {
        // a runner's patch that came back meanwhile (kept on the row by `patch_returned`): the core says what becomes of it
        for job in crate::streams::revert::held(svc, s.id).await {
            if seen.insert(job.clone()) {
                q.extend(core.step(V::RunnerPatch(job)));
            }
        }
        let Some(e) = q.pop_front() else { break };
        let ev = match e {
            E::Refuse(r) => return Err(refused(r, &why)),
            E::Detach => {
                if let Ok(sess) = f.agent_hub().find_process(&p.sid) {
                    sess.detach();
                    annall::done(
                        f.agent_hub().cancel_after_tool(&p.sid, HoldSource::Revert),
                        "revert",
                    );
                }
                continue;
            }
            E::StopJobs => match stop_jobs(f, &p.sid).await {
                Ok(()) => V::Done(S::Quiet),
                Err(e) => {
                    // the jobs cannot be listed, so none can be shown stopped: the revert does not go on over them
                    why = format!("the session's jobs cannot be read: {e}");
                    V::Failed(S::Quiet)
                }
            },
            E::Rescan => {
                let (root, cwd) = (checkpoints(f)?, p.cwd.clone());
                let now =
                    crate::clock::blocking(move |b| snapshot::tree_now(b, &root, &cwd, &cwd, &[]))
                        .await
                        .map_err(|e| internal(e.to_string()))?;
                let key = format!("session:{}", p.sid);
                let last = f
                    .writer()
                    .db
                    .read(move |c| norn::read::steps::for_session(c, &key, 0))
                    .await
                    .map_err(|e| internal(e.to_string()))?
                    .last()
                    .map(|s| s.seq);
                if now.ok().as_ref() == Some(&p.now) && last.unwrap_or(p.last_seq) == p.last_seq {
                    V::Done(S::Rescan)
                } else {
                    why = "the files or the session moved since the preview: preview again".into();
                    V::Failed(S::Rescan)
                }
            }
            // the row began with the run: the revert is durable from its start, and the takes are made with the files
            E::Record => V::Done(S::Record),
            // no watcher of the old history is told: the streams take what is on disk by content
            E::ExpectWrite(_) => continue,
            E::WriteFiles => {
                let (trees, s2) = (checkpoints(f)?, s.clone());
                let wrote = crate::clock::blocking(move |b| write_files(b, &trees, &s2))
                    .await
                    .map_err(|e| villa::Error::internal(e.to_string()))
                    .and_then(|r| r);
                match wrote {
                    Ok((_, skipped, aside)) => {
                        out.skipped = skipped_of(&skipped);
                        // written, and told: the takes go by what was left, not by these
                        out.skipped.extend(skipped_of(&aside));
                        match record_takes(f, &s, skipped).await {
                            Ok(o) => {
                                out.op = o;
                                V::Done(S::Files)
                            }
                            Err(e) => {
                                tracing::warn!(sid = p.sid, "the revert's takes are not made: {e}");
                                why = e.message().to_owned();
                                V::Failed(S::Files)
                            }
                        }
                    }
                    Err(e) => {
                        tracing::warn!(sid = p.sid, "the revert's files are not written: {e}");
                        why = e.message().to_owned();
                        V::Failed(S::Files)
                    }
                }
            }
            E::Graph => match graph(f, &p, out.op).await {
                Ok(()) => V::Done(S::Graph),
                Err(e) => {
                    tracing::warn!(sid = p.sid, "the revert's steps are not marked: {e}");
                    V::Failed(S::Graph)
                }
            },
            E::Rewind => {
                let acp = session::read_rows(f.agent_hub(), Some(&p.sid))
                    .await
                    .into_iter()
                    .next()
                    .map(|r| r.7);
                if acp.is_some() && acp != s.acp_before {
                    // rewound before a crash: not again
                    rewound = true;
                    V::Done(S::Conversation)
                } else {
                    match rewind::rewind_conversation(f.agent_hub(), f, &target, s.message.clone())
                        .await
                    {
                        Ok(level) => {
                            rewound = true;
                            out.level = Some(level);
                            V::Done(S::Conversation)
                        }
                        Err(e) => {
                            out.conversation = w::ConversationRestore::NotRestored {
                                label: format!("conversation not restored: {}", e.message),
                            };
                            V::Failed(S::Conversation)
                        }
                    }
                }
            }
            E::Reattach => {
                if !rewound && let Ok(sess) = f.agent_hub().find_process(&p.sid) {
                    sess.reattach(None);
                }
                continue;
            }
            E::NotRestored => {
                if out.conversation == w::ConversationRestore::Restored {
                    out.conversation = w::ConversationRestore::NotRestored {
                        label: FINISHED.into(),
                    };
                }
                continue;
            }
            E::Commit => {
                let at = p.cwd.clone();
                let head = crate::clock::blocking(move |b| snapshot::head_of(b, &at))
                    .await
                    .ok()
                    .flatten();
                if p.head.is_some() && p.head == head {
                    V::Done(S::Commit)
                } else {
                    let subject = format!("revert to step {} of session {}", p.seq, p.sid);
                    match super::tree::commit_in_sandbox(f, &p.sid, &p.cwd, &paths, &subject).await
                    {
                        Ok(c) => {
                            out.commit = c;
                            V::Done(S::Commit)
                        }
                        Err(e) => {
                            tracing::warn!(sid = p.sid, "the revert's commit failed: {e}");
                            out.skipped.push(w::RevertSkipped {
                                path: String::new(),
                                reason: format!("commit: {e}"),
                            });
                            V::Failed(S::Commit)
                        }
                    }
                }
            }
            // the row ends done: nothing is left for a restart to finish
            E::Clear => {
                match crate::streams::revert::event(svc, s.id, RevertEventRow::Finish).await {
                    Ok(()) => V::Done(S::Clear),
                    Err(e) => {
                        tracing::warn!(sid = p.sid, "the revert's row is not ended: {e}");
                        V::Failed(S::Clear)
                    }
                }
            }
            E::Broadcast => {
                f.broadcast(
                    "history/applied",
                    json!({"op": out.op, "paths": paths, "worktree": p.cwd, "skipped": out.skipped}),
                );
                continue;
            }
            E::TellManager => {
                tell_manager(f, &p, &out);
                continue;
            }
            E::KeepPatch(id) => {
                out.kept_patches.push(id);
                continue;
            }
        };
        #[cfg(any(test, feature = "revert-park"))]
        if let V::Done(at) = &ev
            && !goes_on(f, *at).await
        {
            return Err(internal(format!("the hub stopped after {at:?}")));
        }
        if let V::Done(at) = &ev
            && *at != S::Clear
            && let Err(e) = crate::streams::revert::event(
                svc,
                s.id,
                RevertEventRow::At {
                    step: format!("{at:?}"),
                },
            )
            .await
        {
            tracing::warn!(sid = p.sid, "the revert's step is not kept: {e}");
        }
        q.extend(core.step(ev));
    }
    // came back as the revert ended: kept all the same
    for job in crate::streams::revert::held(svc, s.id).await {
        if seen.insert(job.clone()) {
            out.kept_patches.push(job);
        }
    }
    out.undone = format!("refs/drgnx/undone/{}", s.id);
    Ok(out)
}

/// The manager P's session is a worker of, told what the user's revert did (a message from the hub, queued behind
/// its turn when it is busy).  A manager that is not running is not told: the revert is in its worker's record.
fn tell_manager(f: &dyn Host, p: &Plan, out: &w::Applied) {
    use stjorn::cleared::Id;
    let Some(m) = &p.manager else { return };
    // ids and numbers only: no file and no word of the worker
    let words = match &out.conversation {
        w::ConversationRestore::Restored => {
            "[drgnx] The user reverted your worker {} to its step {}: its files went back to that step and its \
             decisions and findings after it were withdrawn; its conversation went back to that step too. The revert \
             is commit {}."
        }
        w::ConversationRestore::NotRestored { .. } => {
            "[drgnx] The user reverted your worker {} to its step {}: its files went back to that step and its \
             decisions and findings after it were withdrawn; its conversation did not go back. The revert is commit {}."
        }
    };
    let text = stjorn::cleared::Out::fixed(
        words,
        &[
            Id::record(&p.sid),
            Id::number(p.seq),
            Id::record(out.commit.as_deref().unwrap_or("none")),
        ],
    );
    if let Err(e) = f.agent_hub().prompt(m, text, fylgja::queue::Origin::Hub) {
        tracing::info!(
            manager = m,
            sid = p.sid,
            "the manager is not told of the revert: {}",
            e.message
        );
    }
}

/// At start-up, before the sessions resume: every revert a restart found running in the streams' store finished from its
/// row (the files by content, the takes, the steps and conclusions, the conversation unless it was rewound already, a
/// commit only when one is left to make, then the row ended).
pub async fn finish_pending(f: &dyn Host) {
    let Some(svc) = crate::streams::service_of(f) else {
        return;
    };
    for (id, json) in crate::streams::revert::running(&svc).await {
        let Ok(mut saved) = serde_json::from_str::<Saved>(&json) else {
            tracing::warn!(id, "a running revert's record cannot be read");
            continue;
        };
        saved.id = id;
        let _held = f.reverts().hold(&saved.plan.cwd);
        // the start has no caller: what was set aside is told at the project's next open
        svc.tell_at_open(&saved.plan.cwd, recover_writes(&saved.plan.cwd).await);
        let cwd = saved.plan.cwd.clone();
        match run(f, saved, true).await {
            Ok(a) => {
                let why = "a revert finished at start left it";
                let left = a.skipped.iter();
                let left = left.map(|l| (cwd.join(&l.path), format!("{why}: {}", l.reason)));
                svc.tell_at_open(&cwd, left.collect());
                tracing::info!(op = a.op, sid = a.session, "a running revert finished");
            }
            Err(e) => tracing::warn!(id, "a running revert did not finish: {}", e.message),
        }
    }
}

#[cfg(test)]
mod keep_tests;

#[cfg(test)]
mod hold_tests {
    use super::Reverts;
    use std::path::Path;

    #[test]
    fn a_worktree_is_held_by_one_revert_at_a_time() {
        let reverts = Reverts::default();
        let tree = Path::new("/w/one");
        let held = reverts.hold(tree);
        assert!(held.is_some());
        assert!(reverts.hold(tree).is_none());
        assert!(reverts.hold(Path::new("/w/two")).is_some());
        drop(held);
        assert!(reverts.hold(tree).is_some());
    }
}

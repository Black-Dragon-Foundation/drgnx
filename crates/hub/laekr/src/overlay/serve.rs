//! The workbench tools `change` and `tx` as the hub answers them (plan Tasks 10 to 12): one function, for the overlay of the
//! caller's session in the folder it works in. The tools (`verk::change`, `verk::tx`) check the call's shape and ask the hub
//! ([`verk::Hub::workbench`]); the hub's CLI and its methods call the same function.

use std::future::Future;
use std::path::{Path, PathBuf};

use hefill::apply::{Change, Outcome, Target};
use hefill::handle::Checkout;
use muninn::host::{EDITOR_WAIT, EditorTexts};
use runstav::methods::workbench::{
    HoldsAnswer, HoldsParams, ImportSpec, WorkbenchAnswer, WorkbenchParams,
};
use runstav::wire::{Error, ErrorCode};
use serde_json::Value;
use spor::overlay::OverlayState;
use stofn::caller::Caller;

use super::check::Commands;
use super::commit::Refusal;
use super::replace::{Lines, Proof};
use super::{GitDone, Seat};
use crate::host::Host;
use crate::streams::Service;

fn ok(text: String) -> WorkbenchAnswer {
    WorkbenchAnswer {
        text,
        refused: false,
    }
}

fn refused(text: impl Into<String>) -> WorkbenchAnswer {
    WorkbenchAnswer {
        text: text.into(),
        refused: true,
    }
}

/// The editor's unsaved text as ASKED gives it, within the limit of a search. Without it the call does nothing: a write
/// over text that the user has not saved cannot be taken back.
pub(super) async fn unsaved_within(
    asked: impl Future<Output = villa::Result<EditorTexts>>,
) -> villa::Result<EditorTexts> {
    // timer: deadline — a store that is held or a disk that is stuck sends no event about it
    match crate::clock::timeout(EDITOR_WAIT, asked).await {
        Ok(told) => told,
        Err(_) => Err(villa::Error::timeout(
            "the editor's unsaved text did not come within 1 s, so nothing is done: send the call again",
        )),
    }
}
/// Who calls: the agent itself, whose commit asks the user's matrix, or the user (the wire methods, user class), who is
/// the one that the matrix asks. Paths, the deny list and unsaved text hold for both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    Agent,
    User,
}

/// One call of a workbench op.
pub struct Call<'a> {
    /// The folder of the project that it is about.
    pub root: PathBuf,
    /// The checkout that the answer's handles are for.
    pub checkout: Checkout,
    /// The session whose overlay it is; none is refused.
    pub session: Option<String>,
    pub tool: &'a str,
    pub op: &'a str,
    pub args: Value,
    /// The name of the checkout, for the line of a write of a call that did not name it.
    pub named: Option<String>,
}

/// CALL, made by BY.
pub async fn serve(f: &dyn Host, by: By, call: Call<'_>) -> WorkbenchAnswer {
    let Call {
        root,
        checkout,
        session,
        tool,
        op,
        args,
        named,
    } = call;
    let Some(key) = session else {
        return refused("a change belongs to a session, and this call has none");
    };
    let Some(svc) = crate::streams::service_of(f) else {
        return refused("the hub is starting");
    };
    // the overlay is of the worktree: the git top level of the folder the caller works in
    let root = match f.tools().git().get(&root).await.top {
        Some(top) => PathBuf::from(top),
        None => root,
    };
    let branch = match svc.branch_at(&root).await {
        Some(branch) => branch,
        // these two read no branch, and must reach an overlay in a folder whose `.git` broke since it was made
        None if tool == "tx" && matches!(op, "status" | "discard") => String::new(),
        None => return refused(format!("{} is on no branch the hub knows", root.display())),
    };
    let mut args = args;
    let write = match Write::take(tool, &mut args) {
        Ok(write) => write,
        Err(why) => return refused(why),
    };
    let seat = Seat {
        key,
        root,
        branch,
        checkout,
        made: Default::default(),
        token: write.as_ref().and_then(|w| w.token.clone()),
    };
    // a commit that no call runs any more is ended before this one reads the state
    if let Err(e) = svc.overlay_settle(&seat).await {
        return refused(e.to_string());
    }
    match without_paths(&svc, by, &seat, tool, op, &args).await {
        Ok(None) => {}
        Ok(Some(answer)) => return answer,
        Err(e) => return refused(e.to_string()),
    }
    // what the key was sent is no proof of what this caller saw: a place must carry its own
    let shared = by == By::Agent && hefill::ledger::may_serve_many(&seat.key);
    let done = match (tool, op) {
        ("change", "edit") => edit(f, by, &svc, &seat, &args, shared).await,
        ("change", "patch") => patch(f, by, &svc, &seat, &args).await,
        ("change", "replace") => replace(f, by, &svc, &seat, &args, shared).await,
        ("change", "rename") => rename(f, &svc, &seat, &args, shared).await,
        ("change", "imports") => imports(f, &svc, &seat, &args).await,
        ("change", "signature") => signature(f, &svc, &seat, &args, shared).await,
        ("change", "move") => move_item(f, &svc, &seat, &args, shared).await,
        ("tx", "check") => check(f, &svc, &seat, &args).await,
        ("tx", "commit") => commit(f, by, &svc, &seat, &args).await,
        ("tx", "discard") => discard(&svc, &seat, &args).await,
        ("tx", "rebase") => svc.overlay_rebase(&seat).await.map(|r| {
            if r.conflicts.is_empty() {
                ok("rebased: every file is on the disk's text now".to_owned())
            } else {
                ok(format!(
                    "rebased; these files keep your text: {}. {}",
                    r.conflicts.join(", "),
                    r.ways.join(". ")
                ))
            }
        }),
        ("tx", "status") => status(&svc, &seat).await,
        _ => return refused(format!("{tool} has no op {op}")),
    };
    let answer = done.unwrap_or_else(|e| refused(e.to_string()));
    match write {
        Some(write) if !answer.refused => {
            write_now(f, by, &svc, &seat, answer, write.message, named).await
        }
        _ => answer,
    }
}

/// What an agent's `tx check` and `tx discard` with no `paths` answer; none for every other call. All agents of one
/// session share one overlay, so each file that such a call covers or drops is one that the call names. An empty overlay is
/// answered here and not by the op: the op would take a file that another agent puts in after this look.
pub(super) async fn without_paths(
    svc: &Service,
    by: By,
    seat: &Seat,
    tool: &str,
    op: &str,
    args: &Value,
) -> villa::Result<Option<WorkbenchAnswer>> {
    let ours = by == By::Agent && tool == "tx" && matches!(op, "check" | "discard");
    if !ours || paths_of(args)?.is_some() {
        return Ok(None);
    }
    let files: Vec<String> = svc
        .overlay_files(seat)
        .await?
        .into_iter()
        .map(|c| c.path)
        .collect();
    // the placeholder is no JSON: a call that is sent as it stands fails, and drops no file of another agent
    Ok(Some(if !files.is_empty() {
        refused(format!(
            "nothing is done: `tx {op}` needs `paths`. All agents of your session share one overlay, and it holds \
             {}. Name only the files that you changed: `tx op={op} args={{\"paths\":[YOUR FILES],\"worktree\":{}}}`",
            files.join(", "),
            serde_json::json!(seat.root.to_string_lossy())
        ))
    } else if op == "check" {
        ok(super::check::Verdict::default().text())
    } else {
        ok(NOTHING_TO_DISCARD.to_owned())
    }))
}

/// `commit: true` of a `change`: the call checks and writes what it changed, and nothing else.
struct Write {
    /// The token of a refusal: the overlay held exactly its texts, so this call may write them with its correction.
    token: Option<String>,
    message: Option<String>,
}

impl Write {
    /// Takes `commit`, `token` and `message` out of the arguments of TOOL.
    fn take(tool: &str, args: &mut Value) -> Result<Option<Write>, String> {
        let Some(args) = args.as_object_mut().filter(|_| tool == "change") else {
            return Ok(None);
        };
        let commit = match args.remove("commit") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => b,
            Some(_) => return Err("commit: true or false".to_owned()),
        };
        let mut text = |key: &str| match args.remove(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s)),
            Some(_) => Err(format!("{key}: a text")),
        };
        let (token, message) = (text("token")?, text("message")?);
        if !commit && (token.is_some() || message.is_some()) {
            return Err("token and message go with commit: true".to_owned());
        }
        Ok(commit.then_some(Write { token, message }))
    }
}

/// ANSWER of a `change` that asked to be written: the check and the commit of exactly the texts that this call left,
/// by the same two steps as `tx check` and `tx commit`. Where one of them says no before a file is written, the change
/// stays in the overlay and the answer says why.
async fn write_now(
    f: &dyn Host,
    by: By,
    svc: &Service,
    seat: &Seat,
    mut answer: WorkbenchAnswer,
    message: Option<String>,
    named: Option<String>,
) -> WorkbenchAnswer {
    // the line of a write starts with its word; no other text of the answer is looked at
    let in_named = |line: String| match &named {
        Some(name) => line.replacen("written: ", &format!("written in {name}: "), 1),
        None => line,
    };
    let made = saman::lock(&seat.made).take();
    let Some(made) = made else {
        answer
            .text
            .push_str("\nnothing to write: the call changed no file");
        return answer;
    };
    match write_made(f, by, svc, seat, &made, message).await {
        Ok(rest) => match &made.plain {
            // the call did what it asked: its own words, the other files that went with them, and what the commit said
            Some(plain) => answer.text = in_named(written_line(plain, &made.also(), &rest)),
            None => {
                let paths: Vec<&str> = made.texts.keys().map(String::as_str).collect();
                answer.text.push('\n');
                answer
                    .text
                    .push_str(&in_named(written_line(&paths.join(", "), &[], &rest)));
            }
        },
        Err((why, written)) => {
            answer.refused = true;
            answer.text.push('\n');
            if !written {
                answer
                    .text
                    .push_str("the change is in your overlay and is NOT written: ");
            }
            answer.text.push_str(&why);
        }
    }
    // a token whose check saw other texts lets nothing through: its other files stay where they are, and that is said
    if seat.token.is_some() && made.allowed.is_empty() {
        answer.text.push_str(
            "\nthe token did not fit any more: its check saw other texts, so its other files are not written",
        );
    }
    answer
}

/// `written: WHAT`, with the files of ALSO that the call did not change itself and REST (the commit, the notices).
pub(super) fn written_line(what: &str, also: &[&str], rest: &str) -> String {
    let also = match also {
        [] => String::new(),
        files => format!(
            "; also written, as the check of the token saw them: {}",
            files.join(", ")
        ),
    };
    format!("written: {what}{also}{rest}")
}

/// An error of the hub itself does not say whether a file was written: WHY, and how to look.
pub(super) fn not_known(why: &str) -> String {
    format!(
        "{why}\nit is not known if the files are written: compare the disk with your change, then `tx op=status`"
    )
}
/// What the commit of MADE said after its count of files; else why nothing is written, and whether files are or can
/// be on the disk all the same.
async fn write_made(
    f: &dyn Host,
    by: By,
    svc: &Service,
    seat: &Seat,
    made: &super::Touched,
    message: Option<String>,
) -> Result<String, (String, bool)> {
    let kept = |why: String| (why, false);
    if let Some(why) = earlier(made) {
        return Err(kept(why));
    }
    let paths: Vec<String> = made.texts.keys().cloned().collect();
    let verdict = verdict_of(f, svc, seat, Some(paths.clone()))
        .await
        .map_err(|e| kept(e.to_string()))?
        .map_err(kept)?;
    if let Some(why) = stands(made, &verdict) {
        return Err(kept(why));
    }
    let mut args = serde_json::json!({"token": verdict.token});
    if let Some(message) = message {
        args["message"] = serde_json::json!(message);
    }
    let (done, written) = commit_of(f, by, svc, seat, &args)
        .await
        .map_err(|e| (not_known(&e.to_string()), true))?;
    if done.refused {
        return Err((done.text, written));
    }
    let mut rest = done
        .text
        .strip_prefix(&format!("committed {} files", paths.len()))
        .unwrap_or("")
        .to_owned();
    if !verdict.not_checked.is_empty() || !verdict.unconfirmed.is_empty() {
        rest.push_str("; not checked");
    }
    Ok(rest)
}

/// Why MADE is not written for what the overlay held before the call: a file of it, but the ones that its token lets it
/// write, had a change that this call did not make, and no write takes that change with it.
pub(super) fn earlier(made: &super::Touched) -> Option<String> {
    let held: Vec<&str> = made
        .held
        .iter()
        .filter(|(path, _)| !made.allowed.contains(*path))
        .map(|(_, what)| what.as_str())
        .collect();
    (!held.is_empty()).then(|| {
        format!(
            "your overlay already held a change of {} from an earlier call (it can be of another agent of your \
             session), and this call's text is in the overlay beside it. When that change is not yours, leave the \
             draft as it is and wait or ask. `tx op=commit` writes BOTH: `tx op=check args={args}` gives the token \
             for `tx op=commit` with the same `paths` and `worktree`. `tx op=discard args={args}` drops your change \
             and also the earlier one in these files",
            held.join("; "),
            args = own_files(made.touched.iter(), made),
        )
    })
}

/// The arguments of a `tx` call about FILES of MADE and no other.
fn own_files<'a>(files: impl Iterator<Item = &'a String>, made: &super::Touched) -> Value {
    serde_json::json!({"paths": files.collect::<Vec<_>>(), "worktree": made.worktree})
}

/// Why VERDICT does not let MADE be written: the check saw other texts than the ones that the call left, or it found a
/// problem that was not there before.
pub(super) fn stands(made: &super::Touched, verdict: &super::check::Verdict) -> Option<String> {
    // the check is of the overlay as it is now: another call of the same session can have changed a file since
    if spor::overlay::overlay_hash(&made.texts) != verdict.token {
        let paths: Vec<&str> = made.texts.keys().map(String::as_str).collect();
        return Some(format!(
            "another call changed {} while this one ran: read it again, then `tx op=check args={}`, and `tx \
             op=commit` with its token and the same `paths` and `worktree`",
            paths.join(", "),
            own_files(made.texts.keys(), made)
        ));
    }
    verdict
        .problems
        .iter()
        .any(super::check::Problem::stops)
        .then(|| {
            format!(
                "{}correct it, and send the change with commit: true and token: {}",
                verdict.text(),
                verdict.token
            )
        })
}

/// `tx/holds`: whether the file of P is in an overlay of one of the processes of P's agent kind (`ext:KIND:PID[-HASH]`).
pub async fn holds(f: &dyn Host, p: HoldsParams) -> Result<HoldsAnswer, Error> {
    let Some(svc) = crate::streams::service_of(f) else {
        return Ok(HoldsAnswer { held: false });
    };
    let tags: Vec<String> = p
        .pids
        .iter()
        .map(|pid| format!("ext:{}:{pid}", p.kind))
        .collect();
    let held = svc
        .overlay_holds(&PathBuf::from(&p.path), move |key| {
            tags.iter().any(|tag| {
                key.strip_prefix(tag.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
            })
        })
        .await
        .map_err(|e| Error::new(ErrorCode::Internal, e.to_string()))?;
    Ok(HoldsAnswer { held })
}

/// Whether `change` can write each of PATHS of ROOT and `tx commit` take it: ROOT is on a branch the hub knows and no
/// path is one the hub never writes for an agent or one of the deny list.
pub async fn writable(f: &dyn Host, root: &Path, paths: Vec<String>) -> villa::Result<()> {
    let svc = crate::streams::service_of(f)
        .ok_or_else(|| villa::Error::unavailable("the hub is starting"))?;
    if svc.branch_at(root).await.is_none() {
        return Err(villa::Error::invalid(format!(
            "{} is on no branch the hub knows",
            root.display()
        )));
    }
    super::door::paths(f, root, paths)
        .await
        .map_err(villa::Error::invalid)
}

/// `change/*` and `tx/*`: the op of TOOL as the user's call of P (the wire's door to the same answer the tools give).
pub async fn wire(
    f: &dyn Host,
    tool: &str,
    op: &str,
    p: WorkbenchParams,
    checkout: Checkout,
) -> Result<WorkbenchAnswer, Error> {
    let write = (p.commit, p.token.clone(), p.message.clone());
    // the tool's own arguments: the keys that this op takes
    let args = match op {
        "edit" => serde_json::json!({"changes": p.changes.unwrap_or_default()}),
        "patch" => serde_json::json!({"patch": p.patch.unwrap_or_default()}),
        "replace" => {
            let mut a = serde_json::json!({"handles": p.handles.unwrap_or_default()});
            let texts = [
                ("old", p.old),
                ("new", p.new),
                ("pattern", p.pattern),
                ("rewrite", p.rewrite),
            ];
            for (key, value) in texts {
                if let Some(v) = value {
                    a[key] = serde_json::json!(v);
                }
            }
            for (key, value) in [("word", p.word), ("partial", p.partial), ("show", p.show)] {
                if let Some(v) = value {
                    a[key] = serde_json::json!(v);
                }
            }
            a
        }
        "rename" => serde_json::json!({
            "def": p.def, "to": p.to, "include": p.include, "skip": p.skip,
        }),
        "imports" => {
            let list = |l: Option<Vec<ImportSpec>>| {
                l.unwrap_or_default()
                    .into_iter()
                    .map(|i| serde_json::json!({"path": i.path, "item": i.item}))
                    .collect::<Vec<_>>()
            };
            serde_json::json!({
                "add": list(p.add), "remove": list(p.remove), "prune": p.prune.unwrap_or(false),
            })
        }
        "move" => serde_json::json!({
            "def": p.def, "to": p.to, "include": p.include, "skip": p.skip,
        }),
        "signature" => serde_json::json!({
            "def": p.def, "edits": p.edits, "include": p.include, "skip": p.skip,
        }),
        "commit" => {
            let mut a = serde_json::json!({"token": p.token.unwrap_or_default()});
            if let Some(m) = p.message {
                a["message"] = serde_json::json!(m);
            }
            if let Some(paths) = p.paths {
                a["paths"] = serde_json::json!(paths);
            }
            a
        }
        "check" | "discard" => serde_json::json!({"paths": p.paths}),
        _ => serde_json::json!({}),
    };
    let mut args = args;
    if tool == "change" {
        let (commit, token, message) = write;
        if let Some(commit) = commit {
            args["commit"] = serde_json::json!(commit);
        }
        for (key, value) in [("token", token), ("message", message)] {
            if let Some(value) = value {
                args[key] = serde_json::json!(value);
            }
        }
    }
    let root = PathBuf::from(&p.root);
    if !root.is_absolute() {
        return Err(
            Error::new(ErrorCode::InvalidParams, "root: an absolute folder").with_path("root"),
        );
    }
    let call = Call {
        root,
        checkout,
        session: Some(p.session),
        tool,
        op,
        args,
        named: None,
    };
    Ok(serve(f, By::User, call).await)
}

async fn check(
    f: &dyn Host,
    svc: &Service,
    seat: &Seat,
    args: &Value,
) -> villa::Result<WorkbenchAnswer> {
    let only = paths_of(args)?;
    Ok(match verdict_of(f, svc, seat, only).await? {
        Ok(verdict) => ok(verdict.text()),
        Err(why) => refused(why),
    })
}

/// The check of the overlay of SEAT (of the files ONLY of it), or why the door keeps a file of it out.
async fn verdict_of(
    f: &dyn Host,
    svc: &Service,
    seat: &Seat,
    only: Option<Vec<String>>,
) -> villa::Result<Result<super::check::Verdict, String>> {
    let commands = Commands {
        format: f.settings().workbench_format_command(),
        rules: f.settings().workbench_file_rules_command(),
        dir: Some(seat.root.clone()),
    };
    if let Err(why) = door_of_files(f, svc, seat, only.as_deref()).await {
        return Ok(Err(why));
    }
    let unsaved = unsaved_within(f.editor_unsaved(&seat.root)).await?;
    let mut verdict = svc
        .overlay_check(seat, f.parser_set(), commands, unsaved, only)
        .await?;
    super::proof::problems(f, svc, seat, &mut verdict).await?;
    Ok(Ok(verdict))
}

const NOTHING_TO_DISCARD: &str = "nothing to discard: the overlay is empty";

async fn discard(svc: &Service, seat: &Seat, args: &Value) -> villa::Result<WorkbenchAnswer> {
    let only = paths_of(args)?;
    let part = only.is_some();
    let gone = svc.overlay_discard(seat, only).await?;
    Ok(ok(if gone.is_empty() {
        NOTHING_TO_DISCARD.to_owned()
    } else if part {
        format!("discarded from the overlay: {}", gone.join(", "))
    } else {
        format!("overlay discarded: {}", gone.join(", "))
    }))
}

async fn edit(
    f: &dyn Host,
    by: By,
    svc: &Service,
    seat: &Seat,
    args: &Value,
    shared: bool,
) -> villa::Result<WorkbenchAnswer> {
    let mut changes = hefill::apply::changes_from_args(args)?;
    if shared {
        for change in &mut changes {
            let bare = match &change.at {
                Target::Range { path, start, end } => Some((path.clone(), *start, *end)),
                // the start of a file is a place that cannot be stale
                Target::Insert { path, after } if *after > 0 => {
                    Some((path.clone(), *after, *after))
                }
                _ => None,
            };
            if let Some((path, start, end)) = bare {
                change.at = Target::Bare { path, start, end };
            }
        }
    }
    outcomes(f, by, svc, seat, changes).await
}

/// A place of `replace`, or the `def` of another op, with no hash needs one when its caller's key is shared.
fn need_hash(lines: &mut Lines, shared: bool) {
    if shared
        && let Lines::Range { proof, .. } = lines
        && *proof == Proof::None
    {
        *proof = Proof::Needed;
    }
}

async fn replace(
    f: &dyn Host,
    by: By,
    svc: &Service,
    seat: &Seat,
    args: &Value,
    shared: bool,
) -> villa::Result<WorkbenchAnswer> {
    // the user sees each changed line; an agent asks for them with `show`
    let mut args = args.clone();
    let asked = args.as_object_mut().and_then(|o| o.remove("show"));
    let show = by == By::User || asked.and_then(|s| s.as_bool()) == Some(true);
    let mut replace = super::replace::from_args(&args)?;
    for place in &mut replace.places {
        need_hash(&mut place.lines, shared);
    }
    let mut note = String::new();
    if replace.places.iter().any(super::replace::Place::is_glob) {
        let allowed = allowed_files(f, svc, seat).await?;
        note = allowed.not_matched(&replace.places);
        replace =
            super::replace::expand(replace, &allowed.files).map_err(|e| match note.trim_end() {
                "" => e,
                note => villa::Error::new(e.kind(), format!("{}. {note}", e.message())),
            })?;
    }
    let paths: Vec<String> = replace.places.iter().map(|p| p.path.clone()).collect();
    if let Err(why) = super::door::paths(f, &seat.root, paths.clone()).await {
        return Ok(refused(why));
    }
    if by == By::Agent
        && let Err(why) = super::door::records(f, &seat.key, &seat.root, paths).await
    {
        return Ok(refused(why));
    }
    let seen = f.seen(seat.key.clone()).await?;
    let done = svc
        .overlay_replace(seat, replace, f.parser_set(), seen)
        .await?;
    if show {
        return Ok(ok(done.text() + &note));
    }
    if done.moved.is_empty()
        && let Some(made) = saman::lock(&seat.made).as_mut()
    {
        let mut plain = format!(
            "{} matches replaced: {}\n",
            done.files.values().sum::<usize>(),
            done.counts()
        );
        done.notes(&mut plain);
        plain.push_str(&note);
        made.plain = Some(plain.trim_end().to_owned());
    }
    Ok(ok(done.counts_text() + &note))
}

/// What an op of an agent may look at in a worktree.
struct Allowed {
    files: Vec<String>,
    /// What the deny list keeps out.
    kept_out: Vec<String>,
}

impl Allowed {
    /// What an answer about the globs of PLACES says of the files that they match and the list keeps out; empty for none. A
    /// number and no name, as in [`Allowed::answer`].
    fn not_matched(&self, places: &[super::replace::Place]) -> String {
        let globs: Vec<String> = places
            .iter()
            .filter(|p| p.is_glob())
            .map(|p| p.path.clone())
            .collect();
        let globs = hrafn::files::PathGlobs::new(&globs, &[]);
        match self.kept_out.iter().filter(|f| globs.allows(f)).count() {
            0 => String::new(),
            n => format!(
                "Not looked at, because they are private (the deny list, or a secret file's name): {n} file(s) that the globs match.\n"
            ),
        }
    }

    /// The answer TEXT of an op that looked for uses, with the number of the files that it did not look at. No name: the
    /// agent does not learn which files the user keeps out.
    fn answer(&self, mut text: String) -> WorkbenchAnswer {
        // each Rust file can hold a use that the op does not see
        let rust = self.kept_out.iter().filter(|f| f.ends_with(".rs")).count();
        if rust > 0 {
            if !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&format!(
                "Not looked at, because they are private (the deny list, or a secret file's name): {rust} Rust file(s). They \
                 can hold uses that are not changed."
            ));
        }
        ok(text)
    }

    /// [`Allowed::answer`] for an op that a language server proved for the file DEF: the server does not see the files
    /// that the list keeps out, of any language of that kind.
    fn answer_of_server(&self, mut text: String, def: &str) -> WorkbenchAnswer {
        let ext = Path::new(def).extension();
        let out = self.kept_out.iter();
        let n = out.filter(|f| Path::new(f).extension() == ext).count();
        if n > 0 {
            if !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&format!(
                "Not looked at, because they are private (the deny list, or a secret file's name): {n} file(s) of this kind. \
                 They can hold uses that are not changed."
            ));
        }
        ok(text)
    }
}

/// The files of SEAT's worktree that an op may read for the agent, by one look at what is private. An error while nobody
/// knows what the list keeps out: an op that then went on would leave files out and say nothing.
async fn allowed_files(f: &dyn Host, svc: &Service, seat: &Seat) -> villa::Result<Allowed> {
    let (listing, secret) = svc.overlay_listing(seat).await?;
    let paths = listing.iter().map(|path| seat.root.join(path)).collect();
    let whys = f.agent_refusals(paths).await?;
    let mut allowed = Allowed {
        files: Vec::with_capacity(listing.len()),
        kept_out: secret,
    };
    for (path, why) in listing.into_iter().zip(whys) {
        match why {
            None => allowed.files.push(path),
            Some(_) => allowed.kept_out.push(path),
        }
    }
    Ok(allowed)
}

async fn rename(
    f: &dyn Host,
    svc: &Service,
    seat: &Seat,
    args: &Value,
    shared: bool,
) -> villa::Result<WorkbenchAnswer> {
    let mut rename = super::rename::from_args(args)?;
    need_hash(&mut rename.def.lines, shared);
    if let Err(why) = super::door::paths(f, &seat.root, [rename.def.path.clone()]).await {
        return Ok(refused(why));
    }
    let allowed = allowed_files(f, svc, seat).await?;
    let files = allowed.files.clone();
    let seen = f.seen(seat.key.clone()).await?;
    // a language server is the proof where one can run; the built rules are only where none can
    if let Some(done) = super::proof::rename(f, svc, seat, &rename, &files, &seen).await? {
        return Ok(allowed.answer_of_server(done.text(), &rename.def.path));
    }
    let would = svc
        .overlay_rename(
            seat,
            rename.clone(),
            f.parser_set(),
            seen.clone(),
            files.clone(),
            None,
        )
        .await?;
    let paths = would.paths();
    if let Err(why) = super::door::paths(f, &seat.root, paths.clone()).await {
        return Ok(refused(why));
    }
    let approved = Some(paths.into_iter().collect());
    let done = svc
        .overlay_rename(seat, rename, f.parser_set(), seen, files, approved)
        .await?;
    Ok(allowed.answer(done.text()))
}

/// The line of an answer that says which language server proved the uses; empty for the built rules.
fn proven_by(server: Option<String>) -> String {
    server.map_or_else(String::new, |id| {
        format!("The uses are those of the language server {id}.\n")
    })
}

async fn imports(
    f: &dyn Host,
    svc: &Service,
    seat: &Seat,
    args: &Value,
) -> villa::Result<WorkbenchAnswer> {
    let imports = super::imports::from_args(args)?;
    if let Err(why) = super::door::paths(f, &seat.root, imports.named()).await {
        return Ok(refused(why));
    }
    let allowed = allowed_files(f, svc, seat).await?;
    // the language servers answer before anything is written: one that does not answer changes nothing
    let by_server = match imports.prune {
        true => super::proof::prune(f, svc, seat, &allowed.files).await?,
        false => super::proof::Pruned::default(),
    };
    let mut done = svc
        .overlay_imports(seat, imports, f.parser_set(), allowed.files.clone())
        .await?;
    by_server.write(f, svc, seat, &mut done).await?;
    Ok(allowed.answer(done.text()))
}

async fn signature(
    f: &dyn Host,
    svc: &Service,
    seat: &Seat,
    args: &Value,
    shared: bool,
) -> villa::Result<WorkbenchAnswer> {
    let mut signature = super::signature::from_args(args)?;
    need_hash(&mut signature.def.lines, shared);
    if let Err(why) = super::door::paths(f, &seat.root, [signature.def.path.clone()]).await {
        return Ok(refused(why));
    }
    let allowed = allowed_files(f, svc, seat).await?;
    let files = allowed.files.clone();
    let seen = f.seen(seat.key.clone()).await?;
    // the resolver writes Rust alone; another language has its server's places and its grammar's lists
    if !signature.def.path.ends_with(".rs") {
        let done = super::proof::signature(f, svc, seat, &signature, &files, &seen).await?;
        return Ok(allowed.answer_of_server(done.text(), &signature.def.path));
    }
    let at = (&signature.def, signature.name.as_deref());
    let proven = super::proof::sites(f, svc, seat, at, &files, &seen).await?;
    let (proven, by) = proven.map_or((None, None), |(sites, by)| (Some(sites), Some(by)));
    let done = svc
        .overlay_signature(seat, signature, f.parser_set(), seen, files, proven)
        .await?;
    Ok(allowed.answer(done.text() + &proven_by(by)))
}

async fn move_item(
    f: &dyn Host,
    svc: &Service,
    seat: &Seat,
    args: &Value,
    shared: bool,
) -> villa::Result<WorkbenchAnswer> {
    let mut moving = super::moving::from_args(args)?;
    need_hash(&mut moving.def.lines, shared);
    let named = [moving.def.path.clone(), moving.to.clone()];
    if let Err(why) = super::door::paths(f, &seat.root, named).await {
        return Ok(refused(why));
    }
    let allowed = allowed_files(f, svc, seat).await?;
    let files = allowed.files.clone();
    let seen = f.seen(seat.key.clone()).await?;
    let at = (&moving.def, moving.name.as_deref());
    if !moving.def.path.ends_with(".rs") {
        let said = super::proof::move_composed(f, svc, seat, &moving, &files, &seen).await?;
        return Ok(allowed.answer_of_server(said, &moving.def.path));
    }
    let proven = super::proof::sites(f, svc, seat, at, &files, &seen).await?;
    let (proven, by) = proven.map_or((None, None), |(sites, by)| (Some(sites), Some(by)));
    let done = svc
        .overlay_move(seat, moving, f.parser_set(), seen, files, proven)
        .await?;
    Ok(allowed.answer(done.text() + &proven_by(by)))
}

async fn patch(
    f: &dyn Host,
    by: By,
    svc: &Service,
    seat: &Seat,
    args: &Value,
) -> villa::Result<WorkbenchAnswer> {
    let Some(text) = args.get("patch").and_then(Value::as_str) else {
        return Err(villa::Error::invalid("patch: the text of a patch"));
    };
    let patch = hefill::apply::Patch::read(text)?;
    // no text of a file that the door refuses is read, not even to find the patch's context in it
    if let Err(why) = super::door::paths(f, &seat.root, patch.paths()).await {
        return Ok(refused(why));
    }
    if by == By::Agent
        && let Err(why) = super::door::records(f, &seat.key, &seat.root, patch.paths()).await
    {
        return Ok(refused(why));
    }
    let unsaved = unsaved_within(f.editor_unsaved(&seat.root)).await?;
    let (out, changes) = svc.overlay_patch(seat, patch).await?;
    if let Some(made) = saman::lock(&seat.made).as_mut() {
        made.plain = plain_of(&out, &seat.checkout);
    }
    Ok(answer(&changes, out, &unsaved, &seat.checkout))
}

async fn outcomes(
    f: &dyn Host,
    by: By,
    svc: &Service,
    seat: &Seat,
    changes: Vec<Change>,
) -> villa::Result<WorkbenchAnswer> {
    // collected: an iterator that borrows the changes does not live across the awaits of the wire's future
    let paths: Vec<String> = changes
        .iter()
        .map(|c| super::target_path(&c.at).to_owned())
        .collect();
    if let Err(why) = super::door::paths(f, &seat.root, paths.clone()).await {
        return Ok(refused(why));
    }
    if by == By::Agent
        && let Err(why) = super::door::records(f, &seat.key, &seat.root, paths).await
    {
        return Ok(refused(why));
    }
    let unsaved = unsaved_within(f.editor_unsaved(&seat.root)).await?;
    // unsaved text counts as the file's text, and nothing is written under it
    if let Some((i, why)) = hefill::apply::on_unsaved(&changes, &unsaved.texts) {
        return Ok(refused(format!(
            "nothing of this call is written: correct the refused changes and send the whole call again\n{}. {why}",
            i + 1
        )));
    }
    let out = svc.overlay_edit(seat, changes.clone()).await?;
    if let Some(made) = saman::lock(&seat.made).as_mut() {
        made.plain = plain_of(&out, &seat.checkout);
    }
    Ok(answer(&changes, out, &unsaved, &seat.checkout))
}

/// The one line of the changes OUT that went in as they were asked: the proof of each new range, `PATH@A-B PROOF`, with
/// the lines that were replaced where their count is another one; none when one was refused, moved, or has lines that
/// the agent must see.
pub(super) fn plain_of(out: &[Outcome], checkout: &Checkout) -> Option<String> {
    let mut each: Vec<(String, Vec<String>)> = Vec::new();
    let mut cuts = false;
    for o in out {
        let Outcome::In {
            handle,
            moved: None,
            replaced: None,
            short,
            was,
            inside,
            ..
        } = o
        else {
            return None;
        };
        cuts |= inside;
        let said = match handle.end >= handle.start {
            true => checkout.short_line(Some(&handle.path), handle, *short),
            false => handle.path.clone(),
        };
        let was = was.map(|(a, b)| match a == b {
            true => a.to_string(),
            false => format!("{a}-{b}"),
        });
        match each.iter_mut().find(|(proof, _)| *proof == said) {
            Some((_, all)) => all.extend(was),
            None => each.push((said, was.into_iter().collect())),
        }
    }
    let each: Vec<String> = each
        .into_iter()
        .map(|(proof, was)| match was.is_empty() {
            true => proof,
            false => format!("{proof} (was {})", was.join(", ")),
        })
        .collect();
    let note = if cuts { hefill::apply::INSIDE } else { "" };
    (!each.is_empty()).then(|| format!("{}{note}", each.join(", ")))
}

/// The answer to CHANGES with their outcomes OUT: all of them went in, or the call is refused and none did.
fn answer(
    changes: &[Change],
    mut out: Vec<Outcome>,
    unsaved: &muninn::host::EditorTexts,
    checkout: &Checkout,
) -> WorkbenchAnswer {
    hefill::apply::name_unsaved(changes, &mut out, &unsaved.texts);
    let none = out.iter().any(|o| matches!(o, Outcome::Refused { .. }));
    let lines: Vec<String> = out
        .iter()
        .enumerate()
        .map(|(i, o)| match o {
            // its handle would be of lines that were not written
            Outcome::In { .. } if none => format!("{}. not made", i + 1),
            _ => format!("{}. {}", i + 1, o.line(checkout)),
        })
        .collect();
    let mut lines = lines.join("\n");
    if none {
        refused(format!(
            "nothing of this call is written: correct the refused changes and send the whole call again\n{lines}"
        ))
    } else {
        // the proof of each range that a text place was in, once, for the next change there
        let mut proofs: Vec<String> = Vec::new();
        for o in &out {
            if let Outcome::In {
                handle,
                places: Some(_),
                short,
                ..
            } = o
            {
                let proof = checkout.short_line(Some(&handle.path), handle, *short);
                if !proofs.contains(&proof) {
                    proofs.push(proof);
                }
            }
        }
        for proof in proofs {
            lines.push('\n');
            lines.push_str(&proof);
        }
        ok(lines)
    }
}

/// The files of a commit as an edit of the session's agent: the Work cockpit shows them and their lane gets its `touched`
/// links, as for `report_edit` (plan Task 12). A refusal of the records is logged: the files are on the disk already.
async fn report_edit(f: &dyn Host, seat: &Seat, files: &[String]) {
    // a commit during another agent's step is not that step's change (the review's list)
    let told = match f.operations().await {
        Ok(ops) => ops.hub_wrote(&seat.root, files.to_vec(), &seat.key).await,
        Err(e) => Err(e),
    };
    if let Err(e) = told {
        tracing::warn!(error = %e.message(), "a commit's files are not in the review's list");
    }
    let paths: Vec<String> = files
        .iter()
        .map(|f| seat.root.join(f).to_string_lossy().into_owned())
        .collect();
    let p = match serde_json::from_value(serde_json::json!({
        "paths": paths, "tool": "write", "agent": seat.key,
    })) {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!(error = %e, "a commit's files were not reported");
            return;
        }
    };
    let caller = Caller {
        class: runstav::registry::Class::User,
        sid: None,
        job: None,
        conn_id: 0,
    };
    if let Err(e) = stjorn::records::edited(f, &caller, p).await {
        tracing::warn!(error = %e.message, "a commit's files were not reported");
    }
}

async fn commit(
    f: &dyn Host,
    by: By,
    svc: &Service,
    seat: &Seat,
    args: &Value,
) -> villa::Result<WorkbenchAnswer> {
    commit_of(f, by, svc, seat, args)
        .await
        .map(|(answer, _)| answer)
}

/// [`commit`], with whether a refusal left files on the disk, or can have left them.
async fn commit_of(
    f: &dyn Host,
    by: By,
    svc: &Service,
    seat: &Seat,
    args: &Value,
) -> villa::Result<(WorkbenchAnswer, bool)> {
    let Some(token) = args.get("token").and_then(Value::as_str) else {
        return Err(villa::Error::invalid(
            "token: the token that `tx check` gave",
        ));
    };
    let message = args
        .get("message")
        .and_then(Value::as_str)
        .map(str::to_owned);
    // the files that this commit writes are the ones the token's check saw
    let files = match svc.overlay_token_files(seat, token).await? {
        Ok(files) => files,
        Err(why) => {
            return Ok((not_committed(svc, seat, why).await?, false));
        }
    };
    if let Some(mut said) = paths_of(args)? {
        said.sort();
        said.dedup();
        if said != files {
            return Ok((
                refused(format!(
                    "nothing is written: this token is of the files {}, and commit writes what check saw; run tx check with these paths",
                    files.join(", ")
                )),
                false,
            ));
        }
    }
    // at the door again (the deny list may have changed), then the user's matrix
    if let Err(why) = door_of_files(f, svc, seat, Some(&files)).await {
        return Ok((refused(format!("nothing is written: {why}")), false));
    }
    let unsaved = unsaved_within(f.editor_unsaved(&seat.root)).await?;
    if by == By::Agent {
        // at the door again: a grant may be gone, or the setting new
        if let Err(why) = super::door::records(f, &seat.key, &seat.root, files.clone()).await {
            return Ok((refused(format!("nothing is written: {why}")), false));
        }
        if let Err(why) = svc.overlay_ready(seat, token, &unsaved).await? {
            return Ok((not_committed(svc, seat, why).await?, false));
        }
        if let Err(why) =
            super::door::commit(f, &seat.key, &seat.root, &files, message.as_deref(), token).await
        {
            return Ok((refused(format!("nothing is written: {why}")), false));
        }
    }
    let git_commit = message.map(|m| (m, f.shell_env().clone()));
    Ok(
        match svc
            .overlay_commit(
                seat,
                token.to_owned(),
                git_commit,
                unsaved_within(f.editor_unsaved(&seat.root)),
                |files| super::door::paths(f, &seat.root, files),
            )
            .await?
        {
            Ok(done) => {
                report_edit(f, seat, &done.files).await;
                let git = match &done.git {
                    GitDone::Made(c) => format!("; git commit {c}"),
                    GitDone::NotAsked => String::new(),
                    other => format!("; {other}"),
                };
                let notice = done.notice.map(|n| format!(". {n}")).unwrap_or_default();
                let stayed = if done.stayed.is_empty() {
                    String::new()
                } else {
                    format!(
                        ". These changed while the commit ran and stay in the overlay: {}",
                        done.stayed.join(", ")
                    )
                };
                let said = ok(format!(
                    "committed {} files{git}{stayed}{notice}",
                    done.files.len()
                ));
                (said, true)
            }
            // the files are on the disk: they are reported as an edit, and the answer says that they are not committed
            Err(why @ Refusal::GitFailed { .. }) => {
                if let Refusal::GitFailed { files, .. } = &why {
                    report_edit(f, seat, files).await;
                }
                (refused(refusal_words(&why, true, "", &[])), true)
            }
            // the files are or can be on the disk: they are reported as an edit, and the answer names them
            Err(why @ (Refusal::Unsure { .. } | Refusal::NotRecorded { .. })) => {
                if let Refusal::Unsure { files, .. } | Refusal::NotRecorded { files, .. } = &why {
                    report_edit(f, seat, files).await;
                }
                (refused(refusal_words(&why, true, "", &[])), true)
            }
            Err(why) => {
                // the files that were written before another one failed are edits all the same
                let mut on_disk = false;
                if let Refusal::NotWritten { written, .. } = &why {
                    on_disk = !written.is_empty();
                    report_edit(f, seat, written).await;
                }
                (not_committed(svc, seat, why).await?, on_disk)
            }
        },
    )
}

/// The answer to a commit that wrote nothing, or not all.
async fn not_committed(svc: &Service, seat: &Seat, why: Refusal) -> villa::Result<WorkbenchAnswer> {
    let held = svc.overlay_files(seat).await?;
    let kept = !held.is_empty();
    // files that are written and that the store could not take off the overlay
    let still: Vec<String> = match &why {
        Refusal::NotWritten { written, .. } => held
            .iter()
            .map(|c| c.path.clone())
            .filter(|p| written.contains(p))
            .collect(),
        _ => Vec::new(),
    };
    // the same words as `check`: a rebase helps only where the changes merge
    let way = match &why {
        Refusal::DiskDiffers { files } if kept => svc.overlay_way_on(seat, files).await?.join(". "),
        _ => String::new(),
    };
    Ok(refused(refusal_words(&why, kept, &way, &still)))
}

/// What the answer says for WHY: what is on the disk, what the overlay holds (KEPT: it still holds files) and the step
/// that goes on. DISK_WAY is that step for a disk that differs, STILL the written files that the overlay still holds.
fn refusal_words(why: &Refusal, kept: bool, disk_way: &str, still: &[String]) -> String {
    let way = match why {
        Refusal::Denied(why) => return format!("nothing is written: {why}. Your overlay is kept."),
        // these files are written: they left the overlay, so no `tx check` sees them
        Refusal::GitFailed { files, why } => {
            return format!(
                "these files are written to the disk and are NOT committed: {}. They left the overlay: commit them with \
                 git. `tx check` with `paths` again only for a file that stayed in the overlay, as one that changed during \
                 the commit does. git said: {why}",
                files.join(", ")
            );
        }
        // the files are or can be on the disk
        Refusal::Unsure { .. } | Refusal::NotRecorded { .. } => {
            return format!(
                "{why}. The overlay can still hold these files: compare the disk, then `tx check` or `tx discard`, each \
                 with `paths` of your own files."
            );
        }
        Refusal::NotWritten { .. } if !still.is_empty() => {
            return format!(
                "nothing is committed: {why}. The hub could not take the written files off your overlay: commit them \
                 with git, then `tx discard` with `paths` {} so that no later commit writes over them.",
                serde_json::json!(still)
            );
        }
        Refusal::NotWritten { written, .. } if !written.is_empty() => {
            let rest = if kept {
                "`tx check` again for the files that were not written, which your overlay still holds. Give it `paths`: \
                 your own files."
            } else {
                "The overlay is empty."
            };
            return format!(
                "nothing is committed: {why}. The written files left the overlay: commit them with git. {rest}"
            );
        }
        _ if !kept => return format!("nothing is committed: {why}. The overlay is empty."),
        Refusal::DiskDiffers { .. } => disk_way,
        // its own words say the check
        Refusal::StaleToken => "",
        Refusal::Running => "Wait for it to end: `tx status` shows when.",
        Refusal::Unsaved { .. } | Refusal::NotKnown { .. } | Refusal::NotWritten { .. } => {
            "Then `tx check` again. Give it `paths`: your own files."
        }
    };
    let said = format!("nothing is committed: {why}. Your overlay is kept. {way}");
    said.trim_end().to_owned()
}

/// [`super::door::paths`] of the files that the overlay of SEAT holds, or of the ones of ONLY among them.
async fn door_of_files(
    f: &dyn Host,
    svc: &Service,
    seat: &Seat,
    only: Option<&[String]>,
) -> Result<(), String> {
    let files = svc.overlay_files(seat).await.map_err(|e| e.to_string())?;
    let paths = files
        .into_iter()
        .map(|c| c.path)
        .filter(|p| only.is_none_or(|only| only.contains(p)));
    super::door::paths(f, &seat.root, paths).await
}

/// `paths` of a `tx` call: the files of the overlay it is about.
fn paths_of(args: &Value) -> villa::Result<Option<Vec<String>>> {
    match args.get("paths") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => serde_json::from_value(v.clone())
            .map(Some)
            .map_err(|_| villa::Error::invalid("paths: a list of the overlay's files")),
    }
}

async fn status(svc: &Service, seat: &Seat) -> villa::Result<WorkbenchAnswer> {
    let state = svc.overlay_state(seat).await?;
    let files = svc.overlay_files(seat).await?;
    let mut out = format!("overlay: {}\n", state.word());
    if let OverlayState::Diverged { files, .. } = &state {
        out.push_str(&format!(
            "the disk changed: {} (`tx check` with `paths` of your own files says the next step)\n",
            files.join(", ")
        ));
    }
    for c in &files {
        out.push_str(&format!("- {}\n", c.path));
    }
    Ok(ok(out))
}

#[cfg(test)]
mod tests;

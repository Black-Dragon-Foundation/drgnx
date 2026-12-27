//! Which checkout an outside agent's `change`, `tx` and `code` calls are about (docs/guide/workbench.md, "Worktrees"),
//! and the answer to `agents/can-answer`.
//!
//! - `change` and `tx` take `worktree` as `code` does; there is one overlay for each session and checkout.
//! - A handle of a linked worktree ends in `~TAG`. A handle of one checkout is refused in a call for another, and so is a
//!   path that lies in another checkout: the same relative path is never written in another tree.
//! - An agent whose project has no binding is refused at its first `change`, not at `tx commit`.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use hefill::handle::Checkout;
use laekr::overlay::serve::{By, Call};
use muninn::index::{AnswerOp as Question, CanAnswer as Asked};
use runstav::methods::workbench::{
    AnswerOp, CanAnswer, CanAnswerParams, WorkbenchAnswer, WorkbenchParams,
};
use runstav::wire::{Error, ErrorCode};
use serde_json::Value;
use stjorn::host::Host as _;

use crate::front::Front;

/// The checkout that holds AT: the git top level of the nearest folder that exists.
async fn top_of(f: &Front, at: &Path) -> Option<PathBuf> {
    let mut dir = at.to_path_buf();
    loop {
        let asked = dir.clone();
        let is_dir = crate::clock::blocking(move |b| eitri::fs::is_dir(b, &asked))
            .await
            .unwrap_or(false);
        if is_dir {
            break;
        }
        if !dir.pop() {
            return None;
        }
    }
    let top = f.tools.git().get(&dir).await.top?;
    Some(real(Path::new(&top)).await)
}

/// P with the links of the part that exists followed; P as it is where nothing can be resolved.
async fn real(p: &Path) -> PathBuf {
    let asked = p.to_path_buf();
    crate::clock::blocking(move |b| {
        let mut there = asked.as_path();
        loop {
            if let Ok(found) = eitri::fs::canonicalize(b, there) {
                return match asked.strip_prefix(there) {
                    Ok(rest) if !rest.as_os_str().is_empty() => found.join(rest),
                    _ => found,
                };
            }
            match there.parent() {
                Some(up) => there = up,
                None => return asked.clone(),
            }
        }
    })
    .await
    .unwrap_or_else(|_| p.to_path_buf())
}

/// The checkout that a call for PATH is of, for the handles of its answer. Refused, with why, when git cannot say: a
/// linked worktree is never taken for a main checkout.
pub(crate) async fn checkout_of(path: &Path) -> Result<Checkout, String> {
    let found = crate::search_mcp::code_root_found(path.to_path_buf()).await;
    checkout_from(path, &found).await
}

/// [`checkout_of`] PATH, when git answered FOUND about it already.
pub(crate) async fn checkout_from(path: &Path, found: &Found) -> Result<Checkout, String> {
    match found {
        Ok((_, Some(_))) => {
            let real = real(path).await;
            Ok(Checkout::linked(hefill::handle::checkout_tag(
                &real.to_string_lossy(),
            )))
        }
        Ok((_, None)) => Ok(Checkout::main()),
        Err(no) if in_git(path).await => {
            let again = if no.lasting { "" } else { ": call again" };
            Err(format!(
                "{}: git cannot say which checkout this is, so no handle of it is taken or given: {}{again}",
                path.display(),
                no.why
            ))
        }
        Err(_) => Ok(Checkout::main()),
    }
}

/// What git said about a folder ([`crate::search_mcp::code_root_found`]).
pub(crate) type Found = Result<(PathBuf, Option<String>), crate::search_mcp::NoCheckout>;

/// A `worktree` that is null is no `worktree`: taken out of ARGS before `code`, `change` or `tx` looks at it.
pub(crate) fn no_null_worktree(args: &mut Value) {
    if let Some(o) = args.as_object_mut()
        && o.get("worktree").is_some_and(Value::is_null)
    {
        o.remove("worktree");
    }
}

/// Whether PATH is a folder under one that has a `.git`.
async fn in_git(path: &Path) -> bool {
    let path = path.to_path_buf();
    crate::clock::blocking(move |b| {
        path.is_absolute()
            && eitri::fs::is_dir(b, &path)
            && path
                .ancestors()
                .any(|up| eitri::fs::present(b, &up.join(".git")))
    })
    .await
    .unwrap_or(true)
}

/// The keys of the arguments of `code`, `change` and `tx` that hold a handle or a place: one, or a list of them. A
/// change of `changes` has its own `handle`. A new argument is sorted here or in the list of those that hold none
/// (`workbench::tests`).
pub(super) const PLACE_KEYS: [&str; 5] = ["handle", "handles", "def", "include", "skip"];

/// HANDLE, which a call for the checkout tagged CALL names, without its tag: refused when it is of another checkout.
fn take_handle(handle: &mut Value, call: Option<&str>) -> Result<(), String> {
    let Some(text) = handle.as_str() else {
        return Ok(());
    };
    let (plain, tag) = hefill::handle::untagged(text);
    match (tag, call) {
        (Some(tag), Some(call)) if tag == call => {}
        (Some(_), _) => {
            return Err(format!(
                "{text}: a handle of another worktree: pass the `worktree` that the `code` call which gave it had"
            ));
        }
        (None, Some(_)) if hefill::handle::is_proven(plain) => {
            return Err(format!(
                "{text}: a handle of the base checkout, and this call is for a worktree: read the file with that \
                 `worktree` first"
            ));
        }
        (None, _) => {}
    }
    *handle = Value::String(plain.to_owned());
    Ok(())
}

/// Takes the tag off every handle and place of ARGS, for a call for the checkout tagged CALL.
pub(super) fn take_handles(args: &mut Value, call: Option<&str>) -> Result<(), String> {
    if let Some(changes) = args.get_mut("changes").and_then(Value::as_array_mut) {
        for change in changes {
            if let Some(handle) = change.get_mut("handle")
                // what is no handle is refused further on, in the words that the caller gave
                && handle.as_str().is_none_or(|text| {
                    hefill::handle::Handle::parse(hefill::handle::untagged(text).0).is_some()
                })
            {
                take_handle(handle, call)?;
            }
        }
    }
    for key in PLACE_KEYS {
        match args.get_mut(key) {
            Some(Value::Array(list)) => {
                for handle in list {
                    take_handle(handle, call)?;
                }
            }
            Some(handle) => take_handle(handle, call)?,
            None => {}
        }
    }
    Ok(())
}

/// The arguments of `code` that hold a handle or a place. Its `include` is a list of globs.
pub(super) const CODE_PLACE_KEYS: [&str; 1] = ["handle"];

/// Takes the tag off the handle of a `code` call of SESSION for the checkout AT, at the path ASKED. A read changes
/// nothing: a handle of the base checkout is taken too, when its proof fits the text that the worktree has.
pub(crate) async fn code_args(
    f: &Arc<Front>,
    session: Option<&str>,
    args: &mut Value,
    asked: &Path,
    at: &Checkout,
) -> Result<(), String> {
    for key in CODE_PLACE_KEYS {
        let Some(handle) = args.get_mut(key) else {
            continue;
        };
        if let Err(why) = take_handle(handle, at.tag()) {
            let fits = match handle.as_str() {
                Some(text) => crate::front::index::fits(f, session, asked, text).await,
                None => false,
            };
            if !fits {
                return Err(why);
            }
        }
    }
    Ok(())
}

/// Takes the tag off the handle of a `code` call whose checkout git cannot name: a read shows only text that the
/// handle's proof names.
pub(crate) fn untag_code(args: &mut Value) {
    for key in CODE_PLACE_KEYS {
        if let Some(handle) = args.get_mut(key)
            && let Some(text) = handle.as_str()
        {
            *handle = Value::String(hefill::handle::untagged(text).0.to_owned());
        }
    }
}

/// The user's call of `change/*` or `tx/*` (FAMILY, OP): the tags of its handles are compared with the checkout of its
/// `root` and taken off, and the answer's handles are of that checkout.
pub(crate) async fn user_call(
    f: &Front,
    family: &str,
    op: &str,
    p: WorkbenchParams,
) -> Result<WorkbenchAnswer, Error> {
    let refused = |text: String| WorkbenchAnswer {
        text,
        refused: true,
    };
    let root = PathBuf::from(&p.root);
    let top = top_of(f, &root).await.unwrap_or(root);
    let checkout = match checkout_of(&top).await {
        Ok(checkout) => checkout,
        Err(why) => return Ok(refused(why)),
    };
    let unread = |e: serde_json::Error| Error::new(ErrorCode::Internal, e.to_string());
    let mut args = serde_json::to_value(p).map_err(unread)?;
    if let Err(why) = take_handles(&mut args, checkout.tag()) {
        return Ok(refused(why));
    }
    let p = serde_json::from_value(args).map_err(unread)?;
    laekr::overlay::serve::wire(f, family, op, p, checkout).await
}

/// The paths that the arguments of a `change` name.
fn paths_of(args: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for list in ["changes", "add", "remove"] {
        for item in args[list].as_array().into_iter().flatten() {
            out.extend(item["path"].as_str().map(str::to_owned));
        }
    }
    // a place is `PATH:LINES`
    let before_lines = |s: &str| s.split(':').next().unwrap_or_default().to_owned();
    let listed = ["handles", "include", "skip"]
        .iter()
        .flat_map(|list| args[*list].as_array().into_iter().flatten());
    for item in listed.chain(args.get("def")) {
        let text = item.as_str().filter(|s| !s.starts_with("H:"));
        out.extend(text.map(before_lines));
    }
    out.extend(args["to"].as_str().map(str::to_owned));
    out
}

/// Refuses a path of ARGS that lies in a checkout other than OWN, the one the call writes: AGENT is the checkout that a
/// call without `worktree` writes.
async fn one_checkout(
    f: &Arc<Front>,
    own: &Path,
    agent: &Path,
    args: &Value,
) -> Result<(), String> {
    for path in paths_of(args) {
        let asked = Path::new(&path);
        if asked.components().any(|c| c == Component::ParentDir) {
            continue;
        }
        let full = real(&own.join(asked)).await;
        let Some(top) = top_of(f, &full).await else {
            continue;
        };
        if top == own {
            continue;
        }
        let rel = full.strip_prefix(&top).unwrap_or(&full).display();
        let how = if top == agent {
            format!("leave `worktree` out and pass the path {rel}")
        } else {
            format!(
                "pass \"worktree\": \"{}\" and the path {rel}",
                top.display()
            )
        };
        return Err(format!(
            "{path} is in another checkout, {}: {how}. Nothing is changed",
            top.display()
        ));
    }
    Ok(())
}

/// Refuses an outside agent with no binding for its project, with the command that makes one. The other reasons for
/// which a commit refuses (the bridge's folder) stay `tx commit`'s.
async fn bound(f: &Arc<Front>, sid: &str) -> Result<(), String> {
    if !stjorn::outside::is_ext(sid) {
        return Ok(());
    }
    let Err(e) = stjorn::outside::actor_for(&**f, sid).await else {
        return Ok(());
    };
    match f.outside().get(sid) {
        Some(a) if e.message == stjorn::outside::NOT_BOUND => Err(format!(
            "{} in this project, so `tx commit` would refuse: the user runs `drgnx outside bind --kind {} --root {} \
             --role worker`",
            e.message,
            a.kind,
            a.root.display()
        )),
        _ => Ok(()),
    }
}

/// The search context of an agent that works in HOME, to judge a `worktree` as `code` does.
async fn context_of(f: &Arc<Front>, home: PathBuf) -> crate::search_mcp::SearchCtx {
    let (root, _) = crate::search_mcp::code_root(home.clone()).await;
    crate::search_mcp::SearchCtx {
        root,
        home: Some(home),
        backend: Arc::new(crate::search_mcp::HubBackend(Arc::downgrade(f))),
        handles: None,
        session: None,
    }
}

/// An agent's call of TOOL's OP, in the folder HOME: the checkout its `worktree` names, else the one of HOME.
pub(crate) async fn agent_call(
    f: &Arc<Front>,
    home: PathBuf,
    session: Option<String>,
    tool: &str,
    op: &str,
    mut args: Value,
) -> runstav::methods::workbench::WorkbenchAnswer {
    let refused = |text: String| runstav::methods::workbench::WorkbenchAnswer {
        text,
        refused: true,
    };
    let writes = tool == "change" || matches!(op, "check" | "commit");
    if writes
        && let Some(sid) = &session
        && let Err(why) = bound(f, sid).await
    {
        return refused(why);
    }
    no_null_worktree(&mut args);
    let worktree = args.as_object_mut().and_then(|o| o.remove("worktree"));
    let agent = top_of(f, &home).await.unwrap_or_else(|| home.clone());
    let root = match worktree {
        None => agent.clone(),
        Some(Value::String(w)) => {
            let ctx = context_of(f, home).await;
            match crate::search_mcp::checkout_of_worktree(&ctx, &w).await {
                Ok(found) => real(&found).await,
                Err(why) => return refused(why.to_string()),
            }
        }
        Some(_) => return refused("args.worktree: a text".to_owned()),
    };
    let checkout = match checkout_of(&root).await {
        Ok(checkout) => checkout,
        Err(why) => return refused(why),
    };
    if tool == "change" {
        if let Err(why) = one_checkout(f, &root, &agent, &args).await {
            return refused(why);
        }
        if let Err(why) = take_handles(&mut args, checkout.tag()) {
            return refused(why);
        }
    }
    let call = Call {
        root,
        checkout,
        session,
        tool,
        op,
        args,
    };
    laekr::overlay::serve::serve(&**f, By::Agent, call).await
}

/// The checkout that PATHS (absolute) are all in, and each of them relative to it.
async fn in_checkout(f: &Arc<Front>, paths: &[String]) -> Result<(PathBuf, Vec<String>), String> {
    let mut root: Option<PathBuf> = None;
    let mut rels = Vec::new();
    for path in paths {
        let full = real(Path::new(path)).await;
        let top = top_of(f, &full).await.ok_or("the file is in no checkout")?;
        if root.as_ref().is_some_and(|r| *r != top) {
            return Err("the files are in two checkouts".to_owned());
        }
        let rel = full
            .strip_prefix(&top)
            .map_err(|_| "the file is outside its checkout")?;
        rels.push(rel.to_string_lossy().into_owned());
        root = Some(top);
    }
    Ok((root.ok_or("no file is named")?, rels))
}

/// Whether the `code` question of P has a complete answer now: the search judges it
/// ([`muninn::index::Index::can_answer`]).
async fn can_read(f: &Arc<Front>, op: Question, p: &CanAnswerParams) -> Result<CanAnswer, String> {
    let (root, paths) = in_checkout(f, &p.paths).await?;
    // the checkout itself among the paths asks about the whole tree
    let asked = if paths.iter().any(String::is_empty) {
        Vec::new()
    } else {
        paths.clone()
    };
    let q = Asked {
        root,
        op,
        paths: asked,
        names: p.names.clone(),
    };
    f.search.index().can_answer(q).await?;
    Ok(CanAnswer {
        answers: true,
        reason: None,
        worktree: None,
        paths,
    })
}

/// Whether `change` and `tx commit` reach the files of P for the agent of P: the answer names the `worktree` and the
/// paths to pass.
async fn can_edit(f: &Arc<Front>, p: &CanAnswerParams) -> Result<CanAnswer, String> {
    let agent = f
        .outside()
        .of_process(&p.kind, &p.pids)
        .ok_or("no drgnx server of this agent is attached")?;
    bound(f, &agent.id).await?;
    stjorn::outside::actor_for(&**f, &agent.id)
        .await
        .map_err(|e| e.message)?;
    let home = top_of(f, &agent.home)
        .await
        .ok_or("the agent works in no checkout")?;
    let (root, paths) = in_checkout(f, &p.paths).await?;
    let worktree = if root == home {
        None
    } else {
        let ctx = context_of(f, agent.home.clone()).await;
        let named = root.to_string_lossy().into_owned();
        crate::search_mcp::checkout_of_worktree(&ctx, &named)
            .await
            .map_err(|e| e.to_string())?;
        Some(named)
    };
    laekr::overlay::serve::writable(&**f, &root, paths.clone())
        .await
        .map_err(|e| e.to_string())?;
    Ok(CanAnswer {
        answers: true,
        reason: None,
        worktree,
        paths,
    })
}

/// `agents/can-answer`: an edit is judged here, a `code` question by the search.
pub async fn can_answer(f: &Front, p: CanAnswerParams) -> Result<CanAnswer, Error> {
    let found = match f.mcp.front_handle().and_then(|w| w.upgrade()) {
        None => Err("the hub is starting".to_owned()),
        Some(front) => match p.op {
            AnswerOp::Edit => can_edit(&front, &p).await,
            AnswerOp::Read => can_read(&front, Question::Read, &p).await,
            AnswerOp::Symbols => can_read(&front, Question::Symbols, &p).await,
            AnswerOp::Usages => can_read(&front, Question::Usages, &p).await,
            AnswerOp::Outline => can_read(&front, Question::Outline, &p).await,
            AnswerOp::Search => can_read(&front, Question::Search, &p).await,
        },
    };
    // a hook that gave up on this answer asks again from now on
    if !p.session.is_empty() {
        let session = p.session.clone();
        let taken = crate::clock::blocking(move |b| {
            let state = runstav::paths::state_dir(&runstav::paths::Env::process());
            kvedja::agents_kit::late::answered(b, &state, &session)
        });
        match taken.await {
            Ok(taken) => {
                annall::done(taken, "the hook's late mark");
            }
            Err(e) => annall::err_line(&format!("drgnx: the hook's late mark: {e}")),
        }
    }
    Ok(found.unwrap_or_else(|why| CanAnswer {
        reason: Some(why),
        ..CanAnswer::default()
    }))
}

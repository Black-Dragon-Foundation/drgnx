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

/// The checkout that holds AT, for a call that goes on: git says it where its files do not show it (a `.git` that is a
/// link, a `core.worktree`).
async fn top_of(f: &Front, at: &Path) -> Option<PathBuf> {
    if let Some(top) = known_top(at).await {
        return Some(top);
    }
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

/// The checkout that holds AT, from git's own files alone: a question before a tool call runs no git, and what the files
/// do not show is not known, so the hook allows.
async fn known_top(at: &Path) -> Option<PathBuf> {
    let at = at.to_path_buf();
    crate::clock::blocking(move |b| muninn::search::checkout::place(b, &at).map(|p| p.top))
        .await
        .ok()
        .flatten()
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
pub(crate) async fn checkout_of(path: &Path) -> Result<Checkout, Unknown> {
    let found = crate::search_mcp::code_root_found(path.to_path_buf()).await;
    checkout_from(path, &found).await
}

/// [`checkout_of`] PATH, when git answered FOUND about it already. The tag is of the top of the checkout that git names,
/// so that each folder of one checkout gives the same handles.
pub(crate) async fn checkout_from(path: &Path, found: &Found) -> Result<Checkout, Unknown> {
    match found {
        Ok((_, Some(top))) => {
            let top = real(Path::new(top)).await;
            Ok(Checkout::linked(hefill::handle::checkout_tag(
                &top.to_string_lossy(),
            )))
        }
        Ok((_, None)) => Ok(Checkout::main()),
        Err(no) if in_git(path).await => {
            let again = if no.lasting { "" } else { ": call again" };
            Err(Unknown {
                why: format!(
                    "{}: git cannot say which checkout this is, so no handle of it is taken or given: {}{again}",
                    path.display(),
                    no.why
                ),
                lasting: no.lasting,
            })
        }
        Err(_) => Ok(Checkout::main()),
    }
}

/// Why the checkout of a call is not known.
#[derive(Debug)]
pub(crate) struct Unknown {
    pub why: String,
    /// The same call gets the same answer until the user changes something.
    pub lasting: bool,
}

/// The checkout of TOOL's OP when git answered CHECKOUT. Where git fails for a lasting reason, `tx status` and
/// `tx discard` still go through, so that an overlay made before is seen and dropped: they take no handle and give none,
/// so the checkout that they get is in no answer.
fn checkout_for_op(
    checkout: Result<Checkout, Unknown>,
    tool: &str,
    op: &str,
) -> Result<Checkout, String> {
    match checkout {
        Err(no) if no.lasting && tool == "tx" && matches!(op, "status" | "discard") => {
            Ok(Checkout::main())
        }
        other => other.map_err(|no| no.why),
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
                .any(|up| eitri::fs::present(b, up.join(".git")))
    })
    .await
    .unwrap_or(true)
}

/// The keys of the arguments of `code`, `change` and `tx` that hold a handle or a place: one, or a list of them. A
/// change of `changes` has its own `handle`. A new argument is sorted here or in the list of those that hold none
/// (`workbench::tests`).
pub(super) const PLACE_KEYS: [&str; 5] = ["handle", "handles", "def", "include", "skip"];

/// HANDLE, which a call by BY for the checkout tagged CALL names, without its tag: refused when it is of another
/// checkout, with the step that BY takes. A short proof holds its checkout: it is taken out with CALL's, so that a proof
/// of another checkout names no lines.
fn take_handle(handle: &mut Value, call: Option<&str>, by: By) -> Result<(), String> {
    let Some(text) = handle.as_str() else {
        return Ok(());
    };
    // the form that only this function writes
    if text.contains(" =") {
        return Err(format!("{text}: not a proof that an answer gave"));
    }
    if let Some(opened) = checkout_tagged(call).unsalt(text) {
        *handle = Value::String(opened);
        return Ok(());
    }
    let (plain, tag) = hefill::handle::untagged(text);
    match (tag, call) {
        (Some(tag), Some(call)) if tag == call => {}
        (Some(_), _) => {
            let way = match by {
                By::Agent => "pass the `worktree` that the `code` call which gave it had",
                By::User => "give its folder as `--root`",
            };
            return Err(format!("{text}: a handle of another worktree: {way}"));
        }
        (None, Some(_)) if hefill::handle::is_proven(plain) => {
            return Err(match by {
                By::Agent => format!(
                    "{text}: a handle of the base checkout, and this call is for a worktree: read the file with that \
                     `worktree` first"
                ),
                By::User => format!(
                    "{text}: a handle of the main checkout, and `--root` is a linked worktree: give the `--root` that \
                     the handle came from, or name the place by its path and lines"
                ),
            });
        }
        (None, _) => {}
    }
    *handle = Value::String(plain.to_owned());
    Ok(())
}

/// Whether each change of a `change` OP with ARGS carries a proof of the lines that it changes. A new file, a line
/// named by its number alone, a text of a patch or of a file list carry none: they apply in any checkout.
pub(super) fn proven(op: &str, args: &Value) -> bool {
    let proof = |v: &Value| {
        v.as_str().is_some_and(|text| {
            hefill::handle::is_proven(hefill::handle::untagged(text).0)
                || Checkout::main().unsalt(text).is_some()
        })
    };
    match op {
        "edit" => args["changes"].as_array().is_some_and(|all| {
            !all.is_empty() && all.iter().all(|c| proof(&c["at"]) || proof(&c["handle"]))
        }),
        "replace" => args["handles"]
            .as_array()
            .is_some_and(|all| !all.is_empty() && all.iter().all(proof)),
        // the definition is what these change, with its uses in the same checkout
        "rename" | "signature" | "move" => proof(&args["def"]),
        _ => false,
    }
}

/// The name of the main checkout and the names of the linked ones of the repository that a write of PATHS from OWN is
/// about: the first one that is not OWN's, a nested one, else OWN's. None for one checkout; an error where git's own
/// files do not say.
pub(super) async fn checkouts_of(
    own: PathBuf,
    paths: Vec<String>,
) -> Result<Option<(String, Vec<String>)>, ()> {
    crate::clock::blocking(move |b| {
        use muninn::search::checkout::{in_repository, place};
        let of_own = place(b, &own);
        let nested = paths.iter().find_map(|p| {
            place(b, &own.join(p))
                .filter(|at| of_own.as_ref().is_some_and(|o| o.common != at.common))
        });
        let Some(at) = nested.or(of_own) else {
            return match in_repository(b, &own) {
                true => Err(()),
                false => Ok(None),
            };
        };
        let list = at.common.join("worktrees");
        if eitri::fs::is_dir(b, &list) && eitri::fs::read_dir(b, &list).is_err() {
            return Err(());
        }
        let name = |p: &Path| {
            p.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        };
        // a worktree whose folder was removed by hand is no checkout
        let linked: Vec<String> = kvedja::agents_kit::hook::worktrees_of(b, &at.main)
            .iter()
            .filter(|p| eitri::fs::is_dir(b, p))
            .map(|p| name(p))
            .collect();
        Ok((!linked.is_empty()).then(|| (name(&at.main), linked)))
    })
    .await
    .unwrap_or(Err(()))
}
/// A flat `change op=edit`, the keys of one change beside `commit`, as the list form with that one change; it is
/// written at once, `commit: false` keeps it in the overlay. Any other call stays as it is.
pub(super) fn one_edit(tool: &str, op: &str, args: &mut Value) {
    if tool != "change" || op != "edit" {
        return;
    }
    let Some(map) = args.as_object_mut() else {
        return;
    };
    let flat = !map.contains_key("changes")
        && ["at", "handle", "path"]
            .iter()
            .any(|k| map.contains_key(*k));
    if !flat {
        return;
    }
    let mut change = std::mem::take(map);
    for key in ["commit", "message", "token"] {
        if let Some(v) = change.remove(key) {
            map.insert(key.to_owned(), v);
        }
    }
    map.entry("commit").or_insert(Value::Bool(true));
    map.insert(
        "changes".to_owned(),
        Value::Array(vec![Value::Object(change)]),
    );
}

/// Takes the tag off every handle and place of ARGS, for a call for the checkout tagged CALL.
pub(super) fn take_handles(args: &mut Value, call: Option<&str>, by: By) -> Result<(), String> {
    if let Some(changes) = args.get_mut("changes").and_then(Value::as_array_mut) {
        for change in changes {
            for key in ["handle", "at"] {
                if let Some(handle) = change.get_mut(key)
                    // what is no handle is refused further on, in the words that the caller gave
                    && handle.as_str().is_none_or(|text| {
                        hefill::handle::Handle::parse(hefill::handle::untagged(text).0).is_some()
                    })
                {
                    take_handle(handle, call, by)?;
                }
            }
        }
    }
    for key in PLACE_KEYS {
        match args.get_mut(key) {
            Some(Value::Array(list)) => {
                for handle in list {
                    take_handle(handle, call, by)?;
                }
            }
            Some(handle) => take_handle(handle, call, by)?,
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
        if let Some(text) = handle.as_str()
            && let Some(opened) = at.unsalt(text)
        {
            // of this checkout, else of the base checkout where this one has the same text
            let base = Checkout::main().unsalt(text).unwrap_or_default();
            let fitting = match crate::front::index::fits(f, session, asked, &opened).await {
                true => opened,
                false if crate::front::index::fits(f, session, asked, &base).await => base,
                false => {
                    return Err(format!(
                        "{text}: this proof does not name the text of these lines in this checkout: pass the \
                         `worktree` of the read that gave it, or read by `path` again"
                    ));
                }
            };
            *handle = Value::String(fitting);
            continue;
        }
        if let Err(why) = take_handle(handle, at.tag(), By::Agent) {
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

/// Takes the tag off the handle of a `code` call of SESSION at the path ASKED whose checkout git cannot name, and
/// refuses one whose proof does not name the text of its lines there: a read shows only text that the handle's proof
/// names.
pub(crate) async fn untag_code(
    f: &Front,
    session: Option<&str>,
    args: &mut Value,
    asked: &Path,
) -> Result<(), String> {
    for key in CODE_PLACE_KEYS {
        let Some(handle) = args.get_mut(key) else {
            continue;
        };
        let Some(text) = handle.as_str() else {
            continue;
        };
        let plain = hefill::handle::untagged(text).0.to_owned();
        // what is no handle is refused by the read, in its own words
        if hefill::handle::Handle::parse(&plain).is_some()
            && !crate::front::index::fits(f, session, asked, &plain).await
        {
            return Err(format!(
                "{text}: this handle does not name the text of these lines now: read the file by `path` again"
            ));
        }
        *handle = Value::String(plain);
    }
    Ok(())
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
    let top = match top_of(f, &root).await {
        Some(top) => top,
        // a relative `root` stays as it is, for the refusal that follows
        None if root.is_absolute() => real(&root).await,
        None => root,
    };
    let checkout = match checkout_for_op(checkout_of(&top).await, family, op) {
        Ok(checkout) => checkout,
        Err(why) => return Ok(refused(why)),
    };
    let unread = |e: serde_json::Error| Error::new(ErrorCode::Internal, e.to_string());
    let mut args = serde_json::to_value(p).map_err(unread)?;
    if let Err(why) = take_handles(&mut args, checkout.tag(), By::User) {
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

/// The checkout that the `worktree` argument W of an agent in HOME is about: an absolute path as it is, a folder name as
/// the checkout that has it. A name that no checkout has stays as it is: the tool refuses it, with why.
pub(crate) async fn asked_checkout(f: &Arc<Front>, home: &Path, w: &str) -> PathBuf {
    if Path::new(w).is_absolute() {
        return PathBuf::from(w);
    }
    let ctx = context_of(f, home.to_path_buf()).await;
    crate::search_mcp::checkout_of_worktree(&ctx, w)
        .await
        .unwrap_or_else(|_| PathBuf::from(w))
}

/// The search context of an agent that works in HOME, to judge a `worktree` as `code` does.
async fn context_of(f: &Arc<Front>, home: PathBuf) -> crate::search_mcp::SearchCtx {
    let at = home.clone();
    let main =
        crate::clock::blocking(move |b| muninn::search::checkout::place(b, &at).map(|p| p.main))
            .await
            .ok()
            .flatten();
    let root = main.unwrap_or_else(|| home.clone());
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
    let unnamed = worktree.is_none();
    let agent = match top_of(f, &home).await {
        Some(top) => top,
        None => real(&home).await,
    };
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
    let checkout = match checkout_for_op(checkout_of(&root).await, tool, op) {
        Ok(checkout) => checkout,
        Err(why) => return refused(why),
    };
    let mut proofs = Vec::new();
    one_edit(tool, op, &mut args);
    // a write that names no `worktree`, in a repository where it could have meant another one
    let unsure = tool == "change" && unnamed && args["commit"] == true;
    let other = match unsure {
        true => checkouts_of(root.clone(), paths_of(&args)).await,
        false => Ok(None),
    };
    if !proven(op, &args) {
        let how = match &other {
            Ok(None) => None,
            Ok(Some((main, linked))) => {
                let shown: Vec<&str> = linked.iter().take(5).map(String::as_str).collect();
                Some(format!(
                    "the project has {} checkouts: pass `worktree` ({}; the main one: {main})",
                    linked.len() + 1,
                    shown.join(", ")
                ))
            }
            Err(()) => Some(
                "git's files here do not say how many checkouts the project has: pass `worktree`"
                    .to_owned(),
            ),
        };
        if let Some(how) = how {
            return refused(format!(
                "this change carries no proof of a line and names no `worktree`, and {how}. Nothing is changed"
            ));
        }
    }
    if tool == "change" {
        if let Err(why) = one_checkout(f, &root, &agent, &args).await {
            return refused(why);
        }
        proofs = short_proofs(&args);
        if let Err(why) = take_handles(&mut args, checkout.tag(), By::Agent) {
            return refused(why);
        }
    }
    // with several checkouts the answer names the one that was written: the folder the agent works in
    let named = matches!(other, Ok(Some(_)))
        .then(|| root.file_name().map(|n| n.to_string_lossy().into_owned()))
        .flatten();
    let call = Call {
        root: root.clone(),
        checkout,
        session,
        tool,
        op,
        args,
        named,
    };
    let answer = laekr::overlay::serve::serve(&**f, By::Agent, call).await;
    // only a proof that names no lines here can name the lines of another checkout: no other refusal looks there
    if !answer.refused || proofs.is_empty() || !answer.text.contains("refused (hash differs)") {
        return answer;
    }
    // the lines of this checkout are not what the caller saw: its other lines are not to be shown in their place
    match of_another_checkout(root, proofs).await {
        Some(why) => refused(why),
        None => answer,
    }
}

/// The checkout with the tag TAG; none is the main one.
fn checkout_tagged(tag: Option<&str>) -> Checkout {
    tag.map_or_else(Checkout::main, |t| Checkout::linked(t.to_owned()))
}

/// The places of the arguments ARGS of a `change` that have a short proof, as the caller wrote them.
fn short_proofs(args: &Value) -> Vec<String> {
    let changes = args["changes"].as_array().into_iter().flatten();
    let held = changes.flat_map(|c| [c.get("at"), c.get("handle")]);
    let listed = PLACE_KEYS.iter().flat_map(|key| match args.get(*key) {
        Some(Value::Array(list)) => list.iter().map(Some).collect(),
        one => vec![one],
    });
    held.chain(listed)
        .flatten()
        .filter_map(Value::as_str)
        .filter(|text| Checkout::main().unsalt(text).is_some())
        .map(str::to_owned)
        .collect()
}

/// Why a call for the checkout OWN was refused, when one of its short PROOFS names the lines of another checkout of
/// the same repository: which one to pass as `worktree`. None when none does. No git runs: the checkouts are the ones
/// of git's own files, and the tag of one is of its path.
pub(super) async fn of_another_checkout(own: PathBuf, proofs: Vec<String>) -> Option<String> {
    crate::clock::blocking(move |b| {
        let main = muninn::search::checkout::place(b, &own)?.main;
        let mut trees = kvedja::agents_kit::hook::worktrees_of(b, &main);
        trees.insert(0, main.clone());
        let canonical =
            |p: &Path| eitri::fs::canonicalize(b, p).unwrap_or_else(|_| p.to_path_buf());
        let (own, main) = (canonical(&own), canonical(&main));
        for tree in &trees {
            let tree = canonical(tree);
            if tree == own {
                continue;
            }
            let checkout = match tree == main {
                true => Checkout::main(),
                false => Checkout::linked(hefill::handle::checkout_tag(&tree.to_string_lossy())),
            };
            for text in &proofs {
                let Some(held) = checkout
                    .unsalt(text)
                    .and_then(|opened| hefill::handle::Handle::parse(&opened))
                else {
                    continue;
                };
                let fits =
                    eitri::read_string(b, &tree.join(&held.path), 64 << 20).is_ok_and(|file| {
                        hefill::handle::Index::new(&file).find(held.start, held.end, &held.hash)
                            == hefill::handle::Found::At(held.start)
                    });
                if fits {
                    let way = match tree == main {
                        true => "leave `worktree` out".to_owned(),
                        false => format!(
                            "pass `worktree`: \"{}\"",
                            tree.file_name().unwrap_or_default().to_string_lossy()
                        ),
                    };
                    return Some(format!(
                        "{text}: a proof of the checkout {}: {way}. Nothing is changed",
                        tree.display()
                    ));
                }
            }
        }
        None
    })
    .await
    .ok()
    .flatten()
}

/// The checkout that PATHS (absolute) are all in, and each of them relative to it.
async fn in_checkout(paths: &[String]) -> Result<(PathBuf, Vec<String>), String> {
    let mut root: Option<PathBuf> = None;
    let mut rels = Vec::new();
    for path in paths {
        let full = real(Path::new(path)).await;
        let top = known_top(&full).await.ok_or("the file is in no checkout")?;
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
    let (root, paths) = in_checkout(&p.paths).await?;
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
    let home = known_top(&agent.home)
        .await
        .ok_or("the agent works in no checkout")?;
    let (root, paths) = in_checkout(&p.paths).await?;
    let worktree = if root == home {
        None
    } else {
        let mut ctx = context_of(f, agent.home.clone()).await;
        let hub = crate::search_mcp::HubBackend(Arc::downgrade(f));
        ctx.backend = Arc::new(crate::search_mcp::OpenOnly(hub));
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

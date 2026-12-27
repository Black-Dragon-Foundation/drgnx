//! The workbench tools `change` and `tx` as the hub answers them (plan Tasks 10 to 12): one function, for the overlay of the
//! caller's session in the folder it works in. The tools (`verk::change`, `verk::tx`) check the call's shape and ask the hub
//! ([`verk::Hub::workbench`]); the hub's CLI and its methods call the same function.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use hefill::apply::Change;
use runstav::methods::workbench::{
    HoldsAnswer, HoldsParams, ImportSpec, WorkbenchAnswer, WorkbenchParams,
};
use runstav::wire::{Error, ErrorCode};
use serde_json::Value;
use spor::overlay::OverlayState;
use stofn::caller::Caller;

use super::Seat;
use super::check::Commands;
use super::commit::Refusal;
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

/// Who calls: the agent itself, whose commit asks the user's matrix, or the user (the wire methods, user class), who is
/// the one that the matrix asks. Paths, the deny list and unsaved text hold for both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    Agent,
    User,
}

/// The op OP of the tool TOOL for the overlay of SESSION in the project at ROOT, with ARGS.
pub async fn serve(
    f: &dyn Host,
    by: By,
    root: PathBuf,
    session: Option<String>,
    tool: &str,
    op: &str,
    args: Value,
) -> WorkbenchAnswer {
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
    let Some(branch) = svc.branch_at(&root).await else {
        return refused(format!("{} is on no branch the hub knows", root.display()));
    };
    let seat = Seat { key, root, branch };
    let done = match (tool, op) {
        ("change", "edit") => edit(f, &svc, &seat, &args).await,
        ("change", "patch") => patch(f, &svc, &seat, &args).await,
        ("change", "replace") => replace(f, &svc, &seat, &args).await,
        ("change", "rename") => rename(f, &svc, &seat, &args).await,
        ("change", "imports") => imports(f, &svc, &seat, &args).await,
        ("change", "signature") => signature(f, &svc, &seat, &args).await,
        ("change", "move") => move_item(f, &svc, &seat, &args).await,
        ("tx", "check") => {
            let commands = Commands {
                format: f.settings().workbench_format_command(),
                rules: f.settings().workbench_file_rules_command(),
                dir: Some(seat.root.clone()),
            };
            if let Err(why) = door_of_files(f, &svc, &seat).await {
                return refused(why);
            }
            match f.editor_unsaved(&seat.root).await {
                Ok(unsaved) => svc
                    .overlay_check(&seat, f.parser_set(), commands, unsaved)
                    .await
                    .map(|v| ok(v.text())),
                Err(e) => Err(e),
            }
        }
        ("tx", "commit") => commit(f, by, &svc, &seat, &args).await,
        ("tx", "discard") => svc
            .overlay_discard(&seat)
            .await
            .map(|()| ok("overlay discarded".to_owned())),
        ("tx", "rebase") => svc.overlay_rebase(&seat).await.map(|r| {
            if r.conflicts.is_empty() {
                ok("rebased: every file is on the disk's text now".to_owned())
            } else {
                ok(format!(
                    "rebased; these files meet a change of the disk on the same lines, and keep your text: {}",
                    r.conflicts.join(", ")
                ))
            }
        }),
        ("tx", "status") => status(&svc, &seat).await,
        _ => return refused(format!("{tool} has no op {op}")),
    };
    done.unwrap_or_else(|e| refused(e.to_string()))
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
) -> Result<WorkbenchAnswer, Error> {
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
            for (key, value) in [("word", p.word), ("partial", p.partial)] {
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
            a
        }
        _ => serde_json::json!({}),
    };
    let root = PathBuf::from(&p.root);
    if !root.is_absolute() {
        return Err(
            Error::new(ErrorCode::InvalidParams, "root: an absolute folder").with_path("root"),
        );
    }
    Ok(serve(f, By::User, root, Some(p.session), tool, op, args).await)
}

async fn edit(
    f: &dyn Host,
    svc: &Service,
    seat: &Seat,
    args: &Value,
) -> villa::Result<WorkbenchAnswer> {
    let changes = hefill::apply::changes_from_args(args)?;
    outcomes(f, svc, seat, changes).await
}

async fn replace(
    f: &dyn Host,
    svc: &Service,
    seat: &Seat,
    args: &Value,
) -> villa::Result<WorkbenchAnswer> {
    let mut replace = super::replace::from_args(args)?;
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
    if let Err(why) = super::door::paths(f, &seat.root, paths).await {
        return Ok(refused(why));
    }
    let seen = f.seen(seat.key.clone()).await?;
    let done = svc
        .overlay_replace(seat, replace, f.parser_set(), seen)
        .await?;
    Ok(ok(done.text() + &note))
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
                "Not looked at, because the user keeps them out (deny list): {n} file(s) that the globs match.\n"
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
                "Not looked at, because the user keeps them out (deny list): {rust} Rust file(s). They can hold uses that \
                 are not changed."
            ));
        }
        ok(text)
    }
}

/// The files of SEAT's worktree that an op may read for the agent, by one look at the deny list. An error while nobody
/// knows what the list keeps out: an op that then went on would leave files out and say nothing.
async fn allowed_files(f: &dyn Host, svc: &Service, seat: &Seat) -> villa::Result<Allowed> {
    let listing = svc.overlay_listing(seat).await?;
    let paths = listing.iter().map(|path| seat.root.join(path)).collect();
    let whys = f.refusals(paths).await?;
    let mut allowed = Allowed {
        files: Vec::with_capacity(listing.len()),
        kept_out: Vec::new(),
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
) -> villa::Result<WorkbenchAnswer> {
    let rename = super::rename::from_args(args)?;
    if let Err(why) = super::door::paths(f, &seat.root, [rename.def.path.clone()]).await {
        return Ok(refused(why));
    }
    let allowed = allowed_files(f, svc, seat).await?;
    let files = allowed.files.clone();
    let seen = f.seen(seat.key.clone()).await?;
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
    let done = svc
        .overlay_imports(seat, imports, f.parser_set(), allowed.files.clone())
        .await?;
    Ok(allowed.answer(done.text()))
}

async fn signature(
    f: &dyn Host,
    svc: &Service,
    seat: &Seat,
    args: &Value,
) -> villa::Result<WorkbenchAnswer> {
    let signature = super::signature::from_args(args)?;
    if let Err(why) = super::door::paths(f, &seat.root, [signature.def.path.clone()]).await {
        return Ok(refused(why));
    }
    let allowed = allowed_files(f, svc, seat).await?;
    let files = allowed.files.clone();
    let seen = f.seen(seat.key.clone()).await?;
    let done = svc
        .overlay_signature(seat, signature, f.parser_set(), seen, files)
        .await?;
    Ok(allowed.answer(done.text()))
}

async fn move_item(
    f: &dyn Host,
    svc: &Service,
    seat: &Seat,
    args: &Value,
) -> villa::Result<WorkbenchAnswer> {
    let moving = super::moving::from_args(args)?;
    let named = [moving.def.path.clone(), moving.to.clone()];
    if let Err(why) = super::door::paths(f, &seat.root, named).await {
        return Ok(refused(why));
    }
    let allowed = allowed_files(f, svc, seat).await?;
    let files = allowed.files.clone();
    let seen = f.seen(seat.key.clone()).await?;
    let done = svc
        .overlay_move(seat, moving, f.parser_set(), seen, files)
        .await?;
    Ok(allowed.answer(done.text()))
}

async fn patch(
    f: &dyn Host,
    svc: &Service,
    seat: &Seat,
    args: &Value,
) -> villa::Result<WorkbenchAnswer> {
    let Some(text) = args.get("patch").and_then(Value::as_str) else {
        return Err(villa::Error::invalid("patch: the text of a patch"));
    };
    // no text of a file that the door refuses is read, not even to find the patch's context in it
    if let Err(why) = super::door::paths(
        f,
        &seat.root,
        hefill::apply::patch_paths(text)
            .into_iter()
            .collect::<Vec<_>>(),
    )
    .await
    {
        return Ok(refused(why));
    }
    // the texts the patch's context is found in: the overlay's, else the disk's
    let mut texts: BTreeMap<String, String> = BTreeMap::new();
    for c in svc.overlay_files(seat).await? {
        if let Some(t) = c.after {
            texts.insert(c.path, t);
        }
    }
    for path in hefill::apply::patch_paths(text) {
        if !texts.contains_key(&path)
            && let Ok(t) = muninn::workbench::file_text(&seat.root, &path).await
        {
            texts.insert(path, t);
        }
    }
    let changes = hefill::apply::patch_to_changes(&texts, text)?;
    outcomes(f, svc, seat, changes).await
}

async fn outcomes(
    f: &dyn Host,
    svc: &Service,
    seat: &Seat,
    changes: Vec<Change>,
) -> villa::Result<WorkbenchAnswer> {
    // collected: an iterator that borrows the changes does not live across the awaits of the wire's future
    let paths: Vec<String> = changes
        .iter()
        .map(|c| super::target_path(&c.at).to_owned())
        .collect();
    if let Err(why) = super::door::paths(f, &seat.root, paths).await {
        return Ok(refused(why));
    }
    let unsaved = f.editor_unsaved(&seat.root).await?;
    let mut out = svc.overlay_edit(seat, changes.clone()).await?;
    hefill::apply::name_unsaved(&changes, &mut out, &unsaved.texts);
    let lines: Vec<String> = out
        .iter()
        .enumerate()
        .map(|(i, o)| format!("{}. {}", i + 1, o.line()))
        .collect();
    Ok(ok(lines.join("\n")))
}

/// The files of a commit as an edit of the session's agent: the Work cockpit shows them and their lane gets its `touched`
/// links, as for `report_edit` (plan Task 12). A refusal of the records is logged: the files are on the disk already.
async fn report_edit(f: &dyn Host, seat: &Seat, files: &[String]) {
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
    let Some(token) = args.get("token").and_then(Value::as_str) else {
        return Err(villa::Error::invalid(
            "token: the token that `tx check` gave",
        ));
    };
    let message = args
        .get("message")
        .and_then(Value::as_str)
        .map(str::to_owned);
    // the files that this commit writes, at the door again (the deny list may have changed), then the user's matrix
    let files: Vec<String> = svc
        .overlay_files(seat)
        .await?
        .into_iter()
        .map(|c| c.path)
        .collect();
    if let Err(why) = door_of_files(f, svc, seat).await {
        return Ok(refused(format!("nothing is written: {why}")));
    }
    let unsaved = f.editor_unsaved(&seat.root).await?;
    if by == By::Agent {
        if let Err(why) = svc.overlay_ready(seat, token, &unsaved).await? {
            return Ok(not_committed(why));
        }
        if let Err(why) =
            super::door::commit(f, &seat.key, &seat.root, &files, message.as_deref(), token).await
        {
            return Ok(refused(format!("nothing is written: {why}")));
        }
    }
    Ok(
        match svc
            .overlay_commit(seat, token.to_owned(), message, unsaved)
            .await?
        {
            Ok(done) => {
                report_edit(f, seat, &done.files).await;
                let git = done
                    .commit
                    .map(|c| format!("; git commit {c}"))
                    .unwrap_or_default();
                ok(format!(
                    "committed {} files: {}{git}",
                    done.files.len(),
                    done.files.join(", ")
                ))
            }
            // the files are on the disk: they are reported as an edit, and the answer says that they are not committed
            Err(Refusal::GitFailed { files, why }) => {
                report_edit(f, seat, &files).await;
                refused(format!(
                    "these files are written to the disk and are NOT committed: {}. The overlay is over. git said: {why}",
                    files.join(", ")
                ))
            }
            Err(why) => not_committed(why),
        },
    )
}

/// The answer to a commit that wrote nothing, or not all.
fn not_committed(why: Refusal) -> WorkbenchAnswer {
    refused(format!(
        "nothing is committed: {why}. Your overlay is kept; use tx rebase (disk changed) or tx check (changed since the check)."
    ))
}

/// [`super::door::paths`] of the files that the overlay of SEAT holds.
async fn door_of_files(f: &dyn Host, svc: &Service, seat: &Seat) -> Result<(), String> {
    let files = svc.overlay_files(seat).await.map_err(|e| e.to_string())?;
    super::door::paths(f, &seat.root, files.into_iter().map(|c| c.path)).await
}

async fn status(svc: &Service, seat: &Seat) -> villa::Result<WorkbenchAnswer> {
    let state = svc.overlay_state(seat).await?;
    let files = svc.overlay_files(seat).await?;
    let mut out = format!("overlay: {}\n", state.word());
    if let OverlayState::Diverged { files, .. } = &state {
        out.push_str(&format!("the disk changed: {}\n", files.join(", ")));
    }
    for c in &files {
        out.push_str(&format!("- {}\n", c.path));
    }
    Ok(ok(out))
}

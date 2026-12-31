//! The door of the hub's writes for an agent: which paths the hub never writes for one, and whether the user's matrix lets
//! this agent commit these files. Every write of `change` and `tx` goes through here, before a text is read and again
//! before it is written.

use std::path::{Component, Path, PathBuf};

use runstav::methods::matrix::Facts;
use stofn::caller::Caller;

use super::BASE_DIR;
use crate::host::Host;

/// What a refusal of [`never`] says after the path.
const NEVER: &str =
    "the hub never writes it for an agent (.git, the agents' own configuration, secret files)";

/// Whether REL, a path below a worktree, is one that the hub never writes for an agent: under `.git` in any case form, under
/// the overlay's own folder, or one that no restore of the hub writes (`las::restorable`).
fn never(rel: &Path) -> bool {
    let named = |c: Component<'_>, name: &str| c.as_os_str().eq_ignore_ascii_case(name);
    rel.components()
        .any(|c| named(c, ".git") || named(c, BASE_DIR))
        || !las::restorable(rel, &[])
}

/// The path below the real ROOT that a write of ASKED (relative to ROOT) reaches: the links of the part that exists are
/// followed, so a linked folder cannot lead a write elsewhere. Refused (why) when it leaves ROOT or is one that the hub
/// never writes, by its asked name or by its real one.
pub(crate) fn real_path(b: &saman::Blocking, root: &Path, asked: &str) -> Result<PathBuf, String> {
    let refuse = |why: &str| Err(format!("{asked}: {why}"));
    let rel = Path::new(asked);
    if rel
        .components()
        .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return refuse("not a path inside the worktree");
    }
    if never(rel) {
        return refuse(NEVER);
    }
    let Ok(real_root) = eitri::fs::canonicalize(b, root) else {
        return refuse("the worktree cannot be resolved");
    };
    let full = real_root.join(rel);
    let mut there = full.as_path();
    while eitri::fs::symlink_metadata(b, there).is_err() {
        match there.parent() {
            Some(p) => there = p,
            None => break,
        }
    }
    // a link with no target does not resolve: what it would write is unknown
    let Ok(real) = eitri::fs::canonicalize(b, there) else {
        return refuse("a link that does not resolve");
    };
    let real = match full.strip_prefix(there) {
        Ok(rest) if !rest.as_os_str().is_empty() => real.join(rest),
        _ => real,
    };
    let Ok(below) = real.strip_prefix(&real_root) else {
        return refuse("a link that leaves the worktree");
    };
    if never(below) {
        return refuse(NEVER);
    }
    Ok(below.to_path_buf())
}

/// Each of PATHS (relative to ROOT) may be read and written for an agent: none is one that the hub never writes, and none is
/// on the deny list, by its asked name or by its real one. A path that `hefill::apply` refuses by itself (absolute, `..`) is
/// left to it. While nobody knows what the deny list says, all are refused, and none is called denied.
pub(super) async fn paths(
    f: &dyn Host,
    root: &Path,
    paths: impl IntoIterator<Item = String>,
) -> Result<(), String> {
    let at = root.to_path_buf();
    let asked: Vec<String> = paths.into_iter().filter(|p| !super::outside(p)).collect();
    let (asked, reached) = crate::clock::blocking(move |b| {
        let mut reached = Vec::with_capacity(asked.len() * 2);
        for path in &asked {
            let real = real_path(b, &at, path)?;
            reached.extend([at.join(path), at.join(real)]);
        }
        Ok::<_, String>((asked, reached))
    })
    .await
    .map_err(|e| e.to_string())??;
    if asked.is_empty() {
        return Ok(());
    }
    let whys = f
        .agent_refusals(reached)
        .await
        .map_err(|e| e.message().to_owned())?;
    let denied = whys
        .into_iter()
        .enumerate()
        .find_map(|(i, why)| Some((i / 2, why?)));
    match denied {
        Some((i, why)) => Err(format!("{}: {why}", asked[i])),
        None => Ok(()),
    }
}

/// The rule of the folders that hold only records (`stjorn::records::only`) for what the agent KEY writes: each of PATHS
/// (relative to ROOT). The user's own writes are never asked.
pub(super) async fn records(
    f: &dyn Host,
    key: &str,
    root: &Path,
    paths: impl IntoIterator<Item = String>,
) -> Result<(), String> {
    let actors = [key.strip_prefix("session:").unwrap_or(key).to_owned()];
    for path in paths.into_iter().filter(|p| !super::outside(p)) {
        let why = stjorn::records::only::refusal(f, &root.join(path), &actors)
            .await
            .map_err(|e| e.message().to_owned())?;
        if let Some(why) = why {
            return Err(why);
        }
    }
    Ok(())
}

/// The most files that a card's command names, and the most paths that its facts hold.
const CARD_FILES: usize = 10;
const CARD_PATHS: usize = 64;

/// What a card shows of a commit: the message and the files.
fn command(files: &[String], message: Option<&str>) -> String {
    let mut out = "tx commit".to_owned();
    if let Some(m) = message {
        let m: String = m.chars().take(2000).collect();
        out.push_str(&format!(" -m {m:?}"));
    }
    out.push_str(": ");
    out.push_str(&files[..files.len().min(CARD_FILES)].join(", "));
    if files.len() > CARD_FILES {
        out.push_str(&format!(" and {} more", files.len() - CARD_FILES));
    }
    out
}
/// Whether a commit of FILES of ROOT needs the `code.ci-config` answer: one is a CI or build file by its own name, or
/// by the name that the links of its path lead to.
pub(super) fn ci_config(b: &saman::Blocking, root: &Path, files: &[String]) -> bool {
    use stjorn::runner::git::is_ci_or_build;
    files.iter().any(|p| {
        is_ci_or_build(p)
            || real_path(b, root, p).is_ok_and(|real| is_ci_or_build(&real.to_string_lossy()))
    })
}

/// The matrix's answer for the agent KEY committing FILES of ROOT: the same decision that its own edit tool gets
/// (`code.edit`, `code.ci-config` for a CI or build file, `commit` when a git commit is made). All of them are asked at
/// once: a card that waits for the user is a refusal that names it. TOKEN binds the answer to these texts.
pub(super) async fn commit(
    f: &dyn Host,
    key: &str,
    root: &Path,
    files: &[String],
    message: Option<&str>,
    token: &str,
) -> Result<(), String> {
    use norn::matrix::Action;
    let sid = key.strip_prefix("session:").unwrap_or(key);
    let caller = Caller {
        class: runstav::registry::Class::Agent,
        sid: Some(sid.to_owned()),
        job: None,
        conn_id: 0,
    };
    let (who, base) = stjorn::outside::who_for(f, &caller)
        .await
        .map_err(|e| e.message)?;
    let mut actions = vec![Action::CodeEdit];
    let (at, names) = (root.to_path_buf(), files.to_vec());
    if crate::clock::blocking(move |b| ci_config(b, &at, &names))
        .await
        .map_err(|e| e.to_string())?
    {
        actions.push(Action::CodeCiConfig);
    }
    if message.is_some() {
        actions.push(Action::Commit);
    }
    let paths: Vec<String> = files
        .iter()
        .take(CARD_PATHS)
        .map(|p| root.join(p).to_string_lossy().into_owned())
        .collect();
    let facts: Facts = serde_json::from_value(serde_json::json!({
        "command": command(files, message), "paths": paths, "diff_hash": token,
    }))
    .map_err(|e| e.to_string())?;
    stjorn::manager::gate_all(f, sid, &who, base, &actions, None, &facts)
        .await
        .map_err(|e| e.to_string())
}

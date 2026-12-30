//! Folders that hold only records (the setting `agents.record-folders`, docs/guide/agents.md): no agent writes an md
//! file in one, new or existing, except under an `edit-records` grant of the user. This is the one owner of the rule. The
//! agent hook asks it (`records/write-refusal`), and so do `change`, `tx commit` and a hub-run agent's own edit. The
//! user's editor and the hub's own writes of mirrors never ask.

use std::path::{Component, Path, PathBuf};

use norn::grants;
use runstav::methods::records::{WriteRefusal, WriteRefusalParams};

use crate::dispatch::Caller;
use crate::host::Host;

/// The setting that names the folders, each relative to the project's git top.
const FOLDERS: &str = "agents.record-folders";

/// Why the agent with the ids ACTORS (its session, `ext:KIND:ID`) may not write the file at PATH (absolute), or none:
/// PATH is no md file, its project names no folder that holds it, or a grant covers it.
pub async fn refusal(
    f: &dyn Host,
    path: &Path,
    actors: &[String],
) -> villa::Result<Option<String>> {
    if !path
        .extension()
        .is_some_and(|x| x.eq_ignore_ascii_case("md"))
    {
        return Ok(None);
    }
    let asked = path.to_path_buf();
    let (real, there) = blocking(move |b| Ok(reached(b, &asked))).await?;
    let Some(top) = f.tools().git().get(&there).await.top else {
        return Ok(None);
    };
    let (settings, at) = (f.settings().clone(), PathBuf::from(&top));
    let inside = blocking(move |b| {
        let value = settings.explain(b, FOLDERS, Some(&at))?.value;
        let folders: Vec<String> = serde_json::from_value(value)
            .map_err(|e| villa::Error::invalid(format!("{FOLDERS}: {e}")))?;
        if folders.is_empty() {
            return Ok(false);
        }
        let top = eitri::fs::canonicalize(b, &at).unwrap_or(at);
        Ok(real
            .strip_prefix(&top)
            .is_ok_and(|rel| folders.iter().any(|d| rel.starts_with(d))))
    })
    .await?;
    if !inside {
        return Ok(None);
    }
    let db = &f.writer().db;
    let project = norn::project::folder::repo_of(db, Path::new(&top))
        .await?
        .map(|p| p.n);
    let (actors, now) = (actors.to_vec(), crate::clock::wall_secs());
    let granted = db
        .read(move |c| Ok(grants::may_edit_records(c, &actors, project, now)?))
        .await
        .map_err(|e| villa::Error::unavailable(e.to_string()))?;
    Ok((!granted).then(|| words(path)))
}

/// `records/write-refusal`: [`refusal`] on the wire.
pub async fn write_refusal(
    f: &dyn Host,
    _: &Caller,
    p: WriteRefusalParams,
) -> Result<WriteRefusal, runstav::wire::Error> {
    let why = refusal(f, Path::new(p.path.as_str()), &p.actors)
        .await
        .map_err(super::err)?;
    Ok(WriteRefusal { why })
}

/// The words of the refusal of PATH.
fn words(path: &Path) -> String {
    format!(
        "{} is in a folder that holds only records of the hub (`{FOLDERS}`), so write a plan with `work op=plan_write`, \
         a design with `work op=records_write` and progress with `work op=note`.",
        path.display()
    )
}

/// The file that a write of PATH reaches (the links of the part that exists followed), and the nearest folder of it that
/// is there.
fn reached(b: &saman::Blocking, path: &Path) -> (PathBuf, PathBuf) {
    let mut lexical = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                lexical.pop();
            }
            other => lexical.push(other),
        }
    }
    let mut there = lexical.as_path();
    while eitri::fs::symlink_metadata(b, there).is_err() {
        match there.parent() {
            Some(p) => there = p,
            None => break,
        }
    }
    let real = eitri::fs::canonicalize(b, there).unwrap_or_else(|_| there.to_path_buf());
    let real = match lexical.strip_prefix(there) {
        Ok(rest) if !rest.as_os_str().is_empty() => real.join(rest),
        _ => real,
    };
    let folder = if eitri::fs::is_dir(b, there) {
        there
    } else {
        there.parent().unwrap_or(there)
    };
    (real, folder.to_path_buf())
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce(&saman::Blocking) -> villa::Result<T> + Send + 'static,
) -> villa::Result<T> {
    crate::clock::blocking(f)
        .await
        .map_err(|e| villa::Error::unavailable(e.to_string()))?
}

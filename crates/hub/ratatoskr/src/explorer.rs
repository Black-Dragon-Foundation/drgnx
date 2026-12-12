//! `explorer/list` (docs/develop/hub.md, "The Explorer's listing"): one folder's entries as plain values, a window of
//! them, with git marks when asked, and the folder watched for the asking connection. The editor owns the models and
//! the order of what it shows; the hub reads the disk and git, and says when a watched folder changed.

mod marks;
mod names;
mod watch;

use crate::dispatch::Caller;
use crate::front::Front;
use marks::mark;
use names::Exclude;
use runstav::methods::explorer::{LIMIT_DEFAULT, ListAnswer, ListEntry, ListParams};
use runstav::wire::{Error, ErrorCode};
use std::path::{Path, PathBuf};
use std::sync::Arc;
pub(crate) use watch::Dirs;

/// What a watch tells: the folder that changed.
pub(crate) type Tell = Arc<dyn Fn(&Path) + Send + Sync>;

fn invalid(path: &str, message: &str) -> Error {
    Error {
        code: ErrorCode::InvalidParams,
        message: message.into(),
        path: Some(path.into()),
    }
}

/// Why DIR could not be read, in words the view shows in place.
fn read_error(e: &std::io::Error) -> Error {
    let why = match e.kind() {
        std::io::ErrorKind::NotFound => "no such folder".to_owned(),
        std::io::ErrorKind::NotADirectory => "not a folder".to_owned(),
        std::io::ErrorKind::PermissionDenied => "permission denied".to_owned(),
        _ => e.to_string(),
    };
    invalid("dir", &why)
}

/// The window of DIR's entries from OFFSET, at most LIMIT, and how many DIR has.
fn read_window(
    b: &saman::Blocking,
    dir: &Path,
    exclude: &Exclude,
    offset: usize,
    limit: usize,
) -> Result<ListAnswer, Error> {
    let all = names::read_folder(b, dir, exclude).map_err(|e| read_error(&e))?;
    let total = u32::try_from(all.len()).unwrap_or(u32::MAX);
    let entries = all
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|(name, folder)| ListEntry {
            name,
            folder,
            git: None,
        })
        .collect();
    Ok(ListAnswer { entries, total })
}

/// `explorer/list`: DIR's window of entries, marked with git's status of `repo` when the call names one, and DIR watched
/// for this connection (or no longer) as `watch` says. The watch is set before the folder is read, so a change made once
/// the answer is read is never missed.
pub(crate) async fn list(f: &Front, c: &Caller, p: ListParams) -> Result<ListAnswer, Error> {
    let dir = PathBuf::from(p.dir.as_str());
    let exclude = p.exclude.map_or_else(Exclude::default, Exclude::new);
    let offset = p.offset.unwrap_or(0) as usize;
    let limit = p.limit.unwrap_or(LIMIT_DEFAULT) as usize;
    let repo = p.repo.map(|r| PathBuf::from(r.as_str()));
    let (conn, on) = (c.conn_id, p.watch == Some(true));
    let editors = f.editors.clone();
    let tell: Tell = Arc::new(move |d: &Path| {
        editors.send_to(
            conn,
            "explorer-changed",
            serde_json::json!({"dir": d.to_string_lossy()}),
        );
    });
    f.explorer.set(conn, dir.clone(), on, &tell)?;
    let read = {
        let dir = dir.clone();
        crate::clock::blocking(move |b| {
            let mut answer = read_window(b, &dir, &exclude, offset, limit)?;
            if let Some(repo) = repo {
                // the marks decorate the answer; git's complaint is not this listing's to tell
                if let Ok(status) = marks::read(b, &repo) {
                    mark(&mut answer.entries, &dir, &repo, &status);
                }
            }
            Ok(answer)
        })
        .await
        .map_err(|e| invalid("dir", &e.to_string()))?
    };
    if read.is_err() && on {
        f.explorer.set(conn, dir, false, &tell)?;
    }
    read
}

#[cfg(test)]
mod tests;

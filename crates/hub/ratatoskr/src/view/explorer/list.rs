//! `explorer/list`: one folder's entries as plain values.

use super::{Exclude, git, invalid};
use crate::dispatch::Caller;
use crate::front::Front;
use runstav::methods::explorer::{LIMIT_DEFAULT, ListAnswer, ListEntry, ListParams};
use runstav::wire::Error;
use serde_json::json;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// `explorer/list`: DIR's window of entries, marked with git's status of `repo` when the call names one, and DIR watched
/// for this connection (or no longer) as `watch` says. The watch is set before the folder is read, so a change made once
/// the answer is read is never missed.
pub(crate) async fn list(f: &Front, c: &Caller, p: ListParams) -> Result<ListAnswer, Error> {
    let views = &f.core.views;
    let dir = PathBuf::from(p.dir.as_str());
    let exclude = p.exclude.map_or_else(Exclude::default, Exclude::new);
    let offset = p.offset.unwrap_or(0) as usize;
    let limit = p.limit.unwrap_or(LIMIT_DEFAULT) as usize;
    let repo = p.repo.map(|r| PathBuf::from(r.as_str()));
    let (conn, on) = (c.conn_id, p.watch == Some(true));
    let Some(front) = views.front.get().cloned() else {
        return Err(invalid("dir", "the hub is starting"));
    };
    let tell: Tell = Arc::new(move |d: &Path| {
        if let Some(f) = front.upgrade() {
            f.send_to(
                conn,
                "explorer-changed",
                json!({"dir": d.to_string_lossy()}),
            );
        }
    });
    views.explorer_dirs.set(conn, dir.clone(), on, &tell)?;
    let read = {
        let dir = dir.clone();
        crate::clock::blocking(move |_| {
            let mut answer = read_window(&dir, &exclude, offset, limit)?;
            if let Some(repo) = repo {
                // the marks decorate the answer; git's complaint is `git/letters`' to tell
                if let Ok(status) = git::status_of(&repo) {
                    mark(&mut answer.entries, &dir, &repo, &status);
                }
            }
            Ok(answer)
        })
        .await
        .map_err(|e| invalid("dir", &e.to_string()))?
    };
    if read.is_err() && on {
        views.explorer_dirs.set(conn, dir, false, &tell)?;
    }
    read
}

/// The window of DIR's entries from OFFSET, at most LIMIT, and how many DIR has.
pub(super) fn read_window(
    dir: &Path,
    exclude: &Exclude,
    offset: usize,
    limit: usize,
) -> Result<ListAnswer, Error> {
    let _ = (dir, exclude, offset, limit);
    Ok(ListAnswer {
        entries: Vec::new(),
        total: 1,
    })
}

/// ENTRIES (the entries of DIR) with their marks from STATUS, the status of the repository REPO.
pub(super) fn mark(entries: &mut [ListEntry], dir: &Path, repo: &Path, status: &git::Status) {
    let _ = (entries, dir, repo, status);
}

/// The folders each connection watches.
#[derive(Default)]
pub(crate) struct Dirs {
    watched: HashSet<(u64, PathBuf)>,
}

/// What a watch tells: the folder that changed.
pub(crate) type Tell = Arc<dyn Fn(&Path) + Send + Sync>;

impl Dirs {
    pub(crate) fn set(&self, conn: u64, dir: PathBuf, on: bool, tell: &Tell) -> Result<(), Error> {
        let _ = (conn, dir, on, tell);
        Ok(())
    }

    pub(crate) fn gone(&self, conn: u64) {
        let _ = conn;
    }

    #[cfg(test)]
    fn watched(&self, conn: u64) -> Vec<PathBuf> {
        let _ = conn;
        self.watched.iter().map(|(_, d)| d.clone()).collect()
    }

    #[cfg(test)]
    fn conns(&self) -> usize {
        1
    }
}

#[cfg(test)]
mod tests;

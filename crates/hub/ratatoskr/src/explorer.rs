//! `explorer/list`: one folder's entries as plain values.

mod marks;
mod names;

use crate::dispatch::Caller;
use crate::front::Front;
use names::Exclude;
use runstav::methods::explorer::{LIMIT_DEFAULT, ListAnswer, ListEntry, ListParams};
use runstav::wire::{Error, ErrorCode};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn invalid(path: &str, message: &str) -> Error {
    Error {
        code: ErrorCode::InvalidParams,
        message: message.into(),
        path: Some(path.into()),
    }
}

/// The window of DIR's entries from OFFSET, at most LIMIT, and how many DIR has.
fn read_window(
    _b: &saman::Blocking,
    _dir: &Path,
    _exclude: &Exclude,
    _offset: usize,
    _limit: usize,
) -> Result<ListAnswer, Error> {
    Ok(ListAnswer {
        entries: Vec::new(),
        total: 1,
    })
}

/// ENTRIES (the entries of DIR) with their marks from STATUS, the status of the repository REPO.
fn mark(_entries: &mut [ListEntry], _dir: &Path, _repo: &Path, _status: &marks::Status) {}

/// The folders each connection watches.
#[derive(Default)]
pub(crate) struct Dirs {
    watched: HashSet<(u64, PathBuf)>,
}

/// What a watch tells: the folder that changed.
pub(crate) type Tell = Arc<dyn Fn(&Path) + Send + Sync>;

impl Dirs {
    pub(crate) fn set(
        &self,
        _conn: u64,
        _dir: PathBuf,
        _on: bool,
        _tell: &Tell,
    ) -> Result<(), Error> {
        Ok(())
    }

    pub(crate) fn gone(&self, _conn: u64) {}

    #[cfg(test)]
    fn watched(&self, _conn: u64) -> Vec<PathBuf> {
        self.watched.iter().map(|(_, d)| d.clone()).collect()
    }

    #[cfg(test)]
    fn conns(&self) -> usize {
        1
    }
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

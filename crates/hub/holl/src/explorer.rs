//! `explorer/list` (docs/develop/hub.md, "The Explorer's listing"): one folder's entries as plain values, a window of
//! them, with git marks when asked, and the folder watched for the asking connection. The editor owns the models and
//! the order of what it shows; the hub reads the disk and git, and says when a watched folder or its marks changed.
//! No listing waits for git: its marks are those of the last status read ([`repos`]).

mod marks;
mod names;
mod repos;
pub(crate) mod scm;
mod turns;
mod watch;

use marks::mark;
#[cfg(test)]
pub(crate) use marks::read as read_status;
use names::Exclude;
use runstav::methods::explorer::{LIMIT_DEFAULT, ListAnswer, ListEntry, ListParams};
use runstav::wire::{Error, ErrorCode};
use std::path::{Path, PathBuf};
use std::sync::Arc;
pub use watch::Dirs;

/// What a watch tells: the folder that changed.
pub(crate) type Tell = Arc<dyn Fn(&Path) + Send + Sync>;

fn invalid(path: &str, message: &str) -> Error {
    Error::new(ErrorCode::InvalidParams, message).with_path(path)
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
    Ok(ListAnswer {
        entries,
        total,
        head: None,
    })
}

/// `explorer/list` off the connection's line, so that a slow folder holds no other call: ANSWER gets what [`list`]
/// says. The listings of one folder by one connection run in the order of their calls, so a watch ends after it began.
pub(crate) fn list_off(
    dirs: Dirs,
    conn: u64,
    p: ListParams,
    answer: impl FnOnce(Result<ListAnswer, Error>) + Send + 'static,
) {
    let turn = dirs.turns.take(conn, p.dir.as_str());
    crate::clock::spawn("explorer:list", async move {
        let turn = turn.wait().await;
        answer(list(dirs, conn, p).await);
        drop(turn);
    });
}

/// `explorer/list`: DIR's window of entries, marked from the status of the innermost repository that holds DIR when the
/// call names `repo`, and DIR watched for this connection (or no longer) as `watch` says. The watch is set before the
/// folder is read, so a change made once the answer is read is never missed.
async fn list(dirs: Dirs, conn: u64, p: ListParams) -> Result<ListAnswer, Error> {
    let dir = PathBuf::from(runstav::path_text::decode(p.dir.as_str()));
    let exclude = p.exclude.map_or_else(Exclude::default, Exclude::new);
    let offset = p.offset.unwrap_or(0) as usize;
    let limit = p.limit.unwrap_or(LIMIT_DEFAULT) as usize;
    let marks = p.repo.is_some();
    let watch = p.watch;
    crate::clock::blocking(move |b| {
        let ask = Listing {
            conn,
            dir,
            watch,
            exclude,
            offset,
            limit,
            marks,
        };
        listing(b, &dirs, ask)
    })
    .await
    .map_err(|e| invalid("dir", &e.to_string()))?
}

/// What one `explorer/list` asks.
struct Listing {
    conn: u64,
    dir: PathBuf,
    watch: Option<bool>,
    exclude: Exclude,
    offset: usize,
    limit: usize,
    marks: bool,
}

fn listing(b: &saman::Blocking, dirs: &watch::Dirs, ask: Listing) -> Result<ListAnswer, Error> {
    let Listing {
        conn,
        dir,
        watch,
        exclude,
        offset,
        limit,
        marks,
    } = ask;
    let on = watch == Some(true);
    // the repository is found first: the watch of the folder holds its status
    let at = if marks && watch != Some(false) {
        repos::innermost(b, &dir)
    } else {
        None
    };
    dirs.set(b, conn, dir.clone(), on, at.as_ref())?;
    // the end of a watch is all that was asked (a project that is left): no folder is read, no git runs
    if watch == Some(false) {
        return Ok(ListAnswer {
            entries: Vec::new(),
            total: 0,
            head: None,
        });
    }
    let read = read_window(b, &dir, &exclude, offset, limit).map(|mut answer| {
        if let Some(at) = &at
            && let Some(status) = dirs.status(&at.top)
        {
            mark(b, &mut answer.entries, &at.dir, &at.top, &status);
            answer.head = Some(status.head.clone());
        }
        answer
    });
    if read.is_err() && on {
        dirs.set(b, conn, dir, false, None)?;
    }
    read
}

#[cfg(test)]
mod tests;

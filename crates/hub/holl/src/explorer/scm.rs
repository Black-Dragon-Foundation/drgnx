//! `git/changes`, `git/log` and `git/blob`: what Source Control shows. The changes come from the one status of the
//! repository that the Explorer's marks come from: a watched top folder keeps it fresh, and its event says when to ask
//! again.

use super::{Dirs, marks};
use runstav::methods::Params;
use runstav::methods::scm::{self, Changes, ChangesParams};
use runstav::wire::{Error, ErrorCode};
use serde_json::{Value, json};
use std::path::PathBuf;

/// The method of PARAMS, or PARAMS back when they are not one of these.
pub(crate) async fn serve(dirs: Dirs, params: Params) -> Result<Result<Value, Error>, Box<Params>> {
    Ok(match params {
        Params::GitChanges(p) => changes(dirs, p).await.map(|r| json!(r)),
        Params::GitLog(p) => laekr::git_actions::log(p).await.map(|r| json!(r)),
        Params::GitBlob(p) => laekr::git_actions::blob_text(p).await.map(|r| json!(r)),
        p => return Err(Box::new(p)),
    })
}

async fn changes(dirs: Dirs, p: ChangesParams) -> Result<Changes, Error> {
    let scope = format!("git/changes|{}", p.root.as_str());
    let page = runstav::page::Page::resolve(
        p.limit,
        p.cursor.as_ref(),
        scm::CHANGES_DEFAULT_LIMIT,
        scm::CHANGES_MAX_LIMIT,
        &scope,
    )?;
    let root = PathBuf::from(runstav::path_text::decode(p.root.as_str()));
    let failed = |e: String| Error::new(ErrorCode::Internal, e);
    let status = crate::clock::blocking(move |b| {
        let held = super::repos::innermost(b, &root).and_then(|at| dirs.status(&at.top));
        match held {
            Some(status) => Ok(status),
            None => marks::read(b, &root).map(std::sync::Arc::new),
        }
    })
    .await
    .map_err(|e| failed(e.to_string()))?
    .map_err(|e| failed(e.message().to_owned()))?;
    let staged = status.changes.iter().filter(|c| c.staged.is_some()).count() as u64;
    let (changes, info) = runstav::page::page_offset(status.changes.clone(), &page, &scope)?;
    Ok(Changes {
        branch: status.head.branch.clone(),
        ahead: status.head.ahead,
        behind: status.head.behind,
        upstream: status.upstream,
        changes,
        total: status.total,
        staged,
        next: info.next,
        remaining: info.remaining,
    })
}

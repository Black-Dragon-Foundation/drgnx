//! How a project opens and ends, and what the hub is told of it ([`ProjectMove`]).
//!
//! The hub keeps the list of the open projects, and whoever follows a project (its refs, its files) reads that list. So each
//! open and each close is told, in the turn of the project's slot that does it: the steps of one project come in order, and
//! the list has a project as open only while its slot holds it. There is one way to end an open project ([`end`]).

use super::{Hub, Open, Projects, internal};
use crate::host::{Host, OpenFail, ProjectMove, Reopen};
use crate::search::project::ProjectError;
use runstav::wire::{Error, ErrorCode};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

#[cfg(test)]
mod tests;

/// Tells the hub a step that has happened: a refusal changes nothing here (the hub stops, or the user deleted the index
/// meanwhile). The epoch that the hub has for the project now.
pub(super) async fn say(host: &dyn Host, id: &str, m: ProjectMove) -> Option<u64> {
    match host.project_moved(id, m).await {
        Ok(epoch) => epoch,
        Err(why) => {
            tracing::debug!(
                id,
                "search: the hub does not take a step of a project: {why}"
            );
            None
        }
    }
}

/// An opening that the hub knows and that has not ended. One that is dropped (an error on the way, a panic) has failed.
pub(super) struct Opening {
    host: Arc<dyn Host>,
    id: String,
    epoch: u64,
    /// How it ended, when it is not known yet.
    fails: Option<OpenFail>,
}

impl Opening {
    /// The project ID, whose main checkout is ROOT, is being opened (BY_NAME: the user asks for its index); an error when the
    /// hub refuses it.
    pub(super) async fn of(
        host: Arc<dyn Host>,
        id: &str,
        root: &Path,
        by_name: bool,
    ) -> Result<Opening, Error> {
        let opens = ProjectMove::Opens {
            root: root.to_path_buf(),
            by_name,
        };
        let told = Opening::told(host, id, opens).await;
        told.map_err(|why| internal(format!("search: {}: {why}", root.display())))
    }

    /// The same with nobody who waits for the project; the hub's reason when it is not to be opened now.
    pub(super) async fn unasked(
        host: Arc<dyn Host>,
        id: &str,
        root: &Path,
    ) -> Result<Opening, String> {
        let root = root.to_path_buf();
        Opening::told(host, id, ProjectMove::OpensUnasked { root }).await
    }

    async fn told(host: Arc<dyn Host>, id: &str, opens: ProjectMove) -> Result<Opening, String> {
        let epoch = host
            .project_moved(id, opens)
            .await?
            .ok_or("the hub does not open it")?;
        Ok(Opening {
            host,
            id: id.to_owned(),
            epoch,
            fails: Some(OpenFail::Index),
        })
    }

    /// It ended well: its epoch.
    pub(super) async fn opened(mut self) -> u64 {
        self.fails = None;
        let epoch = self.epoch;
        say(&*self.host, &self.id, ProjectMove::Opened { epoch }).await;
        epoch
    }

    /// Its project's own open tells how it ended: OPEN is what that gave. An error that came before that open began is told
    /// here, and the hub takes a second report for nothing.
    pub(super) fn left_to<T>(mut self, open: &Result<T, Error>) {
        self.fails = open.as_ref().err().map(|e| match e.code {
            ErrorCode::NotAllowed => OpenFail::Denied,
            _ => OpenFail::Index,
        });
    }

    /// It ended with E.
    pub(super) fn failed(mut self, e: &ProjectError) {
        if matches!(e, ProjectError::Denied(_) | ProjectError::NoDenyList(_)) {
            self.fails = Some(OpenFail::Denied);
        }
    }
}

impl Drop for Opening {
    fn drop(&mut self) {
        if let Some(why) = self.fails {
            let epoch = self.epoch;
            let step = ProjectMove::OpenFailed { epoch, why };
            // nobody can wait for the answer here, and the step counts without it
            drop(self.host.project_moved(&self.id, step));
        }
    }
}

/// The open project O ended: its work joined, its store closed and awaited. HOST is told; AGAIN says why it opens again
/// (none: it does not).
pub(super) async fn end(host: Option<&dyn Host>, o: Open, again: Option<Reopen>) {
    let Open {
        project,
        epoch,
        _watch,
        ..
    } = o;
    let id = project.id().to_owned();
    if let (Some(host), Some(why)) = (host, again) {
        say(host, &id, ProjectMove::Reopens { why }).await;
    }
    project.close().await;
    // the watcher's last handle: its thread is joined on the blocking pool, never on a worker
    annall::done(
        crate::clock::blocking(move |_b| drop(_watch)).await,
        "search: a project's watcher",
    );
    if let Some(host) = host {
        say(host, &id, ProjectMove::Closed { epoch }).await;
    }
}

/// Every open project ended ([`end`]): the id and the root of each.
pub(super) async fn close_all(
    projects: &Projects,
    host: Option<Arc<dyn Host>>,
    again: Option<Reopen>,
) -> Vec<(String, PathBuf)> {
    let mut ended = Vec::new();
    for slot in projects.all() {
        let host = host.clone();
        // the project's own turn: after the open or the delete that runs now
        let one = slot.turn(move |open| async move {
            let Some(o) = open else {
                return (None, None);
            };
            let named = (o.project.id().to_owned(), o.project.root().to_path_buf());
            end(host.as_deref(), o, again).await;
            (None, Some(named))
        });
        // the owner of the turns has ended: the hub stops
        ended.extend(one.await.ok().flatten());
    }
    ended
}

/// The hub's stop for search: every open project ends, then the vector caches (the projects hold them, so they end
/// after the projects), each with what is queued to it written.
pub(super) async fn end_search(
    projects: &Projects,
    host: Option<Arc<dyn Host>>,
    caches: Option<&crate::search::caches::Caches>,
) {
    close_all(projects, host, None).await;
    if let Some(caches) = caches {
        caches.close().await;
    }
}

/// An install has finished: the open projects are dropped (their embedders are formed again) and each root is opened
/// again at once, so tier 2 starts with the new engine or model rather than at the next call that names the root.
pub(super) async fn reopen(projects: &Projects, hub: Weak<Hub>) {
    let host = hub.upgrade().and_then(|h| h.host());
    // each project ends (its store closed and awaited) before any root is opened again: the new project never meets the
    // old connection on the file, whoever still holds a clone of the old one
    let ended = close_all(projects, host.clone(), Some(Reopen::EngineInstalled)).await;
    let (Some(hub), Some(host)) = (hub.upgrade(), host) else {
        return;
    };
    for (id, root) in ended {
        // a root that cannot be opened now is opened (and its error told) by the call that names it
        let open = hub.project(&*host, &root).await;
        if let Err(e) = &open {
            not_opened(&*host, &id, &root, e).await;
        }
        annall::done(open, "search: reopen a project");
    }
}

/// The project ID at ROOT, closed to be opened again, did not open: E says why. An opening that began has told it already,
/// and the hub then takes this for nothing.
pub(super) async fn not_opened(host: &dyn Host, id: &str, root: &Path, e: &Error) {
    let why = if !eitri::fs::present_async(root).await {
        OpenFail::Gone
    } else if e.code == ErrorCode::NotAllowed {
        OpenFail::Denied
    } else {
        OpenFail::Index
    };
    say(host, id, ProjectMove::NotOpened { why }).await;
}

impl Hub {
    /// The open project ID when its opening is EPOCH, in a turn of its slot: after an open that runs now, and none once it
    /// closed or opened again. For those who follow the hub's list, which names both.
    pub async fn open_of(
        &self,
        id: &str,
        epoch: u64,
    ) -> Option<Arc<crate::search::project::Project>> {
        let slot = self.projects.find(id)?;
        slot.turn(move |open| async move {
            let of = open.as_ref().filter(|o| o.epoch == epoch);
            let project = of.map(|o| o.project.clone());
            (open, project)
        })
        .await
        .ok()?
    }
}

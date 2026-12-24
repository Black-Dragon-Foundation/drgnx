//! The hub's one list of open projects ([`OpenProjects`]) and its place on the bus: each change of the list is one change
//! of the store [`straumr::PROJECTS`], published before the next event is taken. A follower reads the list on it.

use super::Front;
use crate::projects::{
    Again, Asker, CloseWhy, Event, FailKind, Holder, OpenProjects, Refused, State,
};
use hattr::host::Boxed;
use muninn::host::{OpenFail, ProjectMove, Reopen};
use runstav::wire::ErrorCode;
use std::path::Path;
use std::sync::Mutex;
use stjorn::host::{HeldBy, OpenProject, Projects};
use straumr::{Delta, Volatile};

/// The list, with its place on the bus.
pub(crate) struct Opens {
    list: Mutex<OpenProjects>,
    store: Volatile,
}

impl Opens {
    /// An empty list, on BUS as a store of this run of the hub.
    pub(crate) fn new(bus: &straumr::Bus) -> Opens {
        Opens {
            list: Mutex::default(),
            store: Volatile::new(bus, straumr::PROJECTS, urdr::new_instance()),
        }
    }

    /// The one way an event reaches the list.
    pub(crate) fn apply(&self, ev: Event) -> Result<(), Refused> {
        // the change is published while the list is held: the bus has the changes in the list's order
        let mut list = saman::lock(&self.list);
        let ids = list.transition(ev)?;
        if !ids.is_empty() {
            let ids = ids.into_iter().collect();
            self.store.transition(Delta::Projects { ids });
        }
        Ok(())
    }

    /// What F reads of the list.
    pub(crate) fn read<R>(&self, f: impl FnOnce(&OpenProjects) -> R) -> R {
        f(&saman::lock(&self.list))
    }

    /// The step M of the project ID, as the search reports it. The epoch that the project's opening has now.
    pub(crate) fn moved(&self, id: &str, m: ProjectMove) -> Result<Option<u64>, Refused> {
        let named = id.to_owned();
        match m {
            ProjectMove::Opens { root } => {
                self.apply(Event::Asked {
                    id: named.clone(),
                    root,
                    by: Asker::Need,
                })?;
                // the search opens it now
                if let Some(epoch) = self.unsent(id) {
                    self.apply(Event::Sent { id: named, epoch })?;
                }
            }
            ProjectMove::Opened { epoch } => self.apply(Event::Opened { id: named, epoch })?,
            ProjectMove::OpenFailed { epoch, why } => self.failed(named, epoch, why)?,
            ProjectMove::NotOpened { why } => {
                // only an opening that never began: one that began has told its own end
                if let Some(epoch) = self.unsent(id) {
                    self.failed(named, epoch, why)?;
                }
            }
            ProjectMove::Reopens { why } => self.apply(Event::Reopen {
                id: named,
                why: match why {
                    Reopen::DenyListMoved => Again::DenyListMoved,
                    Reopen::EngineInstalled => Again::EngineInstalled,
                    Reopen::BaseMoved => Again::BaseMoved,
                },
            })?,
            ProjectMove::Deletes => self.apply(Event::Delete { id: named })?,
            ProjectMove::Closed { epoch } => self.apply(Event::Closed { id: named, epoch })?,
        }
        Ok(self.read(|l| match l.get(id)?.state {
            State::Opening { epoch, .. }
            | State::Open { epoch, .. }
            | State::Closing { epoch, .. } => Some(epoch),
            State::Closed { .. } => None,
        }))
    }

    fn failed(&self, id: String, epoch: u64, why: OpenFail) -> Result<(), Refused> {
        let kind = match why {
            OpenFail::Gone => FailKind::Gone,
            OpenFail::Denied => FailKind::Denied,
            OpenFail::Index => FailKind::Index,
        };
        self.apply(Event::OpenFailed { id, epoch, kind })
    }

    /// The epoch of ID's opening, when the search has not begun it.
    fn unsent(&self, id: &str) -> Option<u64> {
        self.read(|l| match l.get(id)?.state {
            State::Opening {
                epoch, sent: false, ..
            } => Some(epoch),
            _ => None,
        })
    }

    /// HOLDER holds a checkout of the project ID as long as it LIVES, also while the project is closed. True: it holds, and
    /// the project is open or opens. Its end releases what it holds, so a holder that ended before the hold is looked for
    /// after it.
    pub(crate) fn hold(&self, id: &str, holder: Holder, lives: impl FnOnce() -> bool) -> bool {
        let held = Event::Hold {
            id: id.to_owned(),
            holder: holder.clone(),
        };
        if let Err(why) = self.apply(held) {
            tracing::debug!(id, "a checkout is not held: {why}");
            return false;
        }
        if lives() {
            return self.read(|l| {
                l.get(id).is_some_and(|p| match p.state {
                    State::Opening { .. }
                    | State::Open { .. }
                    | State::Closing {
                        why: CloseWhy::Again(_),
                        ..
                    } => true,
                    State::Closing { .. } | State::Closed { .. } => false,
                })
            });
        }
        let ended = Event::Release {
            id: id.to_owned(),
            holder,
        };
        annall::done(self.apply(ended), "the hold of a holder that ended");
        false
    }
}

/// The port of the followers ([`stjorn::refs`], [`laekr::streams::tap`]) over the list and the search's projects.
impl Projects for Front {
    fn open(&self) -> Vec<OpenProject> {
        self.opens.read(|list| {
            list.iter()
                .filter_map(|(id, p)| match p.state {
                    State::Open { epoch, .. } => Some(OpenProject {
                        id: id.to_owned(),
                        epoch,
                        root: p.root.clone(),
                        checkouts: p.followed().into_iter().map(Path::to_path_buf).collect(),
                    }),
                    _ => None,
                })
                .collect()
        })
    }

    fn events<'a>(
        &'a self,
        id: &'a str,
        epoch: u64,
    ) -> Boxed<'a, Option<std::sync::mpsc::Receiver<hrafn::WatchEvent>>> {
        Box::pin(async move { Some(self.search.open_of(id, epoch).await?.tap()) })
    }

    fn watch_refs<'a>(&'a self, id: &'a str, epoch: u64, branches: Vec<String>) -> Boxed<'a, ()> {
        Box::pin(async move {
            let Some(project) = self.search.open_of(id, epoch).await else {
                return;
            };
            let watched = crate::clock::blocking(move |b| {
                for branch in &branches {
                    project.watch_ref(b, branch);
                }
            });
            annall::done(watched.await, "the integration branches' ref watches");
        })
    }

    fn join<'a>(&'a self, id: &'a str, epoch: u64, tree: hrafn::TreeSpec) -> Boxed<'a, bool> {
        Box::pin(async move {
            let Some(project) = self.search.open_of(id, epoch).await else {
                return false;
            };
            crate::clock::blocking(move |b| {
                // the watcher has the index's base from its start, under a key of its own
                if eitri::fs::canonicalize(b, &tree.root).is_ok_and(|r| r == project.base_root()) {
                    return true;
                }
                let at = tree.root.clone();
                match project.add_tree(b, tree) {
                    Ok(()) => true,
                    Err(e) => {
                        tracing::warn!("search: {} runs unwatched: {e}", at.display());
                        false
                    }
                }
            })
            .await
            .unwrap_or(false)
        })
    }

    fn hold<'a>(&'a self, checkout: &'a Path, by: HeldBy) -> Boxed<'a, bool> {
        Box::pin(async move {
            let project = match self.search.project(self, checkout).await {
                Ok(project) => project.id().to_owned(),
                Err(e) => {
                    tracing::debug!(
                        "search: {} is not followed now: {}",
                        checkout.display(),
                        e.message
                    );
                    // it is followed when its project opens, so the hold is known from now on
                    let named = muninn::search::project::project_id(&self.door(), checkout).await;
                    let Ok((root, id)) = named else {
                        return false;
                    };
                    // a project whose opening never began (a deny file that is broken from the hub's start) gets its
                    // entry here
                    let unopened = Event::Unopened {
                        id: id.clone(),
                        root,
                        kind: if e.code == ErrorCode::NotAllowed {
                            FailKind::Denied
                        } else {
                            FailKind::Index
                        },
                    };
                    annall::done(self.opens.apply(unopened), "a project that did not open");
                    id
                }
            };
            let checkout = checkout.to_path_buf();
            match by {
                HeldBy::Session(id) => {
                    let holder = Holder::Session {
                        id: id.clone(),
                        checkout,
                    };
                    let lives = || self.core.agents.find_cell(&id).is_ok();
                    self.opens.hold(&project, holder, lives)
                }
                HeldBy::Conn(conn) => {
                    let holder = Holder::Editor { conn, checkout };
                    let lives = || super::lock_conns(&self.conns).contains_key(&conn);
                    self.opens.hold(&project, holder, lives)
                }
            }
        })
    }

    fn release(&self, sid: &str) {
        let ended = Event::SessionGone {
            session: sid.to_owned(),
        };
        annall::done(self.opens.apply(ended), "the holds of a session that ended");
    }
}

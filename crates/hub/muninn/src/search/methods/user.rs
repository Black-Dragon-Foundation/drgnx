//! What the user set for an index (`search/pause`, `search/resume`, `search/stop`), open or closed.
//!
//! The change of one root is one turn of its project's slot. In the turn it is certain whether the project is open: an open
//! project changes its own state ([`Project::pause`], `resume`, `stop`), and the row of a closed one is written while no
//! project can open. A look from outside a turn cannot tell the two apart ([`super::slots::Slot::peek`] gives none while
//! any call on an open project has its turn).
//!
//! - **The wait.** A change waits for the turns before it. The turn of a call on an open project only gives it its
//!   settings and awaits nothing; the turn of an open lasts as long as the open (git, the store, the file list), and the
//!   change holds after it. Only the caller waits: its connection's next request, no thread and no other connection.
//!   When its turn is not free at once, one `notice` for each root and call names the root and what runs before it
//!   ([`super::slots::Slot::doing`]).
//! - **No turn waits for itself.** What a turn of this module calls (`Project::pause`, `resume`, `stop`,
//!   [`manage::set_closed`]) is in `muninn`, which knows no slots. Nothing called in a turn may ask for a turn of the
//!   same slot ([`Hub::project`], [`Hub::manage`]): it would wait for ever.

use super::{Hub, Open, error, internal, project_error, project_id};
use crate::host::Host;
use crate::search::manage::{self, UserState};
use crate::search::project::{META_BASE_ROOT, Project};
use runstav::methods::search as w;
use runstav::paths;
use runstav::wire::{Error, ErrorCode};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Where a change of the user's state was written.
enum Changed {
    /// By the open project.
    Open(Arc<Project>),
    /// To the store of a root whose project is closed.
    Closed,
    /// Nowhere: the root has no store (it was deleted before the change's turn).
    Gone,
}

impl Hub {
    /// `search/pause`, `resume`, `stop` (VERB) of P's root, or of every root with `all`. The answer comes after each
    /// root's change is in its store. The roots change at the same time, so a root whose turn is late delays the answer and
    /// no other root. One that cannot be changed is an error that names it, after every other root was changed.
    pub(super) async fn manage(
        &self,
        host: &dyn Host,
        verb: &'static str,
        p: w::ManageParams,
    ) -> Result<w::ManageAnswer, Error> {
        if (p.all == Some(true)) == p.root.is_some() {
            return Err(error(
                ErrorCode::InvalidParams,
                "a root or all, one of them",
                Some("root"),
            ));
        }
        let user = match verb {
            "pause" => UserState::Paused,
            "stop" => UserState::Stopped,
            _ => UserState::On,
        };
        let dirs = self.dirs()?;
        let state = paths::state_dir(&dirs.env);
        if let Some(root) = &p.root {
            let root = Path::new(root.as_str());
            let id = self.indexed(host, root).await?;
            let open = match self.change(host, verb, &id, Some(root), user).await? {
                Changed::Open(project) => Some(project),
                // a resume goes on now, so it opens its root
                Changed::Closed if user == UserState::On => Some(self.project(host, root).await?),
                Changed::Closed => None,
                Changed::Gone => {
                    return Err(error(
                        ErrorCode::InvalidParams,
                        "no index of this root",
                        Some("root"),
                    ));
                }
            };
            let info = self.root_info(&state, &id, open, true).await;
            return Ok(w::ManageAnswer {
                roots: info.into_iter().collect(),
            });
        }
        let Some(bound) = self.host() else {
            return Err(internal("search: the hub is not bound to its host"));
        };
        let ids = dirs.caches.stores_async().await.map_err(internal)?;
        let asked: Vec<_> = ids
            .into_iter()
            .map(|id| {
                let (host, named) = (bound.clone(), id.clone());
                let me = self.this.upgrade();
                let change = crate::clock::spawn("search:user-state", async move {
                    let Some(hub) = me else {
                        return Err(internal("search: the hub has ended"));
                    };
                    hub.change(&*host, verb, &named, None, user).await
                });
                (id, change)
            })
            .collect();
        let (mut roots, mut failed) = (Vec::new(), Vec::new());
        let all = asked.len();
        for (id, change) in asked {
            let open = match change.await.map_err(internal).and_then(|changed| changed) {
                Ok(Changed::Open(project)) => Some(project),
                Ok(Changed::Closed) => None,
                Ok(Changed::Gone) => continue,
                Err(e) => {
                    let info = self.root_info(&state, &id, None, true).await;
                    failed.push(format!("{}: {}", info.map_or(id, |i| i.root), e.message));
                    continue;
                }
            };
            roots.extend(self.root_info(&state, &id, open, true).await);
        }
        if !failed.is_empty() {
            return Err(internal(format!(
                "{verb}: {} of {all} indexes could not be changed, the others were: {}",
                failed.len(),
                failed.join("; ")
            )));
        }
        Ok(w::ManageAnswer { roots })
    }

    /// The id of ROOT's project, whose store exists: a root that was never indexed is opened, as every other call does.
    async fn indexed(&self, host: &dyn Host, root: &Path) -> Result<String, Error> {
        let (_, id) = project_id(host, root).await.map_err(|e| {
            error(
                ErrorCode::InvalidParams,
                format!("{}: {e}", root.display()),
                Some("root"),
            )
        })?;
        let state = paths::state_dir(&self.dirs()?.env);
        if !eitri::fs::present_async(&hrafn::CodeStore::path_of(&state, &id)).await {
            self.project(host, root).await?;
        }
        Ok(id)
    }

    /// The user's state of project ID is USER, in its store when this returns: one turn of the project's slot. When the turn
    /// is not free at once, one notice says that the VERB of the index of ROOT (read from its store when none is given)
    /// waits, and for what.
    async fn change(
        &self,
        host: &dyn Host,
        verb: &'static str,
        id: &str,
        root: Option<&Path>,
        user: UserState,
    ) -> Result<Changed, Error> {
        let dirs = self.dirs()?;
        let (caches, parsers, named) = (dirs.caches.clone(), dirs.parsers.clone(), id.to_owned());
        let file = hrafn::CodeStore::path_of(&paths::state_dir(&dirs.env), id);
        let store = file.clone();
        let slot = self.projects.slot(id);
        let (ahead, turn) = slot.ask(move |open: Option<Open>| async move {
            let Some(open) = open else {
                if !eitri::fs::present_async(&file).await {
                    return (None, Ok(Changed::Gone));
                }
                let written = manage::set_closed(&caches, &named, parsers, user).await;
                return (None, written.map(|()| Changed::Closed).map_err(internal));
            };
            let project = open.project.clone();
            let changed = match user {
                UserState::Paused => project.pause().await,
                UserState::Stopped => project.stop().await,
                UserState::On => project.resume().await,
            };
            let changed = changed.map(|()| Changed::Open(project));
            (Some(open), changed.map_err(project_error))
        });
        let say = async {
            let Some(work) = ahead else { return };
            let root = match root {
                Some(root) => root.display().to_string(),
                None => root_of(store).await.unwrap_or_else(|| id.to_owned()),
            };
            host.broadcast(
                "notice",
                json!({
                    "source": "hub", "level": "info", "key": format!("index-wait:{id}"), "life": "event",
                    "text": format!("The {verb} of the index of {root} waits: {work}."),
                }),
            );
        };
        // the turn is polled first, so it has its place in the queue before the notice goes out
        let (changed, ()) = tokio::join!(biased; turn, say);
        changed.map_err(|e| internal(format!("search: the project's turn: {e}")))?
    }
}

/// The root that the store FILE is of, none when it does not say.
async fn root_of(file: PathBuf) -> Option<String> {
    crate::clock::blocking(move |_b| {
        let c = urdr::open_probe(&file).ok()?;
        urdr::meta(&c, META_BASE_ROOT).ok().flatten()
    })
    .await
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests {
    //! The real search, with real projects and stores.
    //!
    //! test-pattern: handshake (C): the turn of a project waits on a channel that the test holds; each wait is bounded.

    use super::super::engine::tests::repo;
    use super::super::kit_tests::{FakeHost, rig};
    use super::super::slots::Slot;
    use super::super::{Hub, Open, opens::close_all};
    use crate::search::manage::{META_STATE, PauseWhy, RootState};
    use crate::search::project::Project;
    use runstav::methods::search as w;
    use runstav::types::AbsPath;
    use runstav::wire::Error;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::oneshot;

    const BOUND: Duration = Duration::from_secs(20);

    /// F with the hub, its host and N roots, each a git repository with one commit. No root is open.
    fn with_roots(n: usize, f: impl AsyncFnOnce(&Arc<Hub>, &Arc<FakeHost>, &[PathBuf])) {
        saman::entry(|b| {
            saman::Executor::new(2).unwrap().block_on(async move {
                let dir = tempfile::tempdir().unwrap();
                let (hub, host, _runtime, _kept) = rig(dir.path()).await;
                let roots: Vec<PathBuf> = (0..n)
                    .map(|i| repo(b, &dir.path().join(format!("r{i}"))))
                    .collect();
                f(&hub, &host, &roots).await;
                hub.close_projects().await;
                host.end().await;
            })
        })
        .unwrap();
    }

    /// The project of ROOT, open and indexed: a later pass finds no change, so it ends no stop.
    async fn opened(hub: &Hub, host: &Arc<FakeHost>, root: &Path) -> Arc<Project> {
        let p = hub.project(&**host, root).await.unwrap();
        p.refresh_now().await.unwrap();
        p
    }

    fn every_root() -> w::ManageParams {
        w::ManageParams {
            root: None,
            all: Some(true),
        }
    }

    fn one_root(root: &Path) -> w::ManageParams {
        w::ManageParams {
            root: Some(AbsPath::new(root.to_string_lossy().into_owned()).unwrap()),
            all: None,
        }
    }

    /// What P's store keeps of the user's state.
    async fn kept(p: &Project) -> Option<String> {
        p.store().meta_get(META_STATE).await.unwrap()
    }

    /// A turn of a project's slot that runs until [`HeldTurn::release`] (an open, a query: any call on the project).
    struct HeldTurn {
        release: oneshot::Sender<()>,
        ended: saman::Task<villa::Result<()>>,
    }

    impl HeldTurn {
        async fn of(slot: &Arc<Slot<Open>>) -> HeldTurn {
            HeldTurn::doing(slot, None).await
        }

        /// One that says that it does WORK.
        async fn doing(slot: &Arc<Slot<Open>>, work: Option<&'static str>) -> HeldTurn {
            let (release, released) = oneshot::channel::<()>();
            let (running, runs) = oneshot::channel::<()>();
            let slot = slot.clone();
            let ended = saman::spawn("test-hold-turn", async move {
                let held = slot.clone();
                slot.turn(move |open| async move {
                    if let Some(work) = work {
                        held.doing(work);
                    }
                    saman::delivered(running.send(()), "the test's start");
                    released.await.unwrap();
                    (open, ())
                })
                .await
            });
            stund::timeout(BOUND, runs)
                .await
                .expect("the turn begins")
                .unwrap();
            HeldTurn { release, ended }
        }

        async fn release(self) {
            self.release.send(()).unwrap();
            self.ended.await.unwrap().unwrap();
        }
    }

    /// The texts of the notices about a wait for an index that the hub broadcast to HOST since the last look.
    fn waits(host: &FakeHost) -> Vec<String> {
        std::mem::take(&mut *saman::lock(&host.said))
            .into_iter()
            .filter(|(event, data)| {
                event == "notice"
                    && data["key"]
                        .as_str()
                        .is_some_and(|k| k.starts_with("index-wait:"))
            })
            .map(|(_, data)| data["text"].as_str().unwrap().to_owned())
            .collect()
    }

    /// The texts of the notices of CALL, which waits for a turn that the test holds, as soon as there is one.
    async fn said_during(
        host: &FakeHost,
        call: &mut (impl Future<Output = Result<w::ManageAnswer, Error>> + Unpin),
    ) -> Vec<String> {
        let said = async {
            loop {
                let said = waits(host);
                if !said.is_empty() {
                    return said;
                }
                tokio::task::yield_now().await;
            }
        };
        stund::timeout(BOUND, async {
            tokio::select! {
                answer = call => panic!("an answer before the turn ended: {answer:?}"),
                said = said => said,
            }
        })
        .await
        .expect("a call that waits says so")
    }

    /// A stop that waits for the open of its root says it while it waits, once, with the root and what it waits for. One
    /// that need not wait says nothing.
    #[test]
    fn a_stop_that_waits_says_for_what_once() {
        with_roots(1, async |hub, host, roots| {
            let p = opened(hub, host, &roots[0]).await;
            let slot = hub.projects.slot(p.id());
            let held = HeldTurn::doing(&slot, Some("the project opens")).await;
            let mut stop = Box::pin(hub.manage(&**host, "stop", one_root(&roots[0])));
            let said = said_during(host, &mut stop).await;
            held.release().await;
            stund::timeout(BOUND, stop)
                .await
                .expect("the stop ends")
                .unwrap();
            assert_eq!(said.len(), 1, "{said:?}");
            let root = roots[0].display().to_string();
            assert!(said[0].contains(&root), "{root} is not named: {said:?}");
            assert!(said[0].contains("stop"), "the call: {said:?}");
            assert!(said[0].contains("the project opens"), "why: {said:?}");
            assert_eq!(waits(host), [""; 0], "said again");
            hub.manage(&**host, "resume", one_root(&roots[0]))
                .await
                .unwrap();
            assert_eq!(waits(host), [""; 0], "a call that need not wait");
        });
    }

    /// Of every root, only the one whose turn runs is named; a turn that did not say what it does is a call on the project.
    #[test]
    fn a_stop_of_every_root_names_only_the_root_it_waits_for() {
        with_roots(2, async |hub, host, roots| {
            let busy = opened(hub, host, &roots[0]).await;
            let free = opened(hub, host, &roots[1]).await;
            let held = HeldTurn::of(&hub.projects.slot(busy.id())).await;
            let mut stop = Box::pin(hub.manage(&**host, "stop", every_root()));
            let mut said = said_during(host, &mut stop).await;
            held.release().await;
            stund::timeout(BOUND, stop)
                .await
                .expect("the stop ends")
                .unwrap();
            said.extend(waits(host));
            assert_eq!(said.len(), 1, "{said:?}");
            let root = busy.root().display().to_string();
            assert!(said[0].contains(&root), "{root} is not named: {said:?}");
            assert!(said[0].contains("another call"), "why: {said:?}");
            let root = free.root().display().to_string();
            assert!(!said[0].contains(&root), "{root} is named: {said:?}");
        });
    }

    /// The two long turns say what they do: the open, and the delete. A call on an open project says nothing.
    #[test]
    fn an_open_and_a_delete_say_what_they_do() {
        with_roots(1, async |hub, host, roots| {
            let p = opened(hub, host, &roots[0]).await;
            let slot = hub.projects.slot(p.id());
            hub.project(&**host, &roots[0]).await.unwrap();
            assert_eq!(*saman::lock(&slot.said), ["the project opens"]);
            drop(p);
            let delete = w::DeleteParams {
                root: AbsPath::new(roots[0].to_string_lossy().into_owned()).unwrap(),
                confirm: true,
            };
            hub.delete(&**host, delete).await.unwrap();
            assert_eq!(
                *saman::lock(&slot.said),
                ["the project opens", "the index is deleted"]
            );
        });
    }

    /// A question about a project whose open takes long (after an update its index is changed and checked) does not wait in
    /// silence: it gets the reason, and the open goes on. The question after it has its answer.
    #[test]
    fn a_question_to_a_project_that_opens_for_long_is_told_so() {
        with_roots(1, async |hub, host, roots| {
            let p = opened(hub, host, &roots[0]).await;
            let slot = hub.projects.slot(p.id());
            let held = HeldTurn::doing(&slot, Some("the project opens")).await;
            let q = || {
                serde_json::from_value::<w::QueryParams>(
                    serde_json::json!({ "root": roots[0], "text": "alpha", "mode": "text" }),
                )
                .unwrap()
            };
            let (first, second) = (q(), q());
            let e = stund::timeout(BOUND, hub.query(&**host, &first))
                .await
                .expect("the question does not wait for the open")
                .expect_err("the project is not open");
            assert!(
                e.message.contains("the project opens (") && e.message.contains(" s now)"),
                "{}",
                e.message
            );
            assert!(e.message.contains("ask again"), "{}", e.message);
            held.release().await;
            hub.query(&**host, &second).await.unwrap();
        });
    }

    /// `ok` to a stop of every root means that each root is stopped, also one whose turn runs at the time of the call: its
    /// project is open, and its state is only out of its slot. (The fault: the row was written behind the open project,
    /// which went on and wrote over the row at its next change.)
    #[test]
    fn a_stop_of_every_root_during_a_turn_of_an_open_project_holds() {
        with_roots(1, async |hub, host, roots| {
            let p = opened(hub, host, &roots[0]).await;
            let slot = hub.projects.slot(p.id());
            let held = HeldTurn::of(&slot).await;
            let mut asked = slot.asked.subscribe();
            let mut stop = Box::pin(hub.manage(&**host, "stop", every_root()));
            // the stop waits for the turn, or it has ended without it
            let early = stund::timeout(BOUND, async {
                tokio::select! {
                    answer = &mut stop => Some(answer),
                    _ = asked.changed() => None,
                }
            })
            .await
            .expect("the stop asks for its turn or ends");
            held.release().await;
            let answer = match early {
                Some(answer) => answer,
                None => stund::timeout(BOUND, stop).await.expect("the stop ends"),
            }
            .unwrap();
            assert_eq!(p.state(), RootState::Stopped, "the stop was lost");
            assert_eq!(kept(&p).await.as_deref(), Some("stopped"));
            assert_eq!(answer.roots.len(), 1);
            assert_eq!(answer.roots[0].state, w::IndexState::Stopped);
            assert!(answer.roots[0].open, "the project is open");
            // the next change of the pair keeps it
            p.index_now().await.unwrap();
            assert_eq!(kept(&p).await.as_deref(), Some("stopped now"));
        });
    }

    /// A root whose turn runs long delays only its own stop: the other root is stopped meanwhile, whichever of the two is
    /// the first of the list.
    #[test]
    fn a_root_whose_turn_runs_does_not_delay_the_stop_of_another() {
        with_roots(2, async |hub, host, roots| {
            let (a, b) = (
                opened(hub, host, &roots[0]).await,
                opened(hub, host, &roots[1]).await,
            );
            for (busy, free) in [(&a, &b), (&b, &a)] {
                hub.manage(&**host, "resume", every_root()).await.unwrap();
                let held = HeldTurn::of(&hub.projects.slot(busy.id())).await;
                let slot = hub.projects.slot(free.id());
                let mut stop = Box::pin(hub.manage(&**host, "stop", every_root()));
                let stopped = async {
                    while free.state() != RootState::Stopped {
                        slot.turn(|open| async move { (open, ()) }).await.unwrap();
                        tokio::task::yield_now().await;
                    }
                };
                let early = stund::timeout(BOUND, async {
                    tokio::select! {
                        answer = &mut stop => Some(answer),
                        () = stopped => None,
                    }
                })
                .await
                .expect("the free root is stopped while the other's turn runs");
                assert!(early.is_none(), "an answer before the busy root is stopped");
                held.release().await;
                let answer = stund::timeout(BOUND, stop).await.expect("the stop ends");
                assert_eq!(answer.unwrap().roots.len(), 2);
                assert_eq!(busy.state(), RootState::Stopped);
            }
        });
    }

    /// The change of a closed index is written to its store and opens no project; the next open has it.
    #[test]
    fn a_pause_of_a_closed_index_is_kept_and_opens_nothing() {
        with_roots(1, async |hub, host, roots| {
            let id = opened(hub, host, &roots[0]).await.id().to_owned();
            close_all(&hub.projects, hub.host(), None).await;
            let answer = hub
                .manage(&**host, "pause", one_root(&roots[0]))
                .await
                .unwrap();
            assert_eq!(answer.roots.len(), 1);
            assert!(!answer.roots[0].open, "the pause opened the project");
            assert!(hub.opened(&id).is_none());
            let p = hub.project(&**host, &roots[0]).await.unwrap();
            assert_eq!(p.state(), RootState::Paused(PauseWhy::User));
        });
    }

    /// One root that cannot be changed is an error that names it, and the other root is changed all the same.
    #[test]
    fn a_root_that_cannot_be_stopped_is_named_and_the_other_is_stopped() {
        with_roots(2, async |hub, host, roots| {
            let (a, b) = (
                opened(hub, host, &roots[0]).await,
                opened(hub, host, &roots[1]).await,
            );
            // the bad one is the first of the list, which is sorted by id
            let (bad, good) = if a.id() < b.id() { (a, b) } else { (b, a) };
            let closer = bad.store().closer();
            crate::clock::blocking(move |_b| closer.close())
                .await
                .unwrap();
            let e = hub
                .manage(&**host, "stop", every_root())
                .await
                .expect_err("a root whose store is closed cannot be stopped");
            assert_eq!(good.state(), RootState::Stopped, "the other root");
            let root = bad.root().display().to_string();
            assert!(e.message.contains(&root), "{root} is not named: {e:?}");
            let root = good.root().display().to_string();
            assert!(!e.message.contains(&root), "{root} is named: {e:?}");
        });
    }
}

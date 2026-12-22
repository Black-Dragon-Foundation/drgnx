//! What the user set for an index (`search/pause`, `search/resume`, `search/stop`), open or closed.

#[cfg(test)]
mod tests {
    //! A real front and the real search, with real projects and stores.
    //!
    //! test-pattern: handshake (C): the turn of a project waits on a channel that the test holds; each wait is bounded.

    use super::super::engine::tests::{repo, rig};
    use super::super::slots::Slot;
    use super::super::{Open, close_all};
    use crate::front::Front;
    use crate::search::manage::{META_STATE, PauseWhy, RootState};
    use crate::search::project::Project;
    use runstav::methods::search as w;
    use runstav::types::AbsPath;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::oneshot;

    const BOUND: Duration = Duration::from_secs(20);

    /// F with a front and N roots, each a git repository with one commit. No root is open.
    fn with_roots(n: usize, f: impl AsyncFnOnce(&Arc<Front>, &[PathBuf])) {
        saman::entry(|b| {
            saman::Executor::new(2).unwrap().block_on(async move {
                let dir = tempfile::tempdir().unwrap();
                let (front, _runtime, _kept) = rig(dir.path()).await;
                let roots: Vec<PathBuf> = (0..n)
                    .map(|i| repo(b, &dir.path().join(format!("r{i}"))))
                    .collect();
                f(&front, &roots).await;
                front.search.close_projects().await;
                front.end_now().await;
            })
        })
        .unwrap();
    }

    /// The project of ROOT, open and indexed: a later pass finds no change, so it ends no stop.
    async fn opened(front: &Front, root: &Path) -> Arc<Project> {
        let p = front.search.project(front, root).await.unwrap();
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
            let (release, released) = oneshot::channel::<()>();
            let (running, runs) = oneshot::channel::<()>();
            let slot = slot.clone();
            let ended = saman::spawn("test-hold-turn", async move {
                slot.turn(move |open| async move {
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

    /// `ok` to a stop of every root means that each root is stopped, also one whose turn runs at the time of the call: its
    /// project is open, and its state is only out of its slot. (The fault: the row was written behind the open project,
    /// which went on and wrote over the row at its next change.)
    #[test]
    fn a_stop_of_every_root_during_a_turn_of_an_open_project_holds() {
        with_roots(1, async |front, roots| {
            let p = opened(front, &roots[0]).await;
            let slot = front.search.projects.slot(p.id());
            let held = HeldTurn::of(&slot).await;
            let mut asked = slot.asked.subscribe();
            let mut stop = Box::pin(front.search.manage(front, "stop", every_root()));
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
        with_roots(2, async |front, roots| {
            let (a, b) = (
                opened(front, &roots[0]).await,
                opened(front, &roots[1]).await,
            );
            for (busy, free) in [(&a, &b), (&b, &a)] {
                front
                    .search
                    .manage(front, "resume", every_root())
                    .await
                    .unwrap();
                let held = HeldTurn::of(&front.search.projects.slot(busy.id())).await;
                let slot = front.search.projects.slot(free.id());
                let mut stop = Box::pin(front.search.manage(front, "stop", every_root()));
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
        with_roots(1, async |front, roots| {
            let id = opened(front, &roots[0]).await.id().to_owned();
            close_all(&front.search.projects).await;
            let answer = front
                .search
                .manage(front, "pause", one_root(&roots[0]))
                .await
                .unwrap();
            assert_eq!(answer.roots.len(), 1);
            assert!(!answer.roots[0].open, "the pause opened the project");
            assert!(front.search.opened(&id).is_none());
            let p = front.search.project(front, &roots[0]).await.unwrap();
            assert_eq!(p.state(), RootState::Paused(PauseWhy::User));
        });
    }

    /// One root that cannot be changed is an error that names it, and the other root is changed all the same.
    #[test]
    fn a_root_that_cannot_be_stopped_is_named_and_the_other_is_stopped() {
        with_roots(2, async |front, roots| {
            let (a, b) = (
                opened(front, &roots[0]).await,
                opened(front, &roots[1]).await,
            );
            // the bad one is the first of the list, which is sorted by id
            let (bad, good) = if a.id() < b.id() { (a, b) } else { (b, a) };
            let closer = bad.store().closer();
            crate::clock::blocking(move |_b| closer.close())
                .await
                .unwrap();
            let e = front
                .search
                .manage(front, "stop", every_root())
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

//! Whether a question can have a complete answer now ([`Hub::can_answer`]): what a caller asks before it sends somebody
//! here in place of the files, on each tool call of an agent. It opens no project before it answers, so asking costs little.
//!
//! On a "no" for a project that is not open, it opens the project in the background: who gets the "no" goes to the files, so
//! after a start of the hub no question would ever come and open it. Only a project that has an index which its user did not
//! stop. The hub's list of open projects lets one opening begin, however many ask, and none after one that failed
//! ([`crate::host::ProjectMove::OpensUnasked`]); its reason is then the answer.

use super::denied::refuses;
use super::opens::Opening;
use super::{Error, Host, Hub, internal, project_id};
use crate::index::CanAnswer;
use crate::search::checkout;
use crate::search::manage::{UserState, user_state_of};
use crate::search::project::Project;
use runstav::paths;
use std::path::{Path, PathBuf};
use std::sync::Arc;

impl Hub {
    /// Whether the question Q has a complete answer now; else why not, in words.
    pub(crate) async fn can_answer(&self, host: &dyn Host, q: CanAnswer) -> Result<(), String> {
        let project = match self.open_at(&q.root).await {
            Some(project) => project,
            None => {
                let (root, id) = project_id(host, &q.root).await.map_err(|e| e.to_string())?;
                let Some(project) = self.opened(&id) else {
                    return Err(match self.open_unasked(q, root, &id).await {
                        Ok(()) => {
                            "the index of this project is not open: it is being opened now".into()
                        }
                        Err(why) => format!("the index of this project is not open: {why}"),
                    });
                };
                project
            }
        };
        project
            .can_answer(&q, host.is_touched(&q.root))
            .await
            .map_err(|e| e.to_string())?
    }

    /// The open project whose checkout, or worktree of it, ROOT is. The hub holds which projects are open, so this asks
    /// git nothing; which project a folder is (`project_id`) is git's to say, and is asked only when none is open.
    async fn open_at(&self, root: &Path) -> Option<Arc<Project>> {
        let at = root.to_path_buf();
        let main = crate::clock::blocking(move |b| checkout::place(b, &at).map(|p| p.main))
            .await
            .ok()??;
        self.open_of_main(&main)
    }

    /// Whether the open index of ROOT's checkout has the file PATH (`search/why` with `held`), from its rows: no git
    /// runs. None when nothing is known: the project is not open, or its view of the worktree is not ready. That is not
    /// "not held": `change` reaches the file, so a hook's refusal of an edit stands.
    pub(super) async fn holds(
        &self,
        host: &dyn Host,
        root: &Path,
        path: &str,
    ) -> Result<Option<bool>, Error> {
        let Some(project) = self.open_at(root).await else {
            return Ok(None);
        };
        let found = project.holds(root, path, host.is_touched(root)).await;
        found.map_err(|e| internal(e.to_string()))
    }

    /// The open project whose main checkout is MAIN, by its real path: from the open projects, no store is read.
    pub(crate) fn open_of_main(&self, main: &Path) -> Option<Arc<Project>> {
        self.projects
            .all()
            .iter()
            .filter_map(|slot| slot.peek(|o| o.project.clone()))
            .find(|p| p.root() == main)
    }

    /// Opens the project ID, whose main checkout is ROOT, in the background, for the questions after Q; the error says why
    /// not.
    async fn open_unasked(&self, q: CanAnswer, root: PathBuf, id: &str) -> Result<(), String> {
        let list = self.deny().await.map_err(|e| e.message)?;
        let dirs = self.dirs().map_err(|e| e.message)?;
        match user_state_of(&paths::state_dir(&dirs.env), id).await {
            None => return Err("it has none yet, and the first question about it makes one".into()),
            Some(UserState::Stopped) => return Err("the user stopped it".into()),
            Some(UserState::On | UserState::Paused) => {}
        }
        if refuses(&list, &root).await {
            return Err("the user's list of blocked files refuses its folder".into());
        }
        let (Some(host), Some(me)) = (self.host(), self.this.upgrade()) else {
            return Err("the hub stops".into());
        };
        let opening = Opening::unasked(host.clone(), id, &root).await?;
        self.shots.spawn("search:open-unasked", async move {
            let open = me.project(&*host, &root).await;
            opening.left_to(&open);
            // a question about a worktree has that one opened too
            let asked = match open {
                Ok(p) => p
                    .can_answer(&q, host.is_touched(&q.root))
                    .await
                    .map_err(|e| villa::Error::io(e.to_string())),
                Err(e) => Err(villa::Error::io(e.message)),
            };
            if let Err(e) = asked {
                tracing::warn!("search: {} is not opened: {e}", root.display());
            }
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: handshake (C): an opening in the background is waited for by the step that it tells the host; each wait
    //! is bounded.
    use super::super::kit_tests::{FakeHost, repo, rig};
    use super::*;
    use crate::host::{OpenFail, ProjectMove};
    use crate::index::AnswerOp;
    use crate::search::manage::set_closed;
    use std::time::Duration;

    /// F with a hub, its host, and the project of a repository that was open and is closed, as after a start of the hub.
    fn with_known(f: impl AsyncFnOnce(&Arc<Hub>, &Arc<FakeHost>, &Path, &str)) {
        saman::entry(|b| {
            saman::Executor::new(2).unwrap().block_on(async move {
                let dir = tempfile::tempdir().unwrap();
                let (hub, host, _runtime, _kept) = rig(dir.path()).await;
                let root = repo(b, dir.path());
                let id = hub.project(&*host, &root).await.unwrap().id().to_owned();
                super::super::opens::close_all(&hub.projects, None, None).await;
                saman::lock(&host.moves).clear();
                f(&hub, &host, &root, &id).await;
                hub.close_projects().await;
                host.end().await;
            })
        })
        .unwrap();
    }

    async fn ask(hub: &Hub, host: &FakeHost, root: &Path) -> Result<(), String> {
        let q = CanAnswer {
            root: root.to_path_buf(),
            op: AnswerOp::Read,
            paths: vec!["a.txt".into()],
            names: Vec::new(),
        };
        hub.can_answer(host, q).await
    }

    /// Why the project of ROOT is not open, as the question is told it.
    async fn closed(hub: &Hub, host: &FakeHost, root: &Path) -> String {
        let why = ask(hub, host, root).await.expect_err("nothing is open");
        assert!(why.contains("is not open"), "{why}");
        why
    }

    /// Waits until the search told HOST a step that IS says yes to.
    async fn told(host: &FakeHost, is: impl Fn(&ProjectMove) -> bool) {
        let mut moved = host.moved.subscribe();
        stund::timeout(Duration::from_secs(20), async {
            while !saman::lock(&host.moves).iter().any(&is) {
                moved.changed().await.unwrap();
            }
        })
        .await
        .expect("the step is told");
    }

    fn unasked(host: &FakeHost) -> usize {
        let moves = saman::lock(&host.moves);
        let of = |m: &&ProjectMove| matches!(m, ProjectMove::OpensUnasked { .. });
        moves.iter().filter(of).count()
    }

    /// Catches: an agent that begins with grep after a start of the hub, and never gets the search. The first question says
    /// no and has the project opened, with no other call; the next one is the project's to answer.
    #[test]
    fn to_ask_about_a_known_project_opens_it_for_the_next_question() {
        with_known(async |hub, host, root, id| {
            let why = closed(hub, host, root).await;
            assert!(why.contains("it is being opened now"), "{why}");
            assert_eq!(unasked(host), 1);
            told(host, |m| matches!(m, ProjectMove::Opened { .. })).await;
            let slot = hub.projects.find(id).unwrap();
            assert!(slot.turn(async |o| (o, ())).await.is_ok());
            assert!(hub.opened(id).is_some());
            // its first pass can still run: whatever it says, it is the project that says it
            let said = format!("{:?}", ask(hub, host, root).await);
            assert!(!said.contains("is not open"), "{said}");
            assert_eq!(unasked(host), 1, "an open project is opened");
        });
    }

    /// Catches: an index that nobody asked for, of each repository that an agent works in.
    #[test]
    fn to_ask_about_a_repository_without_an_index_makes_none() {
        saman::entry(|b| {
            saman::Executor::new(2).unwrap().block_on(async move {
                let dir = tempfile::tempdir().unwrap();
                let (hub, host, _runtime, _kept) = rig(dir.path()).await;
                let root = repo(b, dir.path());
                let why = closed(&hub, &host, &root).await;
                assert!(why.contains("it has none yet"), "{why}");
                assert_eq!(unasked(&host), 0);
                hub.close_projects().await;
                host.end().await;
            })
        })
        .unwrap();
    }

    /// Catches: a project that its user stopped, and that opens again because an agent works in it. One that is paused
    /// opens: a pause holds the vectors, and the rows go on.
    #[test]
    fn a_project_that_the_user_stopped_stays_closed() {
        with_known(async |hub, host, root, id| {
            let set = async |state| {
                let dirs = hub.dirs().unwrap();
                set_closed(&dirs.caches, id, dirs.parsers.clone(), state)
                    .await
                    .unwrap();
            };
            set(UserState::Stopped).await;
            let why = closed(hub, host, root).await;
            assert!(why.contains("the user stopped it"), "{why}");
            assert_eq!(unasked(host), 0);
            set(UserState::Paused).await;
            closed(hub, host, root).await;
            assert_eq!(unasked(host), 1);
            told(host, |m| matches!(m, ProjectMove::Opened { .. })).await;
        });
    }

    /// Catches: an opening that is tried at each question, and one that the hub's list has for ever. The list's refusal is
    /// the answer and nothing opens; an error before the project's own open began is told.
    #[test]
    fn an_opening_that_the_hub_refuses_or_that_fails_is_told() {
        with_known(async |hub, host, root, id| {
            *saman::lock(&host.refuses) = Some("its index cannot be opened".into());
            let why = closed(hub, host, root).await;
            assert!(why.contains("its index cannot be opened"), "{why}");
            assert!(hub.opened(id).is_none() && saman::lock(&host.moves).is_empty());
            *saman::lock(&host.refuses) = None;

            let settings = root.join(".drgnx/settings.toml");
            crate::clock::blocking(move |b| {
                eitri::fs::create_dir_all(b, settings.parent().unwrap()).unwrap();
                eitri::fs::write(b, &settings, "search.off = \"no such value\"\n").unwrap();
            })
            .await
            .unwrap();
            host.settings.refresh().await;
            closed(hub, host, root).await;
            let failed = ProjectMove::OpenFailed {
                epoch: 2,
                why: OpenFail::Index,
            };
            told(host, |m| *m == failed).await;
            assert!(hub.opened(id).is_none());
        });
    }
}

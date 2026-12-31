//! Whether the rows can answer a question completely, read from the state that there is: the store's rows, the state of the
//! passes and the record of each checkout (`track`). It lists nothing, starts no pass and waits for none; the gate
//! (`gate`) does that when the question itself comes. So a "no" can be a "yes" a moment later, and a "yes" is of the rows
//! that a question finds.
//!
//! One thing it starts, after the answer: a worktree that is not open is opened. Who asks here goes to the files on a "no",
//! so no question about that worktree would ever come and open it.
//!
//! The words of a "no" are those of an answer that lags (`runstav::methods::search::not_known`): one owner says what the
//! index cannot know. A pause of the user is no reason: it holds the vectors, and the rows go on.

use super::overlays::First;
use super::*;
use crate::index::{AnswerOp, CanAnswer};
use crate::search::methods::wire_lags;
use hrafn::held::{Held, held};
use hrafn::{Freshness, LagWhy, Lagging};
use runstav::methods::search as w;

/// The languages that have definitions without a grammar, and no uses.
const HEADED: [hrafn::Lang; 3] = [
    hrafn::Lang::MARKDOWN,
    hrafn::Lang::ORG,
    hrafn::Lang::NOTEBOOK,
];

impl Project {
    /// Whether the question Q about this project has a complete answer now; else why not, in words. A worktree that is not
    /// open is opened in the background, and TOUCHED is asked only then: whether an agent's sandbox worked in it
    /// ([`Project::view_for`]).
    pub async fn can_answer(
        &self,
        q: &CanAnswer,
        touched: impl Future<Output = bool>,
    ) -> Result<Result<(), String>, ProjectError> {
        let (view, lags, closed) = self.standing(&q.root).await?;
        let said = self.rows_answer(q, view, lags).await;
        if let Some(tree) = closed {
            let door = hrafn::DoorKind::for_tree(touched.await);
            self.inner.open_soon(tree, door, First::Rows);
        }
        said
    }

    /// Whether the rows of VIEW, of which LAGS is behind as a whole, have all that Q asks.
    async fn rows_answer(
        &self,
        q: &CanAnswer,
        view: hrafn::View,
        mut lags: Vec<Lagging>,
    ) -> Result<Result<(), String>, ProjectError> {
        let found = held(&self.inner.store, view, q.paths.clone()).await?;
        if let Some(path) = found.missing.first() {
            return Ok(Err(format!("the index has no file at {path}")));
        }
        // what the rows of a file lack does not matter to a read of its lines
        let of_rows = q.op != AnswerOp::Read || !q.names.is_empty();
        if !of_rows {
            return Ok(Ok(()));
        }
        if !found.behind.is_empty() {
            let files = found.behind.iter().cloned().collect();
            lags.push(Lagging::with_files(LagWhy::Owed, files));
        }
        let unread = self.unread_in(view, &q.paths).await?;
        if !unread.is_empty() {
            lags.push(Lagging::with_files(LagWhy::Unreadable, unread));
        }
        if q.op != AnswerOp::Search {
            let set = self.inner.store.parsers().current();
            lags.extend(Lagging::no_grammar_for(&set, &found.langs));
            if !q.paths.is_empty() && !reads_definitions(&set, q, &found) {
                return Ok(Err(format!(
                    "no definitions are read from {}: search its words",
                    q.paths.join(", ")
                )));
            }
        }
        let lags = Freshness {
            lags,
            ..Freshness::default()
        };
        Ok(w::not_known(&wire_lags(&lags)).map_or(Ok(()), Err))
    }

    /// Whether the view of the checkout ROOT has the file PATH, from its rows; none when it lacks the file and the view
    /// of the worktree is not ready, so nothing is known of it. A worktree that is not open is opened after the answer, as
    /// for [`Project::can_answer`].
    pub async fn holds(
        &self,
        root: &Path,
        path: &str,
        touched: impl Future<Output = bool>,
    ) -> Result<Option<bool>, ProjectError> {
        let (view, lags, closed) = self.standing(root).await?;
        let found = held(&self.inner.store, view, vec![path.to_owned()]).await?;
        if let Some(tree) = closed {
            let door = hrafn::DoorKind::for_tree(touched.await);
            self.inner.open_soon(tree, door, First::Rows);
        }
        let unready = lags
            .iter()
            .any(|l| matches!(l.why, LagWhy::Seeding | LagWhy::Checking));
        let held = found.missing.is_empty();
        Ok((held || !unready).then_some(held))
    }

    /// The view that answers for ROOT, what of it is behind as a whole, and the worktree of ROOT when nothing brings its rows
    /// up: it is not open since the hub began, or it has no rows and no job that makes them.
    async fn standing(
        &self,
        root: &Path,
    ) -> Result<(hrafn::View, Vec<Lagging>, Option<hrafn::TreeSpec>), ProjectError> {
        let inner = &self.inner;
        let settles = inner.settles.load(std::sync::atomic::Ordering::SeqCst);
        let mut lags = Vec::new();
        if hrafn::state::index_state(&inner.store).await? != hrafn::state::IndexState::Idle
            || hrafn::index::langs_stale(&inner.store).await?
            || !inner.tracks.settled(hrafn::MAIN_TREE)
        {
            lags.push(Lagging::of(LagWhy::BasePass));
            inner.lag_said(settles);
        }
        let (given, main) = (root.to_path_buf(), inner.base.clone());
        let found = clock::blocking(move |b| {
            tree_of(b, &given, &main)?
                .map(|(root, git)| crate::search::key::checkout(b, &root, &git))
                .transpose()
        });
        let Some(tree) = found.await.map_err(io::Error::other)?? else {
            return Ok((hrafn::View::Base, lags, None));
        };
        let key = tree.key.clone();
        let row = inner
            .store
            .trees()
            .await?
            .into_iter()
            .find(|t| t.key == key);
        let idle = |t: hrafn::TreeId| inner.live(t, |l| l.jobs == 0);
        let closed = !inner.tracks.known(&key)
            || row
                .as_ref()
                .is_none_or(|t| t.stage != hrafn::TreeStage::Seeded && idle(t.id));
        let view = match row {
            Some(t) if t.stage == hrafn::TreeStage::Seeded => {
                if !inner.tracks.settled(&key) {
                    lags.push(Lagging::of(LagWhy::Checking));
                }
                hrafn::View::Tree(t.id)
            }
            _ => {
                lags.push(Lagging::of(LagWhy::Seeding));
                hrafn::View::Base
            }
        };
        Ok((view, lags, closed.then_some(tree)))
    }

    /// The files of VIEW in PATHS (none: all) that are there and cannot be read.
    async fn unread_in(
        &self,
        view: hrafn::View,
        paths: &[String],
    ) -> Result<Vec<String>, ProjectError> {
        let (rows, _) = self.inner.store.unread_first(view).await?;
        let asked = |file: &str| {
            paths.is_empty()
                || paths
                    .iter()
                    .any(|p| Path::new(file).starts_with(Path::new(p)))
        };
        Ok(rows
            .into_iter()
            .map(|(file, _)| file)
            .filter(|file| asked(file))
            .collect())
    }
}

/// Whether some of the files that Q names, which the view holds as FOUND, are of a language that Q's answer can come from.
fn reads_definitions(set: &hrafn::chunk::ParserSet, q: &CanAnswer, found: &Held) -> bool {
    let packs = set.packs();
    found.langs.iter().any(|lang| {
        packs.iter().any(|(pack, _)| pack == lang)
            || set.fetched(lang).is_some()
            || (q.op != AnswerOp::Usages && HEADED.iter().any(|h| h.as_str() == lang))
    }) || q.paths.iter().any(|p| set.claims(p).is_some())
}

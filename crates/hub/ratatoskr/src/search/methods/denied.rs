//! The deny-list at the hub's search: the one door of its answers, and the projects that follow the list.
//!
//! - **The door** ([`Hub::steady`]). A question is asked under the list that is in force, and its answer goes out only when
//!   the same list is in force at its end: a question that the list moved under is asked again. A project is opened under
//!   the list too ([`Hub::open_project`]), so an answer is never of rows that the list took out.
//! - **The projects** ([`Hub::follow_deny`]). A change of the list closes and opens again each open project that it touches
//!   (the open takes out what the list names now); a project that it does not touch stays open.
//! - **A file with a problem** ([`stopped`]). Nobody knows all that the user keeps out, so each question is an error that
//!   names the file and the problem, and every project ends: nothing is indexed, and nothing leaves an index either.

use super::{Hub, Open, error};
use norn::deny::{Broken, DenyList};
use runstav::wire::{Error, ErrorCode};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// How often a question is asked while the list moves under it.
const ASKS: usize = 3;

/// ASK's answer under one list: NOW gives the list in force, before and after each try. A list that moves at every try is
/// an error, never an answer of the list before.
async fn steady<T, L, F>(
    now: impl Fn() -> Result<Arc<L>, Error>,
    ask: impl Fn() -> F,
) -> Result<T, Error>
where
    F: Future<Output = Result<T, Error>>,
{
    for _ in 0..ASKS {
        let list = now()?;
        // an error is asked again too: a project that the list closed under the question answers one
        let answer = ask().await;
        if Arc::ptr_eq(&list, &now()?) {
            return answer;
        }
    }
    Err(error(
        ErrorCode::Internal,
        "the personal-notes deny-list changed while the search answered: ask again",
        None,
    ))
}

/// The search's one answer while the user's deny file has the problem WHY.
pub(super) fn stopped(why: &Broken) -> Error {
    error(
        ErrorCode::NotAllowed,
        format!(
            "the search is stopped: {why}. Nobody knows which files you keep out, so no file is shown or indexed. Repair \
             the file: the search then works again by itself"
        ),
        None,
    )
}

impl Hub {
    /// The deny-list in force; an error while the user's file has a problem.
    pub(super) fn deny(&self) -> Result<Arc<DenyList>, Error> {
        self.dirs()?.deny.search().map_err(|why| stopped(&why))
    }

    /// ASK's answer, asked again when the deny-list moved meanwhile. Every answer of the search that shows a file goes
    /// through here, whoever asks.
    pub(super) async fn steady<T, F>(&self, ask: impl Fn() -> F) -> Result<T, Error>
    where
        F: Future<Output = Result<T, Error>>,
    {
        steady(|| self.deny(), ask).await
    }

    /// An error that names the deny-list when it keeps PATH out: the file is not read for anybody. FIELD is the parameter
    /// that named it.
    pub(crate) async fn refuse_denied(&self, path: PathBuf, field: &str) -> Result<(), Error> {
        let list = self.deny()?;
        let why = crate::clock::blocking(move |b| list.refusal(b, &path))
            .await
            .map_err(super::internal)?;
        match why {
            None => Ok(()),
            Some(why) => Err(error(
                ErrorCode::NotAllowed,
                format!("the file is on the deny-list ({why}): its text is not shown"),
                Some(field),
            )),
        }
    }

    /// The root of each open project, taken in a turn of its slot, so a project that is being opened is in it; with END each
    /// of them is ended.
    async fn each_open(&self, end: bool) -> Vec<PathBuf> {
        let mut roots = Vec::new();
        for slot in self.projects.all() {
            let root = slot
                .turn(move |open| async move {
                    let root = open.as_ref().map(|o| o.project.root().to_path_buf());
                    match open {
                        Some(o) if end => {
                            o.project.close().await;
                            (None, root)
                        }
                        open => (open, root),
                    }
                })
                .await;
            // the owner of the turns has ended: the hub stops
            roots.extend(root.ok().flatten());
        }
        roots
    }

    /// Starts, once, the task that follows the deny-list (when both the front and the folders are there): each open
    /// project is asked for, which opens it again when the change touches it. A list with a problem ends them all; they
    /// open again when it is right.
    pub(super) fn follow_deny(&self) {
        let (Some(weak), Ok(dirs)) = (self.front.get().cloned(), self.dirs()) else {
            return;
        };
        if self.following_deny.set(()).is_err() {
            return;
        }
        let mut changes = dirs.deny.changes();
        self.shots.spawn("search:deny-follow", async move {
            let mut ended: Vec<PathBuf> = Vec::new();
            while changes.changed().await.is_ok() {
                let Some(front) = weak.upgrade() else {
                    break;
                };
                let hub = &front.search;
                let stops = hub.deny().is_err();
                let mut roots = hub.each_open(stops).await;
                if stops {
                    ended.append(&mut roots);
                    continue;
                }
                roots.append(&mut ended);
                for root in roots {
                    // a root that the list refuses now is closed, and the error is the next question's
                    let open = hub.project(&front, &root).await;
                    if open.is_err() && hub.deny().is_err() {
                        ended.push(root);
                    } else {
                        annall::done(open, "search: a project follows the deny-list");
                    }
                }
            }
        });
    }
}

/// Whether the change from the list that O was opened under to NOW can touch a file of O: its checkout, the checkout of
/// its base, or one of its worktrees.
pub(super) async fn touched(o: &Open, now: &DenyList) -> bool {
    let mut roots: Vec<PathBuf> = vec![
        o.project.root().to_path_buf(),
        o.project.base_root().to_path_buf(),
    ];
    match o.project.store().trees().await {
        Ok(trees) => roots.extend(trees.into_iter().map(|t| PathBuf::from(t.root))),
        // the worktrees are not known, so the change may touch one
        Err(_) => return true,
    }
    roots.iter().any(|r: &PathBuf| now.moved_under(&o.deny, r))
}

/// Whether REL under ROOT, canonical, may be named in an answer. Asks the disk only for a path that an entry of LIST is
/// near, so a list of every file of a project can be asked.
pub(super) fn may_name(list: &DenyList, b: &saman::Blocking, root: &Path, rel: &str) -> bool {
    let at = root.join(rel);
    !list.reaches(&at) || list.refusal(b, &at).is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// Asks with a list that MOVES times moves while an answer is on its way: the answer, and how often it was asked.
    fn asked(moves: usize) -> (Result<usize, Error>, usize) {
        let list = RefCell::new(Arc::new(0));
        let asks = Cell::new(0);
        let answer = saman::block_on_current(steady(
            || Ok(list.borrow().clone()),
            || {
                asks.set(asks.get() + 1);
                let under = **list.borrow();
                if asks.get() <= moves {
                    *list.borrow_mut() = Arc::new(asks.get());
                }
                async move { Ok(under) }
            },
        ));
        (answer, asks.get())
    }

    /// Pattern D. An answer that was on its way when the list changed is not given: the question is asked again under the
    /// list in force. A list that does not come to rest is an error that says so.
    #[test]
    fn an_answer_on_its_way_when_the_list_changes_is_asked_again() {
        assert_eq!(asked(0), (Ok(0), 1));
        assert_eq!(asked(1), (Ok(1), 2));
        assert_eq!(asked(2), (Ok(2), 3));
        let (answer, asks) = asked(9);
        let e = answer.unwrap_err();
        assert!(e.message.contains("deny-list changed"), "{}", e.message);
        assert_eq!(asks, ASKS);
    }
}

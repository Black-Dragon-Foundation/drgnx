//! The deny-list at the hub's search: the one door of its answers, and the projects that follow the list.
//!
//! - **The door** ([`Hub::steady`]). A question has one look at the user's files, which begins with it, and its answer goes out
//!   only when the list of that look was in force from its begin to its end: a question that the list moved under is asked
//!   again. A project is opened under the list too ([`Hub::open_project`]), so an answer is never of rows that the list took
//!   out.
//! - **The projects** ([`Hub::follow_deny`]). A change of the list closes and opens again each open project that it touches
//!   (the open takes out what the list names now); a project that it does not touch stays open. The same task follows the
//!   settings: a project whose own rules moved opens again on the same way.
//! - **A file with a problem** ([`stopped`]). Nobody knows all that the user keeps out, so each question is an error that
//!   names the file and the problem, and every project ends: nothing is indexed, and nothing leaves an index either.
//! - **The user's bypass** ([`bypass_deny`]). The user lets the search go on past the problem that they saw, with what
//!   can still be known of the list. Each answer that shows files says it ([`Told`]), nothing gets a vector and no pack is
//!   written. The bypass ends with the problem, and then each project opens again, so what the right list names goes out.
//! - **A process that has no list** ([`Hub::may_answer`]). The search's own process gets the list from its hub. Before the first
//!   one, and after the end of its link ([`Hub::link_ended`]), it answers nothing at all and no text leaves it. The work that
//!   still runs holds to the list that it had: with none it would take every row out of an index.

use super::of_project::OfProject;
use super::opens::{close_all, end, not_opened};
use super::{Hub, Open, error, internal};
use crate::host::{Host, Reopen};
use crate::search::project::project_id;
use crate::search::reads;
use norn::deny::{
    Broken, DenyList, DenyState, Holds, Looked, NoList, RootVerdict, SharedDeny, Sieve,
};
use runstav::methods::search as w;
use runstav::paths;
use runstav::service::{Service, ServiceState};
use runstav::wire::{Error, ErrorCode};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::{OnceCell, watch};

/// How often a question is asked while the list moves under it.
const ASKS: usize = 3;

/// An answer that shows the user's files, and so says that the user bypasses a problem of the deny-list.
pub(super) trait Told {
    fn tell(&mut self, notice: String);
}

macro_rules! told {
    ($($answer:ident)*) => {
        $(impl Told for w::$answer {
            fn tell(&mut self, notice: String) {
                self.notice = Some(notice);
            }
        })*
    };
}

told! { SymbolAt SymbolsAnswer OutlineAnswer WhyAnswer MapAnswer UsagesAnswer CommitsAnswer CommitAnswer FilesAnswer }

impl Told for w::QueryAnswer {
    fn tell(&mut self, notice: String) {
        self.notices.push(w::QueryNotice {
            kind: "deny-list".into(),
            detail: notice,
        });
    }
}

/// What an answer under LIST says when the user bypasses a problem of the file.
fn notice(list: &DenyList) -> Option<String> {
    let (why, _) = list.bypassed()?;
    Some(format!(
        "the user bypasses a problem of the deny-list ({why}): this can show a file that the user keeps out"
    ))
}

tokio::task_local! {
    /// The look of the question that runs now: whatever it asks on its way has the same one.
    static LOOK: Arc<OnceCell<Looked>>;
}

/// The answer to a question under one list, and that list. BEGIN starts one try: its look, and the question. They run at the
/// same time, and with no list the question ends there. The look gives the list, and whether it was in force already when the
/// try began: else a part of the question can have run under the list before. STILL says at the end whether it is in force
/// yet. A list that moves at every try is an error, never an answer of the list before.
async fn steady<T, L, N, F>(
    begin: impl Fn() -> (N, F),
    still: impl Fn(&Arc<L>) -> bool,
) -> Result<(T, Arc<L>), Error>
where
    N: Future<Output = Result<(Arc<L>, bool), Error>>,
    F: Future<Output = Result<T, Error>>,
{
    for _ in 0..ASKS {
        let (look, asked) = begin();
        // an error is asked again too: a project that the list closed under the question answers one
        let ((list, from_the_begin), answer) = tokio::try_join!(look, async { Ok(asked.await) })?;
        if from_the_begin && still(&list) {
            return answer.map(|a| (a, list));
        }
    }
    Err(error(
        ErrorCode::Internal,
        "the personal-notes deny-list changed while the search answered: ask again",
        None,
    ))
}

/// Why a project did not open. That there is no list is told apart: it is no fault of the project, and it passes.
#[derive(Debug)]
pub(super) enum NotOpen {
    NoList(NoList),
    Failed(Error),
}

impl From<NoList> for NotOpen {
    fn from(why: NoList) -> NotOpen {
        NotOpen::NoList(why)
    }
}

impl From<Error> for NotOpen {
    fn from(e: Error) -> NotOpen {
        NotOpen::Failed(e)
    }
}

impl From<NotOpen> for Error {
    fn from(e: NotOpen) -> Error {
        match e {
            NotOpen::NoList(why) => no_list(&why),
            NotOpen::Failed(e) => e,
        }
    }
}

/// The search's one answer while it has no list for the reason WHY.
pub(super) fn no_list(why: &NoList) -> Error {
    match why {
        NoList::Broken(why) => stopped(why),
        // the call did nothing, so the client may send it again
        NoList::NotTold => Error::unavailable(Service::Index, ServiceState::Starting, false, None),
        NoList::NoLook(why) => error(
            ErrorCode::Unavailable,
            format!(
                "it is not known which files you keep out now, so no file is shown ({why}). Ask again"
            ),
            None,
        ),
    }
}

/// [`no_list`] while the user's deny file has the problem WHY.
fn stopped(why: &Broken) -> Error {
    error(
        ErrorCode::NotAllowed,
        format!(
            "the search is stopped: {why}. Nobody knows which files you keep out, so no file is shown or indexed. Repair \
             the file: the search then works again by itself. Until then, only you can let it go on: `drgnx search \
             bypass-deny`"
        ),
        None,
    )
}

/// STATE on the wire; none in a process that has no list to speak of.
fn wire_state(state: &DenyState) -> Option<w::DenyListStatus> {
    let (state, of) = match state {
        DenyState::NotTold => return None,
        DenyState::InForce => (w::DenyListState::InForce, None),
        DenyState::Stopped(why, holds) => (w::DenyListState::Stopped, Some((why, holds))),
        DenyState::Bypassed(why, holds) => (w::DenyListState::Bypassed, Some((why, holds))),
    };
    Some(w::DenyListStatus {
        state,
        problem: of.map(|(why, _)| why.to_string()),
        mark: of.map(|(why, _)| why.mark().to_owned()),
        holds: of.map(|(_, holds)| match holds {
            Holds::GoodEntries => w::DenyListHolds::GoodEntries,
            Holds::LastWhole => w::DenyListHolds::LastWhole,
            Holds::BuiltIns => w::DenyListHolds::BuiltIns,
        }),
    })
}

/// `search/bypass-deny`: starts or ends the user's bypass of a problem of DENY, and says what is so then. A mark of a problem
/// that the file no longer has starts nothing, and the answer is the problem of now. The hub answers it, which has the
/// user's file: the user can do it while the search has no process.
pub async fn bypass_deny(
    deny: &SharedDeny,
    p: &w::BypassDenyParams,
) -> Result<w::DenyListStatus, Error> {
    // the problem of now is what the user's mark is compared with
    if let Err(why @ NoList::NoLook(_)) = deny.look().await.search() {
        return Err(no_list(&why));
    }
    match (&p.accept, p.off == Some(true)) {
        (Some(_), true) => {
            return Err(error(
                ErrorCode::InvalidParams,
                "accept or off, not both",
                Some("off"),
            ));
        }
        (Some(mark), false) => {
            if deny.bypass(mark) {
                tracing::warn!("search: the user bypasses a problem of the deny-list");
            }
        }
        (None, true) => deny.end_bypass(),
        (None, false) => {}
    }
    wire_state(&deny.state()).ok_or_else(|| no_list(&NoList::NotTold))
}

/// `status.deny_list` of DENY, as the last look saw it: none while the user's file is right.
pub fn deny_status(deny: &SharedDeny) -> Option<w::DenyListStatus> {
    wire_state(&deny.state()).filter(|s| s.state != w::DenyListState::InForce)
}

/// What is said to an agent of a file with the name of a secret: no size, no line count, and the same words for a file
/// that is there and one that is not.
const PRIVATE: &str = "a private file: its text is not given to an agent";

/// Why PATH is not for an agent; none when it is. LISTED is the deny-list's word on it. A file with the name of a secret,
/// by its own name or by what a link leads to, is private too (`norn::deny::why_private`).
fn for_agent(b: &saman::Blocking, path: &Path, listed: Option<String>) -> Option<String> {
    let by_list = listed.clone();
    let why = norn::deny::why_private(b, path, listed)?;
    Some(match by_list {
        Some(words) if words == why => words,
        _ => PRIVATE.to_owned(),
    })
}

/// The one question of every door that gives an agent a file, a part of it or a fact about it: what is said of each of
/// PATHS, in their order, that keeps it from an agent (none: it may have it). An error while nobody knows what the user
/// keeps out: then it has none of them. The user's own doors ask [`refusals`], the deny-list alone.
pub async fn agent_refusals(
    deny: &SharedDeny,
    paths: Vec<PathBuf>,
) -> Result<Vec<Option<String>>, Error> {
    let listed = refusals(deny, paths.clone()).await?;
    crate::clock::blocking(move |b| {
        paths
            .iter()
            .zip(listed)
            .map(|(path, listed)| for_agent(b, path, listed))
            .collect()
    })
    .await
    .map_err(super::internal)
}

/// [`agent_refusals`] of the one file that a call names: an error when it is kept from an agent. FIELD is the parameter
/// that named it. Else what the answer about the file says of a bypass.
pub async fn refuse_private(
    deny: &SharedDeny,
    path: PathBuf,
    field: &str,
) -> Result<Option<String>, Error> {
    let list = deny.look().await.search().map_err(|why| no_list(&why))?;
    let notice = notice(&list);
    let why = crate::clock::blocking(move |b| {
        let listed = list.refusal(b, &path).map(|why| not_shown(&why));
        for_agent(b, &path, listed)
    })
    .await
    .map_err(super::internal)?;
    match why {
        None => Ok(notice),
        Some(why) => Err(error(ErrorCode::NotAllowed, why, Some(field))),
    }
}

fn not_shown(why: &str) -> String {
    format!("the file is on the deny-list ({why}): its text is not shown")
}

/// What is said of each of PATHS, in their order, that DENY keeps out (none: it may be read), by one look for all of them.
/// An error while nobody knows what the user keeps out: it says nothing of one path.
pub async fn refusals(
    deny: &SharedDeny,
    paths: Vec<PathBuf>,
) -> Result<Vec<Option<String>>, Error> {
    let whys = deny.refusals(paths).await.map_err(|why| no_list(&why))?;
    Ok(whys
        .into_iter()
        .map(|why| why.map(|why| not_shown(&why)))
        .collect())
}

impl Hub {
    /// The deny-list in force, by a look; an error while the user's file has a problem, in a process that has no list, and
    /// when the look gave no answer.
    pub(super) async fn deny(&self) -> Result<Arc<DenyList>, Error> {
        self.looked().await?.search().map_err(|why| no_list(&why))
    }

    /// The look of the question that runs now ([`Hub::steady`]); a look of its own outside a question.
    pub(super) async fn looked(&self) -> Result<Looked, Error> {
        let deny = &self.dirs()?.deny;
        Ok(match LOOK.try_with(Arc::clone) {
            Ok(look) => look.get_or_init(|| deny.look()).await.clone(),
            Err(_) => deny.look().await,
        })
    }

    /// ASK under one look, and the list of that look.
    async fn under_a_look<T, F>(&self, ask: impl Fn() -> F) -> Result<(T, Arc<DenyList>), Error>
    where
        F: Future<Output = Result<T, Error>>,
    {
        let deny = &self.dirs()?.deny;
        let changes = deny.changes();
        let begin = || {
            let look = Arc::new(OnceCell::new());
            let before = *changes.borrow();
            let list = async move {
                let looked = self.looked().await?;
                let list = looked.search().map_err(|why| no_list(&why))?;
                Ok((list, looked.generation() == before))
            };
            (LOOK.scope(look.clone(), list), LOOK.scope(look, ask()))
        };
        steady(begin, |list| deny.still(list)).await
    }

    /// Whether a list was told at all: an error for each question in a process that has none. A list with a problem is told: its
    /// questions have their own answer.
    pub(crate) fn may_answer(&self) -> Result<(), Error> {
        match self.dirs()?.deny.state() {
            DenyState::NotTold => Err(no_list(&NoList::NotTold)),
            DenyState::InForce | DenyState::Stopped(..) | DenyState::Bypassed(..) => Ok(()),
        }
    }

    /// The link to the hub has ended. In this one step the process has no list any more, so no answer and no text goes out, and
    /// the vector server, whose answers do not go over the link, ends.
    pub fn link_ended(&self) {
        if let Ok(dirs) = self.dirs() {
            dirs.deny.over();
        }
        self.serve_end();
    }

    /// Until the open projects have followed the list of GENERATION: what it denies is out of them.
    pub async fn deny_followed(&self, generation: u64) {
        let Some(mut followed) = self.following_deny.get().cloned() else {
            // no project can be open
            return;
        };
        let followed = followed.wait_for(|n| *n >= generation).await;
        annall::done(followed, "search: the projects end with the search");
    }

    /// ASK's answer, asked again when the deny-list moved meanwhile. Every answer of the search that shows a file goes
    /// through here, whoever asks.
    pub(super) async fn steady<T, F>(&self, ask: impl Fn() -> F) -> Result<T, Error>
    where
        F: Future<Output = Result<T, Error>>,
    {
        Ok(self.under_a_look(ask).await?.0)
    }

    /// [`Hub::steady`] for an answer that shows files: during a bypass it says so.
    pub(super) async fn told<T, F>(&self, ask: impl Fn() -> F) -> Result<T, Error>
    where
        T: Told,
        F: Future<Output = Result<T, Error>>,
    {
        let (mut answer, list) = self.under_a_look(ask).await?;
        if let Some(notice) = notice(&list) {
            answer.tell(notice);
        }
        Ok(answer)
    }

    /// The id and the root of each open project, and the settings that it was opened with. Taken in a turn of its slot, so a
    /// project that is being opened is in it.
    async fn each_open(&self) -> Vec<(String, PathBuf, OfProject, bool)> {
        let mut open = Vec::new();
        for slot in self.projects.all() {
            let one = slot.turn(move |open| async move {
                let named = open.as_ref().map(|o| {
                    let p = &o.project;
                    let root = p.root().to_path_buf();
                    (p.id().to_owned(), root, o.said.clone(), p.history_vectors())
                });
                (open, named)
            });
            // the owner of the turns has ended: the hub stops
            open.extend(one.await.ok().flatten());
        }
        open
    }

    /// Starts, once, the task that follows the deny-list (when both the host and the folders are there): each open
    /// project is asked for, which opens it again when the change touches it. A list with a problem ends them all; they
    /// open again when it is right. While a look gives no answer nobody can say what the change touches, so a project that is
    /// to follow it ends too, and opens at the next word that there is an answer. The index of a project whose root the list
    /// refuses is deleted, at the start of the hub too: no open comes that could take its rows out.
    pub(super) fn follow_deny(&self) {
        let (Some(weak), Ok(dirs)) = (self.host.get().cloned(), self.dirs()) else {
            return;
        };
        // the task has the sender: who waits for it hears of its end too
        let (followed, following) = watch::channel(0);
        if self.following_deny.set(following).is_err() {
            return;
        }
        let Some(host) = weak.upgrade() else {
            return;
        };
        let store = straumr::StoreId::from(hattr::BUS_STORE);
        let mut settings = host.bus().subscribe([straumr::Cursor::start(store)]);
        drop(host);
        let (mut words, generations) = (dirs.deny.words(), dirs.deny.changes());
        let me = self.this.clone();
        self.shots.spawn("search:deny-follow", async move {
            // the projects that wait for a list
            let mut ended: Vec<(String, PathBuf)> = Vec::new();
            words.mark_unchanged();
            let mut last = *generations.borrow();
            if let (Some(host), Some(hub)) = (weak.upgrade(), me.upgrade()) {
                hub.delete_refused(&*host).await;
            }
            followed.send_replace(last);
            loop {
                tokio::select! {
                    word = words.changed() => {
                        if word.is_err() {
                            break;
                        }
                    }
                    _ = settings.next() => {
                        let (Some(host), Some(hub)) = (weak.upgrade(), me.upgrade()) else {
                            break;
                        };
                        ended.extend(hub.settings_moved(&*host).await);
                        continue;
                    }
                }
                let (Some(host), Some(hub)) = (weak.upgrade(), me.upgrade()) else {
                    break;
                };
                // read before the list is: the projects then follow this one or a later one
                let generation = *generations.borrow();
                if std::mem::replace(&mut last, generation) == generation {
                    // the same list, and a look has an answer again: only what waited for that goes on
                    hub.list_answers().await;
                    for (id, root) in std::mem::take(&mut ended) {
                        if !hub.follows(&*host, &id, &root, "the deny-list").await {
                            ended.push((id, root));
                        }
                    }
                    hub.delete_refused(&*host).await;
                    continue;
                }
                // a list that changed can deny a path that has an overlay vector: they all go, and the next query makes
                // those of the paths that the list allows
                hub.meaning.retain(|_, _| false);
                hub.held.clear();
                // of the change itself, with no look: a disk that is slow now must not end each project
                if hub.has_no_list() {
                    let why = Some(Reopen::DenyListMoved);
                    ended.extend(close_all(&hub.projects, Some(host), why).await);
                    followed.send_replace(generation);
                    continue;
                }
                let open = hub.each_open().await.into_iter();
                let mut projects: Vec<_> = open.map(|(id, root, ..)| (id, root)).collect();
                projects.append(&mut ended);
                for (id, root) in projects {
                    if !hub.follows(&*host, &id, &root, "the deny-list").await {
                        ended.push((id, root));
                    }
                }
                hub.delete_refused(&*host).await;
                followed.send_replace(generation);
            }
        });
    }

    /// Whether no list says what the user keeps out, as the last look saw it.
    fn has_no_list(&self) -> bool {
        let state = self.dirs().map(|dirs| dirs.deny.state());
        !matches!(state, Ok(DenyState::InForce | DenyState::Bypassed(..)))
    }

    /// The project ID at ROOT follows WHAT, which changed: it stays open, or it opens again. False when there is no list to
    /// open it under: it has ended then, so that nothing goes on with the rows of before, and it waits for a list.
    async fn follows(&self, host: &dyn Host, id: &str, root: &Path, what: &str) -> bool {
        // a root that the list refuses now is closed, and the error is the next question's
        let e = match self.project_asked(host, root, false, None).await {
            Ok(_) => return true,
            Err(NotOpen::Failed(e)) if !self.has_no_list() => e,
            Err(e) => {
                if let Some(slot) = self.projects.find(id) {
                    let host = self.host();
                    let ends = slot.turn(move |open| async move {
                        if let Some(o) = open {
                            end(host.as_deref(), o, Some(Reopen::DenyListMoved)).await;
                        }
                        (None, ())
                    });
                    annall::done(ends.await, "search: a project ends for the want of a list");
                }
                tracing::debug!(id, "search: a project waits: {}", Error::from(e).message);
                return false;
            }
        };
        not_opened(host, id, root, &e).await;
        tracing::warn!("search: a project cannot follow {what}: {}", e.message);
        true
    }

    /// Each open project hears that a look has an answer again.
    async fn list_answers(&self) {
        for slot in self.projects.all() {
            let told = slot.turn(|open| async move {
                if let Some(o) = &open {
                    o.project.list_answers();
                }
                (open, ())
            });
            annall::done(told.await, "search: a project hears of the deny-list");
        }
    }

    /// Asks again for each open project whose settings say something else now, with no question asked: what they keep out
    /// leaves its index (it opens again), and `search.history-vectors` reaches it as it is. A project whose settings
    /// cannot be read stays as it is, and its next question is the error. The ones that ended and wait for a list
    /// ([`Hub::follows`]).
    async fn settings_moved(&self, host: &dyn Host) -> Vec<(String, PathBuf)> {
        let mut ended = Vec::new();
        for (id, root, said, history) in self.each_open().await {
            let now = async {
                let (_, of) = OfProject::at(host, &root).await?;
                let names = host.settings_of(&root).await.map_err(internal)?;
                let on = reads::HISTORY_VECTORS
                    .strict_for(&*host.reads(), &names)
                    .map_err(internal)?;
                Ok::<_, Error>((of, on))
            };
            match now.await {
                Ok(now) if now == (said, history) => {}
                Ok(_) => {
                    if !self.follows(host, &id, &root, "its settings").await {
                        ended.push((id, root));
                    }
                }
                Err(e) => tracing::warn!("search: a project keeps its rules: {}", e.message),
            }
        }
        ended
    }

    /// Deletes the index of each project whose root the user's list refuses, open or not. Only the list without a problem says
    /// it. An index that could not be deleted is tried again at the next change of the list and at the next start.
    pub(super) async fn delete_refused(&self, host: &dyn Host) {
        let (Ok(dirs), Ok(list)) = (self.dirs(), self.deny().await) else {
            return;
        };
        if list.bypassed().is_some() {
            return;
        }
        let state = paths::state_dir(&dirs.env);
        let ids = match dirs.caches.stores_async().await {
            Ok(ids) => ids,
            Err(e) => {
                tracing::warn!("search: the indexes on disk are not known: {e}");
                return;
            }
        };
        for id in ids {
            let Some(base) = super::super::manage::base_of(&state, &id).await else {
                continue;
            };
            if !refuses(&list, &base).await {
                continue;
            }
            // the base can be another checkout than the project's root, which is the one that an open asks about
            let root = match project_id(host, &base).await {
                Ok((root, _)) => root,
                Err(e) => {
                    let base = base.display();
                    tracing::warn!(
                        "search: the index of {base} stays, its project is not known: {e}"
                    );
                    continue;
                }
            };
            if !refuses(&list, &root).await {
                continue;
            }
            let gone = self
                .delete_index(&id, &base, false, "the user's deny-list")
                .await;
            if let Err(e) = gone {
                tracing::warn!("search: a denied project's index stays: {}", e.message);
            }
        }
    }
}

/// Whether LIST refuses ROOT as a project's root. A look that failed says no: nothing is deleted on a guess.
pub(super) async fn refuses(list: &Arc<DenyList>, root: &Path) -> bool {
    let (list, root) = (list.clone(), root.to_path_buf());
    let verdict = crate::clock::blocking(move |b| list.check_root(b, &root)).await;
    matches!(verdict, Ok(RootVerdict::Denied { .. }))
}

/// Whether the change from the list that the rows of O hold to, to NOW, can touch a file of O: its checkout, the checkout of
/// its base, or one of its worktrees.
pub(super) async fn touched(o: &Open, now: &Arc<DenyList>) -> bool {
    let mut roots: Vec<PathBuf> = vec![
        o.project.root().to_path_buf(),
        o.project.base_root().to_path_buf(),
    ];
    match o.project.store().trees().await {
        Ok(trees) => roots.extend(trees.into_iter().map(|t| PathBuf::from(t.root))),
        // the worktrees are not known, so the change may touch one
        Err(_) => return true,
    }
    let judged = o.project.judged();
    let now = now.clone();
    crate::clock::blocking(move |b| roots.iter().any(|r| now.moved_under(b, &judged, r)))
        .await
        // it cannot be asked, so the change may touch one
        .unwrap_or(true)
}

/// Whether an agent may have the file PATH by LIST and by its name.
pub(super) fn may_give(
    list: &Arc<DenyList>,
    sieve: &Sieve,
    b: &saman::Blocking,
    path: &Path,
) -> bool {
    let listed = (!sieve.clears(b, list, path))
        .then(|| list.refusal(b, path))
        .flatten();
    for_agent(b, path, listed).is_none()
}

/// Whether REL under ROOT, canonical, may be named in an answer. Asks the disk only for a path that an entry of LIST is
/// near, so a list of every file of a project can be asked, with one SIEVE for the question.
pub(super) fn may_name(
    list: &Arc<DenyList>,
    sieve: &Sieve,
    b: &saman::Blocking,
    root: &Path,
    rel: &str,
    crosses: bool,
) -> bool {
    let at = root.join(rel);
    sieve.clears(b, list, &at) || !(crosses || list.may_hold(&at)) || list.refusal(b, &at).is_none()
}

#[cfg(test)]
mod process_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// Asks with a list that MOVES times moves while an answer is on its way: the answer, and how often it was asked.
    fn asked(moves: usize) -> (Result<usize, Error>, usize) {
        let list = RefCell::new(Arc::new(0));
        let asks = Cell::new(0);
        let answer = saman::block_on_current(steady(
            || {
                let look = std::future::ready(Ok((list.borrow().clone(), true)));
                asks.set(asks.get() + 1);
                let under = **list.borrow();
                if asks.get() <= moves {
                    *list.borrow_mut() = Arc::new(asks.get());
                }
                (look, std::future::ready(Ok(under)))
            },
            |under| Arc::ptr_eq(under, &list.borrow()),
        ));
        (answer.map(|(under, _)| under), asks.get())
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

    /// Pattern D. The look of a question brings another list, while the question has already read under the one before. Catches:
    /// a door that asks only at the end, where the new list is in force and nothing says that the answer is older.
    #[test]
    fn an_answer_that_began_before_its_look_brought_another_list_is_asked_again() {
        let list = RefCell::new(Arc::new("before"));
        let answer = saman::block_on_current(steady(
            || {
                let read = **list.borrow();
                let look = async {
                    let was = list.replace(Arc::new("saved"));
                    Ok((list.borrow().clone(), *was == "saved"))
                };
                (look, std::future::ready(Ok(read)))
            },
            // the list says the same from now on
            |_| true,
        ));
        assert_eq!(answer.unwrap().0, "saved");
    }
}

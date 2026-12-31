//! The hub's one owner of the language packs' states (`docs/develop/packs.md`, "The hub"). What a pack is at rest is read
//! from the disk at each question: the lock for a shipped pack, the record for a pack of another person. In memory is only
//! what is under way, what waits for the user's yes and what failed. Each change goes through
//! [`skald::state::transition`] and is one change of the bus store `packs`.
//!
//! The work of a call runs as a task of its own, so it goes on when the caller goes away. One fetch or build at a time.

use crate::front::Front;
use muninn::index::{Asked, Index};
use runstav::methods::packs::{
    AddParams, InstallParams, MissingPacks, MissingParams, PackList, PackOffer, PackRow,
    PackSource, PackState, RemoveParams,
};
use runstav::methods::shelf::{ProjectParams, ShelfId, ShelfRemove};
use runstav::methods::{Empty, Params};
use runstav::paths::{self, Env};
use runstav::wire::{Error, ErrorCode};
use serde_json::{Value, json};
use skald::operate::{self, BuildError, Offer, Wanted};
use skald::state::{Event, Reason, State, Step, transition};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// The packs' store on the bus.
pub const STORE: &str = "packs";

fn invalid(message: impl ToString) -> Error {
    Error::new(ErrorCode::InvalidParams, message.to_string())
}

fn internal(message: impl ToString) -> Error {
    Error::new(ErrorCode::Internal, message.to_string())
}

/// F on a blocking thread.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce(&saman::Blocking) -> Result<T, Error> + Send + 'static,
) -> Result<T, Error> {
    crate::clock::blocking(f).await.map_err(internal)?
}

/// What is kept of a pack that is not at rest.
#[derive(Default)]
struct Held {
    state: State,
    /// The source that was read, from the question to the end of its build.
    offer: Option<Offer>,
}

pub struct Packs {
    held: Mutex<BTreeMap<String, Held>>,
    /// The numbers of the operations.
    ops: AtomicU64,
    store: straumr::Volatile,
    env: OnceLock<Env>,
    /// One fetch or build at a time: each can take gigabytes.
    turn: tokio::sync::Semaphore,
    /// The extensions of the signed list; they tell their changes in the same store.
    shelf: Arc<crate::shelf::Shelf>,
}

impl Packs {
    pub(crate) fn shelf(&self) -> &Arc<crate::shelf::Shelf> {
        &self.shelf
    }

    /// The hub's environment, once it is open.
    pub(crate) fn env(&self) -> Option<&Env> {
        self.env.get()
    }
}

/// The folders of the packs.
#[derive(Clone)]
struct Folders {
    env: Env,
    packs: PathBuf,
    config: PathBuf,
}

impl Folders {
    fn lock(&self, b: &saman::Blocking) -> Result<skald::lock::Lock, Error> {
        kvedja::packs_cli::lock_of(b, &self.config).map_err(internal)
    }

    /// Where the disk says the pack NAME stands.
    fn disk(&self, b: &saman::Blocking, name: &str) -> Result<State, Error> {
        if skald::builtin::get(name).is_some() {
            return Ok(operate::shipped_state(&self.lock(b)?, name));
        }
        let installed = skald::installed::read(b, &self.packs, name).map_err(internal)?;
        Ok(match installed {
            Some(i) => State::Installed {
                version: i.record.tree,
            },
            None => State::Absent,
        })
    }

    fn staging(&self, name: &str) -> PathBuf {
        self.packs.join(operate::STAGING).join(name)
    }

    /// The pack job's options with its staging folder at STAGING, each child of it in the sandbox.
    fn job(&self, b: &saman::Blocking, staging: PathBuf) -> skald::job::Options {
        kvedja::packs_cli::job_options(b, &self.env, &staging)
    }
}

fn row(name: &str, state: &State, offer: Option<&Offer>) -> PackRow {
    let (wire, step, reason) = match state {
        State::Absent => (PackState::Absent, None, None),
        State::Asked { .. } => (PackState::Asked, None, None),
        State::Working { step, .. } => {
            let step = match step {
                Step::Fetch => "fetch",
                Step::Build { .. } => "build",
                Step::Release { .. } => "release",
            };
            (PackState::Working, Some(step.to_owned()), None)
        }
        State::Installed { .. } => (PackState::Installed, None, None),
        State::Failed { why, .. } => {
            let why = match why {
                Reason::Interrupted => "drgnx stopped before it ended".to_owned(),
                Reason::Fetch(m) | Reason::Build(m) => m.clone(),
                Reason::Changed => "the source is not the tree that you said yes to".to_owned(),
            };
            (PackState::Failed, None, Some(why))
        }
        State::Removed => (PackState::Removed, None, None),
    };
    let asked = match (state, offer) {
        (State::Asked { commit, tree, .. }, Some(offer)) => Some(PackOffer {
            tree: tree.clone(),
            commit: commit.clone(),
            rights: offer.rights(),
        }),
        _ => None,
    };
    PackRow {
        name: name.to_owned(),
        shipped: skald::builtin::get(name).is_some(),
        state: wire,
        step,
        version: state.installed().cloned(),
        offer: asked,
        reason,
    }
}

impl Packs {
    /// The owner, publishing its changes on BUS as the store [`STORE`] of INSTANCE.
    pub fn publishing(bus: &straumr::Bus, instance: String) -> Arc<Packs> {
        Arc::new_cyclic(|me: &std::sync::Weak<Packs>| {
            let me = me.clone();
            let told = Box::new(move |names| {
                if let Some(packs) = me.upgrade() {
                    packs.store.transition(straumr::Delta::Packs { names });
                }
            });
            Packs {
                held: Mutex::default(),
                ops: AtomicU64::new(1),
                store: straumr::Volatile::new(bus, STORE, instance),
                env: OnceLock::new(),
                turn: tokio::sync::Semaphore::new(1),
                shelf: crate::shelf::Shelf::new(
                    skald::signature::RELEASE_KEYS,
                    skald::builtin::release_folder(),
                    told,
                ),
            }
        })
    }

    /// Called once at the hub's start, before it serves: a pack whose operation the last stop ended is `failed`, its
    /// staged source goes, and so does each version folder that no record names.
    pub async fn open(&self, env: Env) {
        if self.env.set(env).is_err() {
            tracing::warn!("the packs are open already");
            return;
        }
        let Ok(at) = self.folders() else { return };
        let (shelf, env) = (self.shelf.clone(), at.env.clone());
        if let Err(e) = blocking(move |b| {
            shelf.open(b, env);
            Ok(())
        })
        .await
        {
            tracing::warn!("extensions: {}", e.message);
        }
        let ended = blocking(move |b| {
            let ended: Vec<(String, State)> = operate::interrupted(b, &at.packs)
                .into_iter()
                .map(|name| {
                    let disk = at.disk(b, &name)?;
                    Ok((name, disk))
                })
                .collect::<Result<_, Error>>()?;
            operate::clear(b, &at.packs);
            Ok(ended)
        })
        .await;
        match ended {
            Ok(ended) => {
                for (name, disk) in ended {
                    // what a stop leaves of an operation is its staged source: it was at work
                    let working = State::Working {
                        op: 0,
                        step: Step::Fetch,
                        had: disk.installed().cloned(),
                    };
                    self.apply(&name, &working, Event::Restart);
                }
            }
            Err(e) => tracing::warn!(
                "packs: the folders could not be read at the start: {}",
                e.message
            ),
        }
    }

    fn folders(&self) -> Result<Folders, Error> {
        let env = self
            .env
            .get()
            .ok_or_else(|| internal("the packs are not open"))?;
        Ok(Folders {
            env: env.clone(),
            packs: paths::data_dir(env).join("packs"),
            config: paths::config_dir(env),
        })
    }

    fn op(&self) -> u64 {
        self.ops.fetch_add(1, Ordering::Relaxed)
    }

    /// EVENT applied to the pack NAME, which is in AT_REST when nothing of it is kept. The answer is its state after.
    fn apply(&self, name: &str, at_rest: &State, event: Event) -> State {
        let next = {
            let mut held = saman::lock(&self.held);
            let now = held.get(name).map_or(at_rest, |h| &h.state);
            let next = transition(now, event);
            if next == *now {
                return next;
            }
            // at rest the disk says it, but for a failure
            if next.at_rest() && !matches!(next, State::Failed { .. }) {
                held.remove(name);
            } else {
                held.entry(name.to_owned()).or_default().state = next.clone();
            }
            next
        };
        self.store.transition(straumr::Delta::Packs {
            names: BTreeSet::from([name.to_owned()]),
        });
        next
    }

    /// The packs on the disk changed by another writer (`drgnx packs install`), so each shipped pack is told again. The
    /// lock is the truth: a follower reads it.
    pub fn disk_moved(&self) {
        let names = skald::builtin::manifests()
            .iter()
            .map(|m| m.pack.clone())
            .collect();
        self.store.transition(straumr::Delta::Packs { names });
    }

    /// Keeps the source that the user is asked about, for the build.
    fn keep_offer(&self, name: &str, offer: Offer) {
        saman::lock(&self.held)
            .entry(name.to_owned())
            .or_default()
            .offer = Some(offer);
    }

    fn state(&self, name: &str) -> Option<State> {
        saman::lock(&self.held).get(name).map(|h| h.state.clone())
    }

    fn offer(&self, name: &str) -> Option<Offer> {
        saman::lock(&self.held)
            .get(name)
            .and_then(|h| h.offer.clone())
    }

    /// The row of the pack NAME now.
    async fn row(&self, name: &str) -> Result<PackRow, Error> {
        let at = self.folders()?;
        let of = name.to_owned();
        let disk = blocking(move |b| at.disk(b, &of)).await?;
        let state = self.state(name).unwrap_or(disk);
        Ok(row(name, &state, self.offer(name).as_ref()))
    }

    async fn list(&self) -> Result<PackList, Error> {
        let at = self.folders()?;
        let held: Vec<String> = saman::lock(&self.held).keys().cloned().collect();
        let on_disk = blocking(move |b| {
            let lock = at.lock(b)?;
            let mut states: BTreeMap<String, State> = skald::builtin::manifests()
                .iter()
                .map(|m| (m.pack.clone(), operate::shipped_state(&lock, &m.pack)))
                .collect();
            for i in skald::installed::all(b, &at.packs) {
                let version = i.record.tree;
                states.insert(i.name, State::Installed { version });
            }
            for name in held {
                states.entry(name).or_insert(State::Absent);
            }
            Ok(states)
        })
        .await?;
        let packs = on_disk
            .into_iter()
            .map(|(name, disk)| {
                let state = self.state(&name).unwrap_or(disk);
                row(&name, &state, self.offer(&name).as_ref())
            })
            .collect();
        Ok(PackList { packs })
    }

    /// Reads the source of a pack and asks about it.
    async fn add(&self, wanted: Wanted) -> Result<PackRow, Error> {
        let at = self.folders()?;
        let _turn = self.turn.acquire().await.map_err(internal)?;
        let op = self.op();
        let read = at.clone();
        let offer = blocking(move |b| {
            let staging = read.staging(&format!("op-{op}"));
            let opts = read.job(b, staging.join("job"));
            operate::offer(b, &staging, &wanted, &opts).map_err(invalid)
        })
        .await?;
        let name = offer.name.clone();
        let (of, moved) = (name.clone(), at.clone());
        let disk = blocking(move |b| moved.disk(b, &of)).await?;
        let commit = match &offer.origin {
            skald::installed::Origin::Git { commit, .. } => Some(commit.clone()),
            skald::installed::Origin::Folder { .. } => None,
        };
        let started = self.apply(&name, &disk, Event::Add { op });
        if !matches!(started, State::Working { op: of, .. } if of == op) {
            let staging = at.staging(&format!("op-{op}"));
            blocking(move |b| {
                operate::discard(b, &staging);
                Ok(())
            })
            .await?;
            return Err(invalid(format!("{name} is busy")));
        }
        let (from, to) = (at.staging(&format!("op-{op}")), at.staging(&name));
        let moved = to.clone();
        let renamed = blocking(move |b| {
            operate::discard(b, &moved);
            eitri::rename_dir(b, &from, &moved).map_err(internal)
        })
        .await;
        if let Err(e) = renamed {
            let why = Reason::Fetch(e.message.clone());
            self.apply(&name, &disk, Event::Failed { op, why });
            return Err(e);
        }
        let offer = Offer {
            dir: to.join("tree"),
            ..offer
        };
        let fetched = Event::Fetched {
            op,
            commit,
            tree: offer.tree.clone(),
        };
        self.keep_offer(&name, offer);
        self.apply(&name, &disk, fetched);
        self.row(&name).await
    }

    /// Installs the shipped pack NAME.
    async fn install_shipped(&self, name: String, index: Arc<dyn Index>) -> Result<PackRow, Error> {
        let at = self.folders()?;
        let (of, read) = (name.clone(), at.clone());
        let disk = blocking(move |b| read.disk(b, &of)).await?;
        let (op, tree) = (self.op(), operate::SHIPPED.to_owned());
        let started = self.apply(&name, &disk, Event::Add { op });
        if !matches!(started, State::Working { op: of, .. } if of == op) {
            return Err(invalid(format!("{name} is busy")));
        }
        let fetched = Event::Fetched {
            op,
            commit: None,
            tree: tree.clone(),
        };
        self.apply(&name, &disk, fetched);
        self.apply(&name, &disk, Event::Yes { op, tree });
        let turn = self.turn.acquire().await.map_err(internal)?;
        let of = name.clone();
        let built = blocking(move |b| {
            kvedja::packs_cli::install_shipped(b, &at.env, &of).map_err(internal)
        })
        .await;
        drop(turn);
        match built {
            Ok(()) => {
                self.apply(&name, &disk, Event::Built { op });
                reload(&*index).await;
                self.row(&name).await
            }
            Err(e) => {
                let why = Reason::Build(e.message.clone());
                self.apply(&name, &disk, Event::Failed { op, why });
                Err(e)
            }
        }
    }

    /// Builds the pack NAME whose tree TREE the user said yes to.
    async fn yes(
        &self,
        name: String,
        tree: String,
        index: Arc<dyn Index>,
    ) -> Result<PackRow, Error> {
        let at = self.folders()?;
        let (of, read) = (name.clone(), at.clone());
        let disk = blocking(move |b| read.disk(b, &of)).await?;
        let (Some(State::Asked { tree: shown, .. }), Some(offer)) =
            (self.state(&name), self.offer(&name))
        else {
            return Err(invalid(format!("{name} waits for no yes: add it first")));
        };
        if shown != tree {
            return Err(invalid(format!(
                "{name} was shown with another tree: add it again"
            )));
        }
        let op = self.op();
        let started = self.apply(&name, &disk, Event::Yes { op, tree });
        if !matches!(started, State::Working { op: of, .. } if of == op) {
            return Err(invalid(format!("{name} is busy")));
        }
        let turn = self.turn.acquire().await.map_err(internal)?;
        let of = name.clone();
        let built = crate::clock::blocking(move |b| {
            let staging = at.staging(&of);
            let opts = at.job(b, staging.join("job"));
            let built = operate::build(b, &at.packs, &offer, &opts);
            operate::discard(b, &staging);
            built
        })
        .await
        .unwrap_or_else(|e| Err(BuildError::Failed(e.to_string())));
        drop(turn);
        match built {
            Ok(()) => {
                self.apply(&name, &disk, Event::Built { op });
                reload(&*index).await;
                self.row(&name).await
            }
            Err(why) => {
                let (why, said) = match why {
                    BuildError::Changed => (
                        Reason::Changed,
                        "the source changed since it was shown".to_owned(),
                    ),
                    BuildError::Failed(m) => (Reason::Build(m.clone()), m),
                };
                self.apply(&name, &disk, Event::Failed { op, why });
                Err(internal(said))
            }
        }
    }

    /// Removes the pack NAME; a pack that waits for a yes gets a no.
    async fn remove(&self, name: String, index: Arc<dyn Index>) -> Result<PackRow, Error> {
        let at = self.folders()?;
        let (of, read) = (name.clone(), at.clone());
        let disk = blocking(move |b| read.disk(b, &of)).await?;
        match self.state(&name) {
            Some(State::Asked { .. }) => {
                self.apply(&name, &disk, Event::Cancel);
                let staging = at.staging(&name);
                blocking(move |b| {
                    operate::discard(b, &staging);
                    Ok(())
                })
                .await?;
                return self.row(&name).await;
            }
            Some(State::Working { .. }) => {
                return Err(invalid(format!("{name} is busy: remove it when that ends")));
            }
            _ => {}
        }
        let (op, shipped) = (self.op(), skald::builtin::get(&name).is_some());
        let started = self.apply(&name, &disk, Event::Remove { op, shipped });
        if !matches!(started, State::Working { op: of, .. } if of == op) {
            return Err(invalid(format!("{name} is not installed")));
        }
        let of = name.clone();
        let removed = blocking(move |b| {
            if shipped {
                kvedja::packs_cli::remove_shipped(b, &at.config, &of).map_err(internal)
            } else {
                operate::forget(b, &at.packs, &of).map_err(internal)
            }
        })
        .await;
        match removed {
            Ok(()) => {
                self.apply(&name, &disk, Event::Released { op });
                reload(&*index).await;
                self.row(&name).await
            }
            Err(e) => {
                let why = Reason::Build(e.message.clone());
                self.apply(&name, &disk, Event::Failed { op, why });
                Err(e)
            }
        }
    }

    /// The shipped packs that the files of the project at ROOT need and that are not installed.
    async fn missing(&self, root: PathBuf) -> Result<MissingPacks, Error> {
        let at = self.folders()?;
        let packs = blocking(move |b| {
            let files = files_of(b, &root)?;
            let lock = at.lock(b)?;
            Ok(operate::missing(files.iter().map(String::as_str), |name| {
                matches!(operate::shipped_state(&lock, name), State::Installed { .. })
            }))
        })
        .await?;
        Ok(MissingPacks { packs })
    }
}

/// Has the search's process read the packs again.
pub(crate) async fn reload(index: &dyn Index) {
    match index.ask(Params::SearchPacksReload(Empty {})).await {
        Ok(Err(e)) => tracing::warn!("packs: the search did not read them again: {}", e.message),
        Err(_) => tracing::error!("packs: the search takes no reload"),
        Ok(Ok(_)) => {}
    }
}

/// WORK as a task of its own, so it goes on when its caller goes away.
async fn own(
    work: impl Future<Output = Result<PackRow, Error>> + Send + 'static,
) -> Result<Value, Error> {
    let row = crate::clock::spawn("packs:job", work)
        .await
        .map_err(internal)??;
    Ok(json!(row))
}

/// The `packs/*` methods.
pub async fn serve(f: &Front, p: Params) -> Asked {
    let packs = f.packs.clone();
    Ok(match p {
        Params::PacksList(Empty {}) => packs.list().await.map(|l| json!(l)),
        Params::PacksMissing(MissingParams { project }) => packs
            .missing(PathBuf::from(project.as_str()))
            .await
            .map(|m| json!(m)),
        Params::PacksAdd(AddParams { source }) => {
            let wanted = match source {
                PackSource::Folder { path } => Wanted::Folder(PathBuf::from(path.as_str())),
                PackSource::Git { address, commit } => Wanted::Git { address, commit },
            };
            own(async move { packs.add(wanted).await }).await
        }
        Params::PacksInstall(InstallParams { name, tree }) => {
            let index = f.search.owned();
            match tree {
                Some(tree) => own(async move { packs.yes(name, tree, index).await }).await,
                None if skald::builtin::get(&name).is_some() => {
                    own(async move { packs.install_shipped(name, index).await }).await
                }
                None => Err(invalid(format!(
                    "{name} is not a shipped pack: add it first, and say yes to its tree"
                ))),
            }
        }
        Params::PacksRemove(RemoveParams { name }) => {
            let index = f.search.owned();
            own(async move { packs.remove(name, index).await }).await
        }
        Params::ExtensionsInstall(p) => {
            packs.shelf.reaches(f.search.owned());
            packs.shelf.install(p).await.map(|r| json!(r))
        }
        Params::ExtensionsUpdate(p) => {
            packs.shelf.reaches(f.search.owned());
            packs.shelf.update(p).await.map(|r| json!(r))
        }
        Params::ExtensionsInspect(p) => on_shelf(&packs, move |b, shelf| shelf.inspect(b, p)).await,
        Params::ExtensionsAdd(p) => {
            packs.shelf.reaches(f.search.owned());
            let done = on_shelf(&packs, move |b, shelf| shelf.add(b, p)).await;
            packs.shelf.build_pending();
            reload(&*f.search.owned()).await;
            done
        }
        Params::ExtensionsPage(ShelfId { id }) => {
            let parsers = f.search.parsers().current();
            on_shelf(&packs, move |b, shelf| {
                let mut page = shelf.page(b, &id)?;
                if page.row.reason.is_none() {
                    page.row.reason = parsers.query_fault(b, &id);
                }
                Ok(page)
            })
            .await
        }
        Params::ExtensionsBack(ShelfId { id }) => {
            let done = on_shelf(&packs, move |b, shelf| shelf.back(b, &id)).await;
            reload(&*f.search.owned()).await;
            done
        }
        Params::ExtensionsShelf(Empty {}) => on_shelf(&packs, |b, shelf| shelf.shelf(b)).await,
        Params::ExtensionsRefresh(Empty {}) => on_shelf(&packs, |b, shelf| shelf.refresh(b)).await,
        Params::ExtensionsStop(Empty {}) => on_shelf(&packs, |b, shelf| shelf.stop(b)).await,
        Params::ExtensionsRemove(p) => remove_extension(f, &packs, p).await,
        Params::ExtensionsMissing(ProjectParams { project }) => {
            let root = PathBuf::from(project.as_str());
            on_shelf(&packs, move |b, shelf| {
                shelf.missing(b, &files_of(b, &root)?)
            })
            .await
        }
        p => return Err(Box::new(p)),
    })
}

/// `extensions/remove`: the yes is asked while the agent program has a folder with something in it, and its sessions
/// end before that folder goes.
async fn remove_extension(f: &Front, packs: &Arc<Packs>, p: ShelfRemove) -> Result<Value, Error> {
    let ShelfRemove { id, confirmed } = p;
    let asked = id.clone();
    on_shelf(packs, move |b, shelf| {
        shelf.may_remove(b, &asked, confirmed)
    })
    .await?;
    // a user's own profile of the same name is not this extension's
    let agent = f
        .settings
        .find_profile(&id)
        .is_some_and(|p| p.extension.is_some());
    let hub = einherjar::host::Host::agent_hub(f);
    let name = id.clone();
    let end = agent.then(|| hub.end_agent(&name));
    let holder = f.colours.clone();
    let done = ended_then(&name, end, || {
        on_shelf(packs, move |b, shelf| {
            // the colour processes of its open files end before its folders go
            holder.forget(b, &id);
            let done = shelf.remove(b, &id);
            // one that was opened between the two
            holder.forget(b, &id);
            done
        })
    })
    .await?;
    reload(&*f.search.owned()).await;
    Ok(done)
}

/// The sessions of the agent program ID end (END says whether one is left), and only then does REMOVE run: while one is
/// left, nothing is removed. END is none for an extension with no agent program.
async fn ended_then<R>(
    id: &str,
    end: Option<impl std::future::Future<Output = bool>>,
    remove: impl FnOnce() -> R,
) -> Result<Value, Error>
where
    R: std::future::Future<Output = Result<Value, Error>>,
{
    if let Some(end) = end
        && end.await
    {
        return Err(invalid(format!(
            "A session of {id} did not end, so nothing was removed. Stop it and try again."
        )));
    }
    remove().await
}

#[cfg(test)]
mod tests;

/// DO on the extensions' owner, on a blocking thread.
async fn on_shelf<T: serde::Serialize + Send + 'static>(
    packs: &Arc<Packs>,
    act: impl FnOnce(&saman::Blocking, &crate::shelf::Shelf) -> Result<T, Error> + Send + 'static,
) -> Result<Value, Error> {
    let shelf = packs.shelf.clone();
    let done = blocking(move |b| act(b, &shelf)).await?;
    Ok(json!(done))
}

/// The names of the files of the project at ROOT, as the search has them, with git or without.
fn files_of(b: &saman::Blocking, root: &std::path::Path) -> Result<Vec<String>, Error> {
    let caller = hrafn::files::Caller::Agent;
    hrafn::rank::names(b, root, false, caller, &[])
        .map_err(|e| invalid(format!("the files of {}: {e}", root.display())))
}

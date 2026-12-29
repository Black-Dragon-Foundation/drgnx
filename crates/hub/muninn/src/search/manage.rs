//! Managing indexing (Hrafn redesign §11A): every root's index has a state the user controls, kept in its store's
//! metadata (`index_state`), so a hub restart or a file change does not undo it.
//!
//! - **pause** (`search/pause`): the batch in flight finishes, then tier 2 does nothing until **resume**; queries still
//!   answer from what is indexed. **resume** continues with the keys still missing: nothing done is redone.
//! - **stop** (`search/stop`): the running build is cancelled now and the finished part kept; the watcher stays on, and
//!   the next change or `search/index` continues from there.
//! - **delete** (`search/delete`): the root's stores (its code and its change history) and packs go, and its vectors with
//!   them, except those another root's store still holds; the deletion is recorded with its reason. It asks first (`--yes`
//!   skips the question) and is the user's only: no MCP tool reaches it. The index of a root that the user's deny-list
//!   refuses goes the same way, without its packs.
//! - **Automatic pauses** (battery, load, the disk floor, no embedder, the engine's wait, a failed pass until its
//!   retry) hold and clear by themselves, and never clear the user's pause: [`RootState`] says which reason holds, the
//!   user's first.
//! - **index now** is the user's too ([`UserSet::now`]), kept beside the state: until nothing is missing.
//! - **list** and **status** are what an agent may see too.

use super::caches::Caches;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The store metadata key of the user's state.
pub const META_STATE: &str = "index_state";

/// Why a root's index waits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PauseWhy {
    /// `search pause`.
    User,
    /// On battery, with only local sources to fill.
    Battery,
    /// The machine is busy.
    Load,
    /// The disk is near its floor.
    DiskFloor,
    /// A store's disk is slow and holds tier 2: urdr's own reason, and the store that gave it.
    StoreSlow(super::project::Slow),
    /// The user bypasses a problem of the deny-list.
    DenyList,
    /// No source answers.
    NoEmbedder,
    /// The `embed` chain names the local engine, and it waits (on battery, no GPU, not installed): its own reason.
    Engine(String),
    /// The last pass failed (the store, a cache, every source of a chain down): its reason; tried again when due.
    Failed(String),
}

impl PauseWhy {
    pub fn name(&self) -> &'static str {
        match self {
            PauseWhy::User => "user",
            PauseWhy::Battery => "battery",
            PauseWhy::Load => "load",
            PauseWhy::DiskFloor => "disk-floor",
            PauseWhy::StoreSlow(_) => "store-slow",
            PauseWhy::DenyList => "deny-list",
            PauseWhy::NoEmbedder => "no-embedder",
            PauseWhy::Engine(_) => "engine",
            PauseWhy::Failed(_) => "failed",
        }
    }

    /// What `status` says of it.
    pub fn text(&self) -> String {
        match self {
            PauseWhy::User => "paused by the user: `search resume` goes on".into(),
            PauseWhy::Battery => "on battery: waits for AC (or `search index --now`)".into(),
            PauseWhy::Load => "the machine is busy: waits until it is not".into(),
            PauseWhy::DiskFloor => "the disk is near its floor: waits for space".into(),
            PauseWhy::StoreSlow(why) => {
                format!(
                    "a store's disk is slow ({}): waits until it clears",
                    why.text()
                )
            }
            PauseWhy::DenyList => {
                "you bypass a problem of the deny-list: no new vectors until the file is right"
                    .into()
            }
            PauseWhy::NoEmbedder => "no embedder answers: waits for one".into(),
            PauseWhy::Engine(why) => format!("waits for the engine: {why}"),
            PauseWhy::Failed(why) => format!("the last pass failed: {why}; it is tried again"),
        }
    }
}

/// A root's index as the user sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RootState {
    /// Nothing to do.
    Idle,
    /// Filling vectors.
    Running,
    /// Waiting, and why.
    Paused(PauseWhy),
    /// Stopped by the user: the next change or `index` continues.
    Stopped,
}

impl RootState {
    pub fn name(&self) -> &'static str {
        match self {
            RootState::Idle => "idle",
            RootState::Running => "running",
            RootState::Paused(_) => "paused",
            RootState::Stopped => "stopped",
        }
    }

    pub fn why(self) -> Option<PauseWhy> {
        match self {
            RootState::Paused(w) => Some(w),
            _ => None,
        }
    }
}

/// The wire's reason for a pause: the one mapping (an exhaustive `match`).
impl From<&PauseWhy> for runstav::methods::search::PauseWhy {
    fn from(why: &PauseWhy) -> Self {
        use runstav::methods::search::PauseWhy as Wire;
        match why {
            PauseWhy::User => Wire::User,
            PauseWhy::Battery => Wire::Battery,
            PauseWhy::Load => Wire::Load,
            PauseWhy::DiskFloor => Wire::DiskFloor,
            PauseWhy::StoreSlow(_) => Wire::StoreSlow,
            PauseWhy::DenyList => Wire::DenyList,
            PauseWhy::NoEmbedder => Wire::NoEmbedder,
            PauseWhy::Engine(_) => Wire::Engine,
            PauseWhy::Failed(_) => Wire::Failed,
        }
    }
}

/// The wire's state of a root: the one mapping (an exhaustive `match`), with the words of the reason.
impl From<&RootState> for runstav::methods::search::IndexState {
    fn from(state: &RootState) -> Self {
        use runstav::methods::search::IndexState as Wire;
        match state {
            RootState::Idle => Wire::Idle,
            RootState::Running => Wire::Running,
            RootState::Paused(why) => Wire::Paused {
                why: why.into(),
                text: why.text(),
            },
            RootState::Stopped => Wire::Stopped,
        }
    }
}

/// What the user set, as the store's metadata holds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserState {
    On,
    Paused,
    Stopped,
}

impl UserState {
    pub fn as_str(self) -> &'static str {
        match self {
            UserState::On => "on",
            UserState::Paused => "paused",
            UserState::Stopped => "stopped",
        }
    }

    pub fn parse(s: Option<&str>) -> UserState {
        match s {
            Some("paused") => UserState::Paused,
            Some("stopped") => UserState::Stopped,
            _ => UserState::On,
        }
    }
}

/// What the user set, all of it: the state, and `index now` (tier 2 runs on battery and on a busy machine until nothing
/// is missing). Both are kept in the store's [`META_STATE`] (`on`, `paused now`, …), so a restart, a stop or a resume
/// keeps `index now` until nothing is missing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UserSet {
    pub state: UserState,
    pub now: bool,
}

impl UserSet {
    pub fn as_string(self) -> String {
        match self.now {
            true => format!("{} now", self.state.as_str()),
            false => self.state.as_str().to_owned(),
        }
    }

    pub fn parse(s: Option<&str>) -> UserSet {
        let (state, now) = match s.and_then(|s| s.strip_suffix(" now")) {
            Some(rest) => (Some(rest), true),
            None => (s, false),
        };
        UserSet {
            state: UserState::parse(state),
            now,
        }
    }
}

/// The user's STATE written to the store ID, whose project is not open (`index now` kept): it holds when the project is
/// next opened. The caller keeps the project from opening until this ends, since an open project is the one writer of its
/// row (`Project::pause`, `resume`, `stop`).
pub async fn set_closed(
    caches: &Arc<Caches>,
    id: &str,
    parsers: Arc<hrafn::chunk::Parsers>,
    state: UserState,
) -> villa::Result<()> {
    let (opener, named) = (caches.clone(), id.to_owned());
    let store = saman::blocking::SQLITE
        .run("open_store", move |b| opener.open_store(b, &named, parsers))
        .await?
        .map_err(|e| villa::Error::io(e.to_string()))?;
    let written = async {
        let was = store.meta_get(META_STATE).await?;
        let set = UserSet {
            state,
            ..UserSet::parse(was.as_deref())
        };
        store.meta_set(META_STATE, &set.as_string()).await
    }
    .await;
    // ended before the project's next open
    super::packs::end_if_sole(store)
        .await
        .map_err(|e| villa::Error::io(e.to_string()))?;
    written.map_err(|e| villa::Error::io(e.to_string()))
}

/// What a delete freed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Deleted {
    /// Bytes of the store and the packs.
    pub bytes: u64,
    /// Vectors no other root held.
    pub vectors: u64,
    /// Packs removed from the root's `.drgnx/packs/`.
    pub packs: u64,
}

/// The base checkout of the store ID under STATE, read from its file: none when there is no such store, or it names none.
pub async fn base_of(state: &Path, id: &str) -> Option<PathBuf> {
    let db = hrafn::CodeStore::path_of(state, id);
    crate::clock::blocking(move |_b| {
        let c = urdr::open_probe(&db).ok()?;
        urdr::meta(&c, super::project::META_BASE_ROOT).ok()?
    })
    .await
    .ok()?
    .map(PathBuf::from)
}

/// What the user set for the index of the store ID under STATE, read from its file: none when there is no index.
pub async fn user_state_of(state: &Path, id: &str) -> Option<UserState> {
    let db = hrafn::CodeStore::path_of(state, id);
    crate::clock::blocking(move |_b| {
        let c = urdr::open_probe(&db).ok()?;
        let set = urdr::meta(&c, META_STATE).ok()?;
        Some(UserSet::parse(set.as_deref()).state)
    })
    .await
    .ok()?
}

/// Deletes the index of the store ID (`<state>/code/<ID>.db` and `<state>/history/<ID>.db`, its base checkout BASE): its
/// holds in every cache of CACHES (with the vectors only it held), the files of both stores, and BASE's `.drgnx/packs/`
/// (none: the packs stay). The project must be closed.
pub async fn delete_root(caches: &Caches, id: &str, base: Option<&Path>) -> villa::Result<Deleted> {
    // the store first: a cache opened after this registers no hold for it again
    let (state, id_owned, base) = (
        caches.state().to_path_buf(),
        id.to_owned(),
        base.map(Path::to_path_buf),
    );
    let mut gone =
        crate::clock::blocking(move |b| remove_files(b, &state, &id_owned, base.as_deref()))
            .await??;
    for ident in caches.stored_async().await? {
        let cache = caches
            .get(&ident)
            .await
            .map_err(|e| villa::Error::io(e.to_string()))?;
        for holder in [id, &super::history::holder_id(id)] {
            gone.vectors += u64::from(
                cache
                    .drop_holder(holder)
                    .await
                    .map_err(|e| villa::Error::invalid(e.to_string()))?,
            );
        }
    }
    Ok(gone)
}

/// The store ID's files under STATE removed, and BASE's `.drgnx/packs/`: what that freed (no vectors yet). Blocking.
fn remove_files(
    b2: &saman::Blocking,
    state: &Path,
    id: &str,
    base: Option<&Path>,
) -> villa::Result<Deleted> {
    let mut gone = Deleted {
        bytes: 0,
        vectors: 0,
        packs: 0,
    };
    for f in store_files(state, id) {
        if let Ok(m) = eitri::fs::metadata(b2, &f) {
            // SQLite removes `-wal` and `-shm` itself when the last connection of a dropped store closes, which can
            // come between the size read and the removal: a file that is gone already is freed, not an error
            match eitri::fs::remove_file(b2, &f) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(villa::Error::io(format!("{}: {e}", f.display()))),
            }
            gone.bytes += m.len();
        }
    }
    if let Some(packs) = base.map(|b| b.join(".drgnx/packs"))
        && eitri::fs::is_dir(b2, &packs)
    {
        for e in eitri::fs::read_dir(b2, &packs)
            .map_err(|e| villa::Error::io(format!("{}: {e}", packs.display())))?
            .flatten()
        {
            let p = e.path();
            if let Ok(m) = eitri::fs::metadata(b2, &p) {
                gone.bytes += m.len();
                if p.extension().is_some_and(|x| x == "vpack") {
                    gone.packs += 1;
                }
            }
        }
        eitri::fs::remove_dir_all(b2, &packs)
            .map_err(|e| villa::Error::io(format!("{}: {e}", packs.display())))?;
    }
    Ok(gone)
}

/// The files of the project ID under STATE: the databases of its code and of its change history, each with its WAL and
/// shared-memory files.
pub fn store_files(state: &Path, id: &str) -> Vec<PathBuf> {
    [
        hrafn::CodeStore::path_of(state, id),
        super::history::history_path(state, id),
    ]
    .iter()
    .flat_map(|db| ["db", "db-wal", "db-shm"].map(|ext| db.with_extension(ext)))
    .collect()
}

#[cfg(test)]
mod remove_tests {
    //! test-pattern: handshake (C): the delete is held on one store file (`eitri::fs::disk`) while the test removes that
    //! file, as SQLite does when the last connection of a dropped store closes.
    use super::*;

    /// A store file that goes away while the delete runs (SQLite removes `-shm` and `-wal` when the last connection of
    /// a dropped store closes) is gone, not an error.
    #[test]
    fn a_store_file_that_goes_away_during_the_delete_is_gone_not_an_error() {
        saman::entry(|b2| {
            let state = tempfile::tempdir().unwrap();
            let files = store_files(state.path(), "p1");
            for f in &files {
                eitri::fs::create_dir_all(b2, f.parent().unwrap()).unwrap();
                eitri::fs::write(b2, f, b"x").unwrap();
            }
            let shm = files[2].clone();
            let moved = state.path().join("closed-by-sqlite");
            // the delete reads the file's size first; its removal is the call that is held
            let slow = eitri::fs::disk::slow_after(&shm, 1);
            let closer = saman::spawn_thread("muninn-store-closer", move |b| {
                slow.reached();
                eitri::fs::rename(b, &shm, &moved).unwrap();
                slow.release();
            })
            .unwrap();
            let gone = remove_files(b2, state.path(), "p1", None);
            saman::join(b2, closer).unwrap();
            assert!(gone.is_ok(), "a file that went away is an error: {gone:?}");
            assert!(
                files.iter().all(|f| !eitri::fs::present(b2, f)),
                "a store file is left"
            );
            assert_eq!(
                gone.unwrap().bytes,
                6,
                "every file that was there counts as freed"
            );
        })
        .unwrap();
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (no store, no clock, no process): the mapping of the hub's root state to the wire's.
    use super::*;
    use runstav::methods::search::{IndexState, PauseWhy as Wire};

    /// Every root state and every reason has one wire state, and it survives the wire.
    #[test]
    fn every_root_state_maps_to_one_wire_state() {
        let reasons = [
            (PauseWhy::User, Wire::User),
            (PauseWhy::Battery, Wire::Battery),
            (PauseWhy::Load, Wire::Load),
            (PauseWhy::DiskFloor, Wire::DiskFloor),
            (
                PauseWhy::StoreSlow(crate::search::project::Slow {
                    why: urdr::pressure::PressureWhy::BackgroundFull,
                    held_by: None,
                }),
                Wire::StoreSlow,
            ),
            (PauseWhy::DenyList, Wire::DenyList),
            (PauseWhy::NoEmbedder, Wire::NoEmbedder),
            (PauseWhy::Engine("not installed".into()), Wire::Engine),
            (PauseWhy::Failed("no disk".into()), Wire::Failed),
        ];
        let mut states: Vec<(RootState, IndexState)> = vec![
            (RootState::Idle, IndexState::Idle),
            (RootState::Running, IndexState::Running),
            (RootState::Stopped, IndexState::Stopped),
        ];
        for (why, wire) in reasons {
            let text = why.text();
            states.push((
                RootState::Paused(why),
                IndexState::Paused { why: wire, text },
            ));
        }
        for (state, expected) in states {
            let wire = IndexState::from(&state);
            assert_eq!(wire, expected, "{state:?}");
            let back: IndexState =
                serde_json::from_value(serde_json::to_value(&wire).unwrap()).unwrap();
            assert_eq!(back, wire, "{state:?} over the wire");
            assert_eq!(wire.name(), state.name(), "{state:?}: the name is the same");
        }
    }
}

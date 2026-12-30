//! The hub's side of the review and the undo (`laekr::review`, `docs/develop/review.md`): where the operation list
//! is, when it opens, where its news goes, and what the sessions record in it.

use crate::front::Front;
use einherjar::history::{CallEnd, CallStart, EditHistory, Operations, TreeHistory};
use hattr::host::Boxed;
use laekr::ops::{Changed, Ops, Slot, Told};
use std::path::Path;
use std::sync::Arc;

/// What an open of the list needs, taken from the front.
#[derive(Clone)]
struct Open {
    slot: Arc<Slot>,
    stores: runstav::stores::Stores,
    trees: eykt::snapshot::Checkpoints,
    disks: urdr::disk::Disks,
    told: Told,
}

impl Open {
    fn of(f: &Front) -> Option<Open> {
        let list = f.core.agents.list.clone();
        let edits = f.bus.edits.clone();
        let told: Told = Arc::new(move |changed: Changed| {
            let sessions = changed
                .sessions
                .iter()
                .map(|(sid, _)| sid.clone())
                .collect();
            for (sid, n) in &changed.sessions {
                list.set_review(sid, *n);
            }
            edits.transition(straumr::Delta::Edits {
                sessions,
                operations: changed.operations.into_iter().collect(),
            });
        });
        Some(Open {
            slot: f.core.operations.clone(),
            stores: f.stores.get()?.clone(),
            trees: f.dirs.get()?.checkpoints.clone(),
            disks: laekr::host::Host::disks(f),
            told,
        })
    }

    async fn get(&self) -> villa::Result<Arc<Ops>> {
        self.slot
            .get(
                &self.stores,
                &self.disks,
                self.trees.clone(),
                self.told.clone(),
            )
            .await
    }
}

/// `files/private` as the host of a message answers it, at the moment of the message.
struct Asked<'h>(&'h dyn einherjar::host::Host);

impl laekr::review::Shown for Asked<'_> {
    fn privacy<'a>(
        &'a self,
        paths: Vec<std::path::PathBuf>,
    ) -> Boxed<'a, villa::Result<Vec<runstav::methods::files::Privacy>>> {
        self.0.private(paths)
    }
}

impl Front {
    /// A command of the user writes below ROOT while the answer lives ([`Slot::writing`]).
    pub(crate) fn writing(&self, root: &str) -> laekr::ops::Writing {
        self.core.operations.writing(Path::new(root))
    }
}

/// `git/discard`, noted as the user's write: what it puts back is not the change of an agent that is at work.
pub(crate) async fn discard(
    f: &Front,
    p: runstav::methods::scm::Paths,
) -> Result<bool, runstav::wire::Error> {
    let root = std::path::PathBuf::from(p.root.as_str());
    let paths = p.paths.clone();
    let _writing: Vec<_> = paths
        .iter()
        .map(|path| f.core.operations.writing(&root.join(path)))
        .collect();
    let done = laekr::git_actions::discard(&f.shell_env, p).await;
    let noted = match operations(f).await {
        Ok(ops) => ops.hub_wrote(&root, paths, "editor").await,
        Err(e) => Err(e),
    };
    if let Err(e) = noted {
        tracing::warn!("a discard is not noted: {}", e.message());
    }
    done
}

/// The hub's operation list.
pub(crate) async fn operations(f: &Front) -> villa::Result<Arc<Ops>> {
    Open::of(f)
        .ok_or_else(|| villa::Error::unavailable("the hub's stores are not open yet"))?
        .get()
        .await
}

impl Operations for Open {
    fn begin<'a>(&'a self, call: CallStart) -> Boxed<'a, ()> {
        Box::pin(async move {
            let sid = call.session.clone();
            let done = match self.get().await {
                Ok(ops) => ops.begin(call).await,
                Err(e) => Err(e),
            };
            if let Err(e) = done {
                tracing::warn!(sid, "a call's start is not recorded: {}", e.message());
            }
        })
    }

    fn end<'a>(&'a self, call: CallEnd) -> Boxed<'a, ()> {
        Box::pin(async move {
            let sid = call.session.clone();
            let done = match self.get().await {
                Ok(ops) => ops.end(call).await,
                Err(e) => Err(e),
            };
            if let Err(e) = done {
                tracing::warn!(sid, "a call's end is not recorded: {}", e.message());
            }
        })
    }

    fn note<'a>(
        &'a self,
        front: &'a dyn einherjar::host::Host,
        session: &'a str,
    ) -> Boxed<'a, Option<(Vec<u64>, String)>> {
        Box::pin(self.note_of(front, session))
    }

    fn sent<'a>(&'a self, session: &'a str, entries: Vec<u64>) -> Boxed<'a, ()> {
        Box::pin(self.sent_of(session, entries))
    }
}

// The two of a message are below the two of a call.
impl Open {
    async fn note_of(
        &self,
        front: &dyn einherjar::host::Host,
        sid: &str,
    ) -> Option<(Vec<u64>, String)> {
        let done = match self.get().await {
            Ok(ops) => laekr::review::tell::note(&ops, &Asked(front), sid).await,
            Err(e) => Err(e),
        };
        done.unwrap_or_else(|e| {
            tracing::warn!(sid, "the undos are not told: {}", e.message());
            None
        })
    }

    async fn sent_of(&self, sid: &str, entries: Vec<u64>) {
        if entries.is_empty() {
            return;
        }
        let done = match self.get().await {
            Ok(ops) => laekr::review::tell::sent(&ops, sid, entries).await,
            Err(e) => Err(e),
        };
        if let Err(e) = done {
            tracing::warn!(sid, "a told undo stays: {}", e.message());
        }
    }
}

/// The sessions' histories: the streams, and beside them the operation list.
pub(crate) struct Histories {
    streams: laekr::streams::Sessions,
    operations: Option<Arc<dyn Operations>>,
}

impl Histories {
    pub(crate) fn new(streams: laekr::streams::Sessions, f: &Front) -> Histories {
        Histories {
            streams,
            operations: Open::of(f).map(|o| Arc::new(o) as Arc<dyn Operations>),
        }
    }
}

impl EditHistory for Histories {
    fn of_tree(&self, b: &saman::Blocking, root: &Path) -> Option<Arc<dyn TreeHistory>> {
        self.streams.of_tree(b, root)
    }

    fn operations(&self) -> Option<Arc<dyn Operations>> {
        self.operations.clone()
    }
}

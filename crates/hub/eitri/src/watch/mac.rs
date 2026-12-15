//! The owner on macOS: one FSEvents stream (a `notify` watcher) for the process. It is recursive underneath; each
//! subscriber's path and depth are matched here ([`super::reaches`]). No check of this tree runs this file: the next
//! macOS CI run does (docs/plans/drgnx/2026-12-15-file-watch-owner.ledger.md).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use notify::{RecursiveMode, Watcher};

use super::{Event, Kinds, Sub, Tell, reaches, refused};

struct Shared {
    next: u64,
    subs: BTreeMap<u64, Sub>,
}

pub(super) struct Owner {
    shared: Arc<Mutex<Shared>>,
    watcher: Mutex<notify::RecommendedWatcher>,
}

fn kinds_of(kind: &notify::EventKind) -> Kinds {
    use notify::EventKind as K;
    use notify::event::{AccessKind, AccessMode, ModifyKind, RenameMode};
    match kind {
        K::Create(_) => Kinds::CREATE,
        K::Remove(_) => Kinds::REMOVE | Kinds::REMOVE_SELF,
        K::Modify(ModifyKind::Name(RenameMode::From)) => Kinds::MOVED_OUT,
        K::Modify(ModifyKind::Name(RenameMode::To)) => Kinds::MOVED_IN,
        K::Modify(ModifyKind::Name(_)) => Kinds::MOVED_IN | Kinds::MOVED_OUT,
        K::Modify(ModifyKind::Metadata(_)) => Kinds::ATTRIB,
        K::Access(AccessKind::Close(AccessMode::Write)) => Kinds::CLOSE_WRITE,
        K::Access(_) => Kinds::NONE,
        K::Modify(_) | K::Any | K::Other => Kinds::MODIFY,
    }
}

/// Whether the event is about a folder.
fn is_dir(kind: &notify::EventKind) -> bool {
    use notify::EventKind as K;
    use notify::event::{CreateKind, RemoveKind};
    matches!(
        kind,
        K::Create(CreateKind::Folder) | K::Remove(RemoveKind::Folder)
    )
}

impl Owner {
    pub(super) fn start() -> villa::Result<Owner> {
        let shared = Arc::new(Mutex::new(Shared {
            next: 1,
            subs: BTreeMap::new(),
        }));
        let heard = shared.clone();
        let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            // the table's lock is released before a subscriber's function runs: it may take a lock of its own
            let mut out = Vec::new();
            {
                let st = saman::lock(&heard);
                match res {
                    Ok(ev) => {
                        let kinds = kinds_of(&ev.kind);
                        for path in &ev.paths {
                            for sub in st.subs.values() {
                                if reaches(&sub.root, sub.recursive, path) {
                                    let event = Event {
                                        path: path.clone(),
                                        kinds,
                                        is_dir: is_dir(&ev.kind),
                                        ..Event::default()
                                    };
                                    sub.hear(event, &mut out);
                                }
                            }
                        }
                    }
                    Err(_) => st.subs.values().for_each(|s| s.lost(&mut out)),
                }
            }
            out.into_iter().for_each(Tell::run);
        })
        .map_err(|e| villa::Error::unavailable(format!("the OS watch: {e}")))?;
        Ok(Owner {
            shared,
            watcher: Mutex::new(watcher),
        })
    }

    pub(super) fn add(&self, sub: Sub) -> villa::Result<u64> {
        // the watcher first, then the table: the callback takes only the table
        saman::lock(&self.watcher)
            .watch(&sub.root, RecursiveMode::Recursive)
            .map_err(|e| refused(&sub.root, std::io::Error::other(e)))?;
        let mut st = saman::lock(&self.shared);
        let id = st.next;
        st.next += 1;
        st.subs.insert(id, sub);
        Ok(id)
    }

    pub(super) fn sync(&self) {}

    pub(super) fn flush(&self) {}

    pub(super) fn remove(&self, id: u64) {
        let gone = {
            let mut st = saman::lock(&self.shared);
            let Some(sub) = st.subs.remove(&id) else {
                return;
            };
            let kept = st.subs.values().any(|s| s.root == sub.root);
            (!kept).then_some(sub.root)
        };
        if let Some(root) = gone
            && let Err(e) = saman::lock(&self.watcher).unwatch(&root)
        {
            tracing::debug!(error = %e, "a watch was gone already");
        }
    }
}

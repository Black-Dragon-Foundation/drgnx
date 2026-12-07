//! The project's watcher for the trees sessions work in: a second reader of its one stream of events (`Project::tap`), never a
//! second `notify` watcher. It does three things for each project, once: the files that change reach the index's overlays
//! as hints (the overlay of a worktree is checked again for them), the merge queue's ref watcher reads the same events,
//! and the integration branches are watched by their refs. A tree joins the project's watcher once.
//!
//! The streams take what changed in a tree from the sessions' claims, never from this watcher.

use hrafn::WatchEvent;

/// A file that changed in a tree of the project: the tree's key (`hrafn::MAIN_TREE` for the main checkout, else
/// [`muninn::search::key::worktree_key`]) and the path relative to the tree's root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Touched {
    pub worktree: String,
    pub path: String,
}

impl muninn::search::project::FileVersion for Touched {
    fn worktree_path(self) -> (String, String) {
        (self.worktree, self.path)
    }
}

/// What the watcher's event EV means to the index's overlays: the file it names. Git moves, locks and a lost queue are the
/// overlays' own: they watch their trees.
pub fn touched(_ev: &WatchEvent) -> Option<Touched> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    // pattern: D
    #[test]
    fn a_watcher_event_of_a_file_is_a_hint_for_its_overlay() {
        let file = WatchEvent::File {
            tree: "t1".into(),
            rel: "src/a.rs".into(),
        };
        assert_eq!(
            touched(&file),
            Some(Touched {
                worktree: "t1".into(),
                path: "src/a.rs".into()
            })
        );
        for other in [
            WatchEvent::Git { tree: "t1".into() },
            WatchEvent::Lock {
                tree: "t1".into(),
                held: true,
            },
            WatchEvent::Overflow,
            WatchEvent::Ref {
                branch: "main".into(),
            },
        ] {
            assert_eq!(touched(&other), None, "{other:?}");
        }
    }
}

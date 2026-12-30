//! Going back and forking, on the streams (`docs/develop/streams.md`, "What replaced the edit history"): the hub's side of
//! `history/revert/*`, `history/fork`, `history/fork/drop`, `history/compare`, `history/take` and `history/redo`. The text
//! the streams hold of each file is theirs (`streams::revert`, `streams::branches`); this module keeps the files, the
//! checkpoints and the trees right beside them.
//!
//! - [`origin`]: whose version a change is (pure): the hub's write, the watcher's event about it and a rescan are one.
//! - [`tree`]: what may be written into an agent's tree, a commit there inside its sandbox, and a fork's tree.
//! - [`revert`]: revert to here, the `history/revert/*` methods over the pure order in `revert_core`.
//! - [`branches`]: fork from here and the branches it makes.

pub mod branches;
pub mod origin;
pub mod revert;
pub(crate) mod revert_core;
pub mod tree;

/// What a revert or a redo leaves at a path.
pub(crate) enum Left {
    /// The file is gone.
    Gone,
    /// A link (the streams hold no text of it).
    Link,
    /// A file's bytes.
    Bytes(Vec<u8>),
}

// The old undo methods are switched off until the new undo is built (the edit system design, step 0). This switch, the
// variable and the refusal go away with step 5, together with the methods.

/// The variable with which a hub built with `test-hooks` serves the old undo methods; no other hub reads it.
#[cfg(feature = "test-hooks")]
const OLD_UNDO_VAR: &str = "DRGNX_TEST_OLD_UNDO";

const OFF: &str = "undo is switched off for this method: drgnx writes no file back from the old history. Undo an \
                   agent's changes with the new undo (its review, or the undo card of its conversation: review/undo, \
                   undo/start). Your files stay as they are";

/// Why the hub does not serve an old undo method (`history/revert/*`, `history/take`, `history/redo`): none, only in a
/// hub built with `test-hooks` (HOOKS) whose test variable is set (ASKED).
pub(crate) fn old_undo_refused(hooks: bool, asked: bool) -> Option<&'static str> {
    (!(hooks && asked)).then_some(OFF)
}

/// The refusal that this hub answers to an old undo method; none in a test hub that asked for them.
pub fn old_undo_refusal() -> Option<runstav::wire::Error> {
    #[cfg(feature = "test-hooks")]
    old_undo_refused(true, stig::var(OLD_UNDO_VAR).is_some())?;
    old_undo_refused(false, false).map(|why| einherjar::session::invalid("method", why))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hub_without_test_hooks_refuses_the_old_undo_whatever_is_set() {
        for (hooks, asked, open) in [
            (false, false, false),
            (false, true, false),
            (true, false, false),
            (true, true, true),
        ] {
            let why = old_undo_refused(hooks, asked);
            assert_eq!(why.is_none(), open, "hooks={hooks} asked={asked}: {why:?}");
        }
    }
}

//! What the user set (`pause`, `resume`, `stop`, `index now`): the store first, then the value, then tier 2's state.

use super::*;

impl Inner {
    pub(super) fn user(&self) -> UserState {
        self.user_set().state
    }

    /// `index now` holds.
    pub(super) fn now(&self) -> bool {
        self.user_set().now
    }

    pub(super) fn user_set(&self) -> UserSet {
        {
            let u = saman::lock(&self.user);
            *u
        }
    }

    /// The user's state (`index now` kept), in the store first.
    pub(super) async fn set_user(&self, state: UserState) -> Result<(), ProjectError> {
        let set = UserSet {
            state,
            now: self.now(),
        };
        self.write_user(set).await
    }

    /// `index now` on or off (the user's state kept), in the store first; nothing written when it is so already.
    pub(super) async fn set_now(&self, now: bool) -> Result<(), ProjectError> {
        let set = UserSet {
            state: self.user(),
            now,
        };
        if set == self.user_set() {
            return Ok(());
        }
        self.write_user(set).await
    }

    /// The one writer of what the user set: the store first, then the value, then tier 2's state.
    pub(super) async fn write_user(&self, set: UserSet) -> Result<(), ProjectError> {
        self.store.meta_set(META_STATE, &set.as_string()).await?;
        {
            let mut u = saman::lock(&self.user);
            *u = set;
        }
        self.restate();
        Ok(())
    }
}

/// Whether a tier 1 pass that found FILES_CHANGED changed files ends the user's stop (a stop holds until the next
/// change). HELD_AT_START: the stop was in effect when the pass began. A stop that came while the pass ran is the user's
/// latest word: the pass began before it, so what it found is not "the next change". USER_NOW is the user's state when
/// the pass ends.
pub(super) fn a_pass_ends_the_stop(
    held_at_start: bool,
    files_changed: u32,
    user_now: UserState,
) -> bool {
    held_at_start && files_changed > 0 && user_now == UserState::Stopped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pass_that_began_before_the_stop_does_not_end_it() {
        // the first build of a root runs while the user pauses, resumes and stops it (conformance
        // search/managing-an-index, step 15): its end said "files changed" and resumed the root the user had just stopped
        assert!(!a_pass_ends_the_stop(false, 1, UserState::Stopped));
        assert!(!a_pass_ends_the_stop(false, 20, UserState::Stopped));
    }

    #[test]
    fn a_pass_that_began_after_the_stop_ends_it_when_it_found_a_change() {
        assert!(a_pass_ends_the_stop(true, 1, UserState::Stopped));
        assert!(
            !a_pass_ends_the_stop(true, 0, UserState::Stopped),
            "no change"
        );
    }

    #[test]
    fn a_pass_ends_only_a_stop() {
        for state in [UserState::On, UserState::Paused] {
            assert!(!a_pass_ends_the_stop(true, 1, state), "{state:?}");
        }
    }
}

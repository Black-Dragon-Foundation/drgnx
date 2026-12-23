//! What the user set (`pause`, `resume`, `stop`, `index now`): the store first, then the value, then tier 2's state, one
//! change at a time.

use super::*;

impl Inner {
    pub(super) fn user(&self) -> UserState {
        self.user_set().state
    }

    pub(super) fn user_set(&self) -> UserSet {
        {
            let u = saman::lock(&self.user);
            *u
        }
    }

    /// The user's state (`index now` kept).
    pub(super) async fn set_user(self: &Arc<Self>, state: UserState) -> Result<(), ProjectError> {
        self.change_user(move |was| Some(UserSet { state, ..was }))
            .await
            .map(drop)
    }

    /// The user asks for `index now` (the user's state kept): one ask more, also when it is on already; nothing is written
    /// then.
    pub(super) async fn ask_now(self: &Arc<Self>) -> Result<(), ProjectError> {
        let me = self.clone();
        self.change_user(move |was| {
            me.now_asks
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            (!was.now).then_some(UserSet { now: true, ..was })
        })
        .await
        .map(drop)
    }

    /// The number of the last ask for `index now`: a look reads it before it begins, and its end names it.
    pub(super) fn now_asked(&self) -> u64 {
        self.now_asks.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// `index now` ends, because a look that began at the ask ASKED found the index complete. An ask that came after the
    /// look began keeps it on.
    pub(super) async fn now_done(self: &Arc<Self>, asked: u64) -> Result<(), ProjectError> {
        // most looks end nothing: they do not take a turn
        if !self.user_set().now {
            return Ok(());
        }
        let me = self.clone();
        self.change_user(move |was| {
            (was.now && me.now_asked() == asked).then_some(UserSet { now: false, ..was })
        })
        .await
        .map(drop)
    }

    /// The end of a tier 1 pass ([`a_pass_ends_the_stop`]): the user's state is on again when the pass ends the stop, and
    /// only when it is still a stop at the moment of the change. Whether it changed.
    pub(super) async fn end_stop(
        self: &Arc<Self>,
        held_at_start: bool,
        files_changed: u32,
    ) -> Result<bool, ProjectError> {
        // most passes end no stop: they do not take a turn
        if !a_pass_ends_the_stop(held_at_start, files_changed, self.user()) {
            return Ok(false);
        }
        self.change_user(move |was| {
            a_pass_ends_the_stop(held_at_start, files_changed, was.state).then_some(UserSet {
                state: UserState::On,
                ..was
            })
        })
        .await
    }

    /// The state is on again when it is a stop at the moment of the change (a pause stays). Whether it changed.
    pub(super) async fn lift_stop(self: &Arc<Self>) -> Result<bool, ProjectError> {
        self.change_user(|was| {
            (was.state == UserState::Stopped).then_some(UserSet {
                state: UserState::On,
                ..was
            })
        })
        .await
    }

    /// The one writer of what the user set: CHANGE gets the value of the moment and gives the new one (none: nothing to
    /// write), then the store has it, then the value, then tier 2's state. Whether something was written.
    ///
    /// The changes take turns in one ordered owner (`Inner::user_turns`), each from its read to its end: a change never
    /// computes from a value that another one is about to replace, and the store and the value end the same. A change whose
    /// caller is dropped (tier 2 aborted by a stop) still runs to its end.
    async fn change_user(
        self: &Arc<Self>,
        change: impl FnOnce(UserSet) -> Option<UserSet> + Send + 'static,
    ) -> Result<bool, ProjectError> {
        let me = self.clone();
        self.user_turns
            .run(async move {
                let Some(set) = change(me.user_set()) else {
                    return Ok(false);
                };
                me.store.meta_set(META_STATE, &set.as_string()).await?;
                {
                    let mut u = saman::lock(&me.user);
                    *u = set;
                }
                me.restate();
                Ok(true)
            })
            .await?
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

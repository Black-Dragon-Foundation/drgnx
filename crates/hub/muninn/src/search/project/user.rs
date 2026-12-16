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

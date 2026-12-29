//! The hub's side of the environment that a job starts with: the jobs service has no environment of the user's, so the
//! hub sends what a job of its own runner would get.

use crate::front::Front;
use crate::services::Feed;
use leidangr::port::{SHELL_ENV, ShellVars};
use serde_json::{Value, json};
use std::sync::Arc;

/// The feed of the environment to the jobs service: it moves with each `env/set` and each change of the providers' key
/// variables. It is sent before a queue opens, also when no editor gave an environment yet.
pub fn feed(front: &Arc<Front>) -> (&'static str, Feed) {
    let moved = front.core.shell_moved.subscribe();
    let (bumped, mut settings) = (
        front.core.shell_moved.clone(),
        front.settings.view_changes(),
    );
    let (of, weak) = (front.clone(), Arc::downgrade(front));
    let mut last = of.provider_key_envs();
    crate::clock::spawn_in(&front.tree, "runners:shell-env", async move {
        while settings.changed().await.is_ok() {
            let Some(front) = weak.upgrade() else {
                return;
            };
            let now = front.provider_key_envs();
            if now != last {
                last = now;
                bumped.send_modify(|n| *n += 1);
            }
        }
    });
    let data = Arc::new(move || vars(&of));
    (SHELL_ENV, Feed { moved, data })
}

/// The environment now. A providers' key variable is taken out here, so its value never leaves the hub; a variable that
/// is not text cannot cross and is left out.
pub(crate) fn vars(front: &Front) -> Value {
    let key_envs = front.provider_key_envs();
    let generation = *front.core.shell_moved.borrow();
    let vars = front
        .shell_env
        .vars_os()
        .into_iter()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .filter(|(name, _)| !key_envs.contains(name))
        .collect();
    json!(ShellVars {
        generation,
        vars,
        key_envs,
    })
}

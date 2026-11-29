//! The settings the hub reads itself live in `hattr`; this module re-exports them, so every `crate::settings::…` path
//! still holds.  [`agents`] (the editors the agents' settings tools ask) lives in `kall`.

pub use hattr::*;

pub use kall::editors as agents;

/// How often the hub looks at its settings files' stamps (real time: a user's edit is outside the hub's clock).
pub const WATCH_EVERY: std::time::Duration = std::time::Duration::from_secs(1);

/// The hub applies an edit of a settings file at once: every [`WATCH_EVERY`] the stamps are looked at, and a changed one
/// reads the files again ([`crate::front::Front::refresh_settings`]: a file that does not parse keeps the last good values
/// and tells the problem, as at start). The task ends with the front.
pub fn watch(front: &std::sync::Arc<crate::front::Front>) {
    let weak = std::sync::Arc::downgrade(front);
    // its notices go to the editors, so it is a tracked task like any that writes to a client
    crate::clock::spawn("settings:watch", async move {
        let mut tick = crate::clock::real_interval(WATCH_EVERY);
        loop {
            tick.tick().await;
            let Some(front) = weak.upgrade() else {
                return;
            };
            let settings = front.settings.clone();
            if crate::clock::blocking(move || settings.files_changed())
                .await
                .unwrap_or(false)
            {
                front.refresh_settings().await;
            }
        }
    });
}

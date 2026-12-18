//! The links of the hub's start ([`Registry::connect_all`]) and the end of an upgrade's drain ([`UpgradeEnds`]).

use super::*;

/// Ends runner NAME's upgrade drain when the upgrade ends, however it ends (its answer, an error, or the call dropped).
pub(super) struct UpgradeEnds<'a> {
    pub(super) q: &'a Queue,
    pub(super) name: &'a str,
}

impl Drop for UpgradeEnds<'_> {
    fn drop(&mut self) {
        self.q.upgrade_done(self.name);
    }
}

impl Registry {
    /// Every record linked, as the hub starts. A runner that can't be reached stays recorded (and `unreachable` in
    /// the list); `runners/check` links it again.
    pub async fn connect_all(self: &Arc<Self>) {
        let recs = match self.cfg.store.list().await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("runners: the registry is unreadable: {e}");
                return;
            }
        };
        let recs = self.move_reserves(recs).await;
        for rec in recs {
            // one change at a time, as every other link is: a `check` or `upgrade` that comes meanwhile waits for this
            // one (bounded by the copy's own limit, [`LONG`], and the dial's bound), never refused for the sessions it holds
            let name = rec.name.clone();
            let linked = self
                .turn(move |me| async move {
                    if let Err(e) = me.connect(&rec).await {
                        tracing::warn!("runners: {} isn't connected: {e}", rec.name);
                    }
                    Ok(())
                })
                .await;
            if let Err(e) = linked {
                tracing::warn!("runners: {name} was not connected: {e}");
            }
        }
    }
}

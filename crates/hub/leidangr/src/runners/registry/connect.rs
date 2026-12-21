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

/// Ends the planned restart of runner NAME's `serve` ([`Queue::restart_planned`]) when its `connect` ends, however it
/// ends (linked, an error, or the call dropped).
pub(super) struct RestartEnds<'a> {
    pub(super) q: &'a Queue,
    pub(super) name: &'a str,
}

impl Drop for RestartEnds<'_> {
    fn drop(&mut self) {
        self.q.restart_done(self.name);
    }
}

impl Registry {
    /// Every record linked, as the hub starts. A runner that can't be reached stays recorded (and `unreachable` in
    /// the list); `runners/check` links it again.
    pub async fn connect_all(self: &Arc<Self>) {
        // what the user set on each runner reaches the queue's copy first, as one change: a pause stays a pause
        if let Err(e) = self
            .turn(move |me| async move { me.seed_queue().await })
            .await
        {
            tracing::warn!("runners: the records' pauses and opt-ins did not reach the queue: {e}");
        }
        // this machine's record is never linked
        let recs = match self.runners().await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("runners: the registry is unreadable: {e}");
                return;
            }
        };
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

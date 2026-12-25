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
        let all = match self.cfg.store.list().await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("runners: the registry is unreadable: {e}");
                return;
            }
        };
        // each runner in its own turn, all at once (audit M2): a host that does not answer holds only its own link
        let links: Vec<_> = all
            .into_iter()
            .map(|rec| {
                let me = self.clone();
                saman::spawn("runners-connect", async move { me.connect_one(rec).await })
            })
            .collect();
        for link in links {
            if let Err(e) = link.await {
                tracing::warn!("runners: a link at the hub's start ended early: {e}");
            }
        }
    }

    /// Runner REC at the hub's start, in its turn: what the user set on it reaches the queue's copy first (a pause stays
    /// a pause), then it is linked; this machine's record is never linked. A `check` or `upgrade` of it that comes
    /// meanwhile waits for this one (bounded by the copy's own limit, [`LONG`], and the dial's bound), never refused for
    /// the sessions it holds.
    async fn connect_one(self: Arc<Self>, rec: Record) {
        let name = rec.name.clone();
        let linked = self
            .turn_as(&name, "the connection", move |me| async move {
                if let Err(e) = me.seed_queue(&rec.name).await {
                    tracing::warn!(
                        "runners: {}: the record's pause and opt-ins did not reach the queue: {e}",
                        rec.name
                    );
                }
                if rec.name == super::super::queue::LOCAL {
                    return Ok(());
                }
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

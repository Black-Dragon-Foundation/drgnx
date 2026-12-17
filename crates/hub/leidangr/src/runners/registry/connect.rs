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
    /// the list); `runners/check` links it again. The hub's bundle is copied only after the runner's attempts are done,
    /// as in `runners/upgrade` (audit A6): a runner that still holds attempts starts from the bundle it has, and its row
    /// says the copy waits (`ratatoskr runner upgrade NAME`).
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
                    let drain = UpgradeEnds {
                        q: &me.cfg.queue,
                        name: &rec.name,
                    };
                    let answer = me.cfg.queue.upgrade_drain(&rec.name).await.map_err(owner)?;
                    let copy = match answer.await {
                        Ok(Ok(())) => true,
                        Ok(Err(left)) => {
                            tracing::warn!(
                                "runners: {}: attempts still running ({}): its bundle is not copied at the start",
                                rec.name,
                                left.join(", ")
                            );
                            false
                        }
                        Err(_) => false,
                    };
                    let end = me.connect_with(&rec, copy).await;
                    drop(drain);
                    if let Err(e) = end {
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

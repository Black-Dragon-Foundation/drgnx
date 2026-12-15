//! The redial of lost runner links ([`Registry::redial_lost`]): a loop that wakes on events (a link lost, the hub's own
//! addresses changed) and at the one deadline next due, with each runner's backoff clock.

use super::{Registry, STALE_RETRY};
use std::sync::Arc;
use std::time::Duration;

/// What [`Registry::redial_lost`] keeps from one round to the next: each runner's backoff clock, and when the failed
/// bundle copies are tried again.
pub(super) struct RedialRound {
    clocks: std::collections::HashMap<String, super::super::transport::RedialClock>,
    next_retry: u64,
}

impl RedialRound {
    /// A round started at NOW: the first retry of a failed copy is one [`STALE_RETRY`] later.
    pub(super) fn new(now: u64) -> Self {
        Self {
            clocks: Default::default(),
            next_retry: now + STALE_RETRY.as_secs(),
        }
    }

    /// The second the loop sleeps to: the earliest deadline of a lost runner's backoff, or the retry of a failed copy.
    fn next_due(&self) -> u64 {
        self.clocks
            .values()
            .filter_map(super::super::transport::RedialClock::due_at)
            .chain(Some(self.next_retry))
            .min()
            .unwrap_or(self.next_retry)
    }

    /// The hub's own addresses changed at NOW: every lost runner is dialled at once, with its backoff started over.
    fn restart(&mut self, now: u64) {
        for c in self.clocks.values_mut() {
            c.restart(now);
        }
    }
}

impl Registry {
    /// Every runner whose link is lost dialled again on the backoff of [`super::super::transport::Redial`], for as long
    /// as the hub runs; a login or a host key it needs stays the user's to do (those runners are not `unreachable`).
    ///
    /// Events, not a tick (the user, 2026-12-13): a round runs when a link is lost (`Queue::link_lost`), when the hub's
    /// own addresses change (ADDRESSES: a laptop that moved dials every lost runner at once, with its backoff started
    /// over), and at the one deadline that is next due. That deadline is the only timer: the backoff of a peer that may
    /// have vanished with no notice, which no event can end. An idle hub with every runner in reach wakes for the retry
    /// of a failed bundle copy only.
    pub async fn redial_lost(
        self: Arc<Self>,
        mut addresses: Option<tokio::sync::watch::Receiver<u64>>,
    ) {
        let mut round = RedialRound::new(crate::clock::wall_secs() as u64);
        loop {
            self.redial_round(&mut round, crate::clock::wall_secs() as u64)
                .await;
            let wait = Duration::from_secs(
                round
                    .next_due()
                    .saturating_sub(crate::clock::wall_secs() as u64),
            );
            let address_change = async {
                match addresses.as_mut() {
                    Some(a) => a.changed().await.is_ok(),
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                () = self.cfg.queue.wait_link_lost() => {}
                changed = address_change => {
                    if changed {
                        round.restart(crate::clock::wall_secs() as u64);
                    } else {
                        // the source ended: no more address events, the other two wake the loop
                        addresses = None;
                    }
                }
                // a one-shot deadline, never a repeating tick: no event can exist for a peer that vanished with no
                // notice (a machine that was switched off, a cable pulled), so its backoff is the only timer here
                () = crate::clock::sleep(wait) => {}
            }
        }
    }

    /// One round of [`Self::redial_lost`] at NOW: a failed bundle copy tried again when its time is due, then every lost
    /// runner whose backoff is up dialled again.
    pub(super) async fn redial_round(self: &Arc<Self>, round: &mut RedialRound, now: u64) {
        // a failed bundle copy is tried again on its own, every STALE_RETRY (placement spec §11 M8)
        if now >= round.next_retry {
            round.next_retry = now + STALE_RETRY.as_secs();
            self.retry_stale().await;
        }
        let Ok(recs) = self.cfg.store.list().await else {
            return;
        };
        round
            .clocks
            .retain(|n, _| recs.iter().any(|r| &r.name == n));
        for rec in recs {
            let out = self
                .cfg
                .queue
                .needs_redial(&rec.name)
                .await
                .unwrap_or(false);
            if !round
                .clocks
                .entry(rec.name.clone())
                .or_default()
                .tick(out, now)
            {
                continue;
            }
            let name = rec.name.clone();
            let dialled = self
                .turn(move |me| async move {
                    match me.connect(&rec).await {
                        Ok(_) => tracing::info!("runners: {} is dialled again", rec.name),
                        Err(e) => {
                            tracing::info!("runners: {} is still out of reach: {e}", rec.name)
                        }
                    }
                    Ok(())
                })
                .await;
            if let Err(e) = dialled {
                tracing::info!("runners: {name} was not dialled again: {e}");
            }
            // the dial changed what the runner is: its next deadline counts from now (a dial may take a minute), and a
            // runner that came back has none
            let still = self.cfg.queue.needs_redial(&name).await.unwrap_or(false);
            if let Some(c) = round.clocks.get_mut(&name) {
                c.tick(still, crate::clock::wall_secs() as u64);
            }
        }
    }
}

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

/// What woke the redial loop.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Wake {
    /// A runner's link was lost or said `bye`.
    Lost,
    /// The hub's own addresses changed (true), or their source ended (false: ADDRESSES is then none, and the other two
    /// wake the loop).
    Address(bool),
    /// The deadline next due came.
    Due,
}

/// Waits for the first of: a link lost on QUEUE, a change of the hub's addresses on ADDRESSES, and WAIT.
pub(super) async fn wake_on(
    queue: &super::Queue,
    addresses: &mut Option<tokio::sync::watch::Receiver<u64>>,
    wait: Duration,
) -> Wake {
    let address_change = async {
        match addresses.as_mut() {
            Some(a) => a.changed().await.is_ok(),
            None => std::future::pending().await,
        }
    };
    let woke = tokio::select! {
        () = queue.wait_link_lost() => Wake::Lost,
        changed = address_change => Wake::Address(changed),
        // a one-shot deadline, never a repeating tick: no event can exist for a peer that vanished with no notice (a
        // machine that was switched off, a cable pulled), so its backoff is the only timer here
        () = crate::clock::sleep(wait) => Wake::Due,
    };
    if woke == Wake::Address(false) {
        *addresses = None;
    }
    woke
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
    pub async fn redial_lost(self: Arc<Self>, addresses: tokio::sync::watch::Receiver<u64>) {
        let mut addresses = Some(addresses);
        let mut round = RedialRound::new(crate::clock::wall_secs() as u64);
        loop {
            self.redial_round(&mut round, crate::clock::wall_secs() as u64)
                .await;
            let wait = Duration::from_secs(
                round
                    .next_due()
                    .saturating_sub(crate::clock::wall_secs() as u64),
            );
            match wake_on(&self.cfg.queue, &mut addresses, wait).await {
                Wake::Address(true) => round.restart(crate::clock::wall_secs() as u64),
                Wake::Lost | Wake::Due | Wake::Address(false) => {}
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
        let Ok(recs) = self.runners().await else {
            return;
        };
        round
            .clocks
            .retain(|n, _| recs.iter().any(|r| &r.name == n));
        let mut due = vec![];
        for rec in recs {
            let out = self
                .cfg
                .queue
                .needs_redial(&rec.name)
                .await
                .unwrap_or(false);
            if round
                .clocks
                .entry(rec.name.clone())
                .or_default()
                .tick(out, now)
            {
                due.push(rec);
            }
        }
        // each dial in its runner's own turn, all at once (audit M2): a host that does not answer holds neither the
        // other dials nor a change of another runner
        let dials: Vec<_> = due
            .into_iter()
            .map(|rec| {
                let me = self.clone();
                let name = rec.name.clone();
                (
                    name,
                    saman::spawn("runners-redial", async move { me.redial_one(rec).await }),
                )
            })
            .collect();
        for (name, dial) in dials {
            if let Err(e) = dial.await {
                tracing::info!("runners: {name}: the dial ended early: {e}");
            }
            // the dial changed what the runner is: its next deadline counts from now (a dial may take a minute), and a
            // runner that came back has none
            let still = self.cfg.queue.needs_redial(&name).await.unwrap_or(false);
            if let Some(c) = round.clocks.get_mut(&name) {
                c.tick(still, crate::clock::wall_secs() as u64);
            }
        }
    }

    /// Runner REC dialled again, in its turn.
    async fn redial_one(self: Arc<Self>, rec: super::Record) {
        let name = rec.name.clone();
        let dialled = self
            .turn(&name, move |me| async move {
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
    }
}

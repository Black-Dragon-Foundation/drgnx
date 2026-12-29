//! The job keys of the jobs service: leased from the hub, each for one job ([`leidangr::runners::leases`]). The hub tells
//! the names; a value comes with the generation of the names that it was given at, and counts only at those.

use super::compose::Inner;
use crate::link::Link;
use leidangr::exec::Events;
use leidangr::port::{KeyNames, Lease, LeaseAsk, Leased, SecretLease, hub};
use leidangr::runners::leases::Leases;
use secrecy::SecretString;
use serde_json::{Value, json};
use std::sync::Arc;

impl Inner {
    /// LINK is the way to the hub: nothing of another link is good on it.
    pub(super) fn link_keys(self: &Arc<Self>, link: &Arc<Link>) {
        self.keys.leases(Leases::unlinked);
        let me = Arc::downgrade(self);
        let to = link.clone();
        self.keys.set_lease(move |want| {
            if let Some(me) = me.upgrade() {
                let (inner, link) = (me.clone(), to.clone());
                crate::clock::spawn_in(&me.tree, "runners:key-lease", async move {
                    inner.lease(&link, want).await;
                });
            }
        });
        let me = Arc::downgrade(self);
        self.keys.set_tell(move |event, data| {
            if let Some(me) = me.upgrade() {
                me.broadcast(event, data);
            }
        });
        let to = link.clone();
        self.keys.set_sink(move |row| {
            // the line is queued now, in the order of the uses; its answer is not waited for
            if to.call(hub::KEY_AUDIT_WRITE, json!(row), None).is_err() {
                tracing::warn!(job = %row.job, "a key's use is not recorded: the hub does not answer");
            }
        });
    }

    /// The names of the hub's keys are DATA from now on: what was leased before is dropped, and asked for again where it
    /// is still needed.
    pub(super) fn key_names(self: &Arc<Self>, data: &Value) -> villa::Result<()> {
        let names: KeyNames = serde::Deserialize::deserialize(data)
            .map_err(|e| villa::Error::invalid(format!("the names of the job keys: {e}")))?;
        self.keys.leases(|l| l.told(names));
        let me = self.clone();
        crate::clock::spawn_in(&self.tree, "runners:keys-came", async move {
            me.keys_came().await;
        });
        Ok(())
    }

    /// The queue's jobs that wait for a key look again.
    async fn keys_came(&self) {
        let now = crate::clock::wall_secs() as u64;
        if let Some(queue) = self.runner.queue()
            && let Err(e) = queue.keys_came(now).await
        {
            tracing::warn!("the jobs that wait for a key: {e}");
        }
    }

    /// Asks the hub on LINK for WANT. With the link gone nothing is answered: its end drops the leases.
    async fn lease(&self, link: &Arc<Link>, want: SecretLease) {
        let ask = LeaseAsk {
            project: self.project_of(&want.job).await,
            lease: want.clone(),
        };
        let Ok(asked) = link.call(hub::SECRET_LEASE, json!(ask), None) else {
            return;
        };
        let taken = match asked.await {
            Err(_) => return,
            Ok(Err(e)) => {
                let why = format!("the hub gave no answer: {}", e.message);
                self.keys.leases(|l| l.failed(&want, why))
            }
            Ok(Ok(answer)) => self.leased(&want, answer.result).await,
        };
        if taken {
            self.keys_came().await;
        }
    }

    /// The project of JOB as its record has it; none when its tree is in none, so it gets the global names alone.
    async fn project_of(&self, job: &str) -> Option<String> {
        let record = self.runner.queue()?.job(job).await;
        let record = record
            .inspect_err(|e| tracing::warn!("the project of job {job}: {e}"))
            .ok()??;
        Some(record.spec.project.0).filter(|p| !p.is_empty())
    }

    /// The hub's ANSWER to WANT, once the names that it speaks of are here. True when it changed what WANT has.
    async fn leased(&self, want: &SecretLease, answer: Value) -> bool {
        // no text of the parse: it can hold the value
        let Ok(Leased { generation, answer }) = serde_json::from_value(answer) else {
            let why = "the hub's answer does not read".to_string();
            return self.keys.leases(|l| l.failed(want, why));
        };
        let answer = match answer {
            Lease::Value(value) => Ok(SecretString::from(value)),
            Lease::Refused(why) => Err(why),
        };
        let told = self.keys.told_by(generation, super::GENERATION_WITHIN);
        if let Err(stund::Elapsed) = told.await {
            let why = "the names of the hub's answer have not arrived".to_string();
            return self.keys.leases(|l| l.failed(want, why));
        }
        self.keys.leases(|l| l.settle(want, generation, answer))
    }
}

#[cfg(all(test, feature = "test-hooks"))]
mod tests;

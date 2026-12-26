//! The user's pause of a runner (`runner pause NAME`, `runner resume NAME`) and this machine's own record (`local`): its
//! pause, its switches (`runner switch`) and its opt-in features (`runner feature local …`). The record is the one store
//! of what the user set on a runner; the queue holds a copy (its paused runners, this machine's [`LocalRunner`] atomics and
//! opt-ins), and the registry writes that copy in the same turn that writes the record. A hub's start gives the copy
//! from the records: [`seed_local`] before the queue opens, [`Registry::seed_queue`] for the rest.

use super::{Record, RegError, Registry, failed, owner, set_feature, wire};
use crate::runners::local::LocalRunner;
use crate::runners::queue::LOCAL;
use runstav::methods::runners::{Role, SwitchParams, Switches, Trust};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::sync::Arc;

/// Who paused a runner, and when (unix seconds).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Paused {
    pub by: String,
    pub at: u64,
}

/// The switches that only this machine has, as the user set them (`runner switch`). Its battery pause is
/// [`Record::battery_pause`], as every runner's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalSwitches {
    /// An older hub's battery switch, for that hub alone after `update --back` (this build reads
    /// [`Record::battery_pause`]): as that hub left it, until the user sets the pause here.
    #[serde(default)]
    pub battery_ok: bool,
    /// The end of the laptop-only mode, unix seconds.
    #[serde(default)]
    pub heavy_until: Option<u64>,
}

/// LOCAL given this machine's record REC (none: the defaults), before its queue opens: a paused machine starts no job
/// in the time before the registry's start reads the records.
pub fn seed_local(rec: Option<&Record>, local: &LocalRunner) {
    local.set_jobs_on(!rec.is_some_and(|r| r.paused.is_some()));
    local.set_battery_ok(!rec.is_some_and(|r| r.battery_pause));
    local.set_heavy_until(rec.and_then(|r| r.local.heavy_until));
}

/// This machine's record in STORE (none: the user set nothing on it yet): what [`seed_local`] reads at a hub's start.
pub async fn local_record_in(store: &dyn super::Store) -> villa::Result<Option<Record>> {
    let all = store.list().await.map_err(|e| {
        villa::Error::new(villa::Kind::Io, "the runners' records can't be read").with_detail(e)
    })?;
    Ok(all.into_iter().find(|r| r.name == LOCAL))
}

/// This machine's record before the user set anything on it: the record every runner has, never dialled.
fn local_default() -> Record {
    Record {
        name: LOCAL.into(),
        host: LOCAL.into(),
        trust: Trust::Mine,
        role: Role::Shared,
        accept: wire::Accept::All,
        root: String::new(),
        prefix: String::new(),
        bundle: String::new(),
        arch: std::env::consts::ARCH.into(),
        os: std::env::consts::OS.into(),
        linger: false,
        speed: None,
        image: None,
        allow_own_account: false,
        allow_admin: false,
        io_pct: None,
        island: None,
        enabled: BTreeSet::new(),
        host_keys: vec![],
        paused: None,
        battery_pause: false,
        local: LocalSwitches::default(),
    }
}

impl Registry {
    /// The records of the runners the hub links: every one but this machine's.
    pub(super) async fn runners(&self) -> Result<Vec<Record>, RegError> {
        Ok(self
            .cfg
            .store
            .list()
            .await
            .map_err(failed)?
            .into_iter()
            .filter(|r| r.name != LOCAL)
            .collect())
    }

    /// This machine's record as kept, or its defaults.
    pub(super) async fn local_stored(&self) -> Result<Record, RegError> {
        Ok(local_record_in(self.cfg.store.as_ref())
            .await
            .map_err(|e| failed(e.to_string()))?
            .unwrap_or_else(local_default))
    }

    /// NAME paused by BY: kept in its record (a second pause keeps the first one's who and when), then the queue holds it
    /// off. Its running jobs end as they would.
    pub async fn pause(self: &Arc<Self>, name: &str, by: &str) -> Result<wire::Runner, RegError> {
        let (name, by) = (name.to_string(), by.to_string());
        let at = crate::clock::wall_secs() as u64;
        self.turn_bounded(&name.clone(), move |me| async move {
            me.paused_to(&name, Some(Paused { by, at })).await
        })
        .await
    }

    /// NAME takes jobs again, and its health check is due at once. One that did not start since another runner had its
    /// account is started again.
    pub async fn resume(self: &Arc<Self>, name: &str) -> Result<wire::Runner, RegError> {
        let name = name.to_string();
        self.turn_bounded(&name.clone(), move |me| async move {
            me.paused_to(&name, None).await
        })
        .await
    }

    async fn paused_to(
        &self,
        name: &str,
        paused: Option<Paused>,
    ) -> Result<wire::Runner, RegError> {
        let mut rec = if name == LOCAL {
            self.local_stored().await?
        } else {
            self.record(name).await?
        };
        let before = rec.clone();
        if paused.is_none() || rec.paused.is_none() {
            rec.paused = paused;
        }
        self.cfg.store.put(&rec).await.map_err(failed)?;
        let resumed = rec.paused.is_none();
        let told = self.cfg.queue.set_paused(name, !resumed).await;
        self.kept_or_undone(&before, told).await?;
        // the user asks for a runner whose account another one had: it is dialled now (this machine's own is started by
        // `runners::here`, which the queue tells)
        if resumed && name != LOCAL && self.account_taken(name).await? {
            self.connect(&rec).await?;
        }
        self.view(&rec).await
    }

    /// The record and the queue's copy of it stay one (audit D5): when the queue did not take the change (TOLD failed),
    /// the record BEFORE it is put back and the queue's error is returned.
    async fn kept_or_undone(
        &self,
        before: &Record,
        told: villa::Result<()>,
    ) -> Result<(), RegError> {
        let Err(e) = told else {
            return Ok(());
        };
        if let Err(undo) = self.cfg.store.put(before).await {
            tracing::warn!(
                "runners: {}: the record is not put back after the queue refused its change: {undo}",
                before.name
            );
        }
        Err(owner(e))
    }

    /// This machine's switches: the ones P gives are kept in its record (BY at NOW: `jobs` off is its pause), the queue
    /// given them, then all of them are returned as they stand.
    pub async fn switch(
        self: &Arc<Self>,
        p: SwitchParams,
        by: &str,
        now: u64,
    ) -> Result<Switches, RegError> {
        let by = by.to_string();
        self.turn(LOCAL, move |me| async move {
            let sets = p.battery_ok.is_some() || p.heavy_for_min.is_some() || p.jobs.is_some();
            if sets {
                let mut rec = me.local_stored().await?;
                if let Some(b) = p.battery_ok {
                    rec.battery_pause = !b;
                    rec.local.battery_ok = b;
                }
                if let Some(m) = p.heavy_for_min {
                    rec.local.heavy_until = (m > 0).then(|| now + u64::from(m) * 60);
                }
                match p.jobs {
                    Some(true) => rec.paused = None,
                    Some(false) if rec.paused.is_none() => {
                        rec.paused = Some(Paused { by, at: now });
                    }
                    _ => {}
                }
                me.cfg.store.put(&rec).await.map_err(failed)?;
            }
            me.cfg.queue.switches(p, now).await.map_err(owner)
        })
        .await
    }

    /// FEATURE allowed (or not) on this machine for a project's jobs: kept in its record, then the queue given the set.
    pub(super) async fn local_feature(
        self: &Arc<Self>,
        p: wire::FeatureParams,
    ) -> Result<wire::Runner, RegError> {
        self.turn(LOCAL, move |me| async move {
            let mut rec = me.local_stored().await?;
            let before = rec.clone();
            set_feature(
                &mut rec.enabled,
                Trust::Mine,
                p.project.as_str(),
                p.feature.as_str(),
                p.on,
            )?;
            me.offered(LOCAL, p.feature.as_str(), p.on).await?;
            me.cfg.store.put(&rec).await.map_err(failed)?;
            let told = me.cfg.queue.set_local_features(rec.enabled.clone()).await;
            me.kept_or_undone(&before, told).await?;
            me.view(&rec).await
        })
        .await
    }

    /// Refuses FEATURE turned ON where runner NAME can never offer it: `nested-containers` with a runner folder that mounts
    /// no overlay, as its last probe said. The other reasons of a machine may be gone before its next probe, so they
    /// are told by the job that waits. A runner not probed yet is not refused.
    pub(super) async fn offered(
        &self,
        name: &str,
        feature: &str,
        on: bool,
    ) -> Result<(), RegError> {
        let facts = self.cfg.queue.runner_facts(name).await.map_err(owner)?;
        let no = format!("{feature}-no:overlay");
        if on && facts.is_some_and(|f| f.features.contains(&no)) {
            return Err(super::refused(format!(
                "{name} cannot run a job with {feature}: the file system of its runner folder mounts no overlay, and what such a job gets read-only needs one; the folder must be on a file system that overlay mounts (btrfs, xfs, ext4)"
            )));
        }
        Ok(())
    }

    /// What the user set on runner NAME, from its record to the queue's copy, as the hub starts (in NAME's turn, so a
    /// `pause` or `resume` that comes meanwhile is never undone by an older read): its pauses, and for this machine its
    /// opt-ins (its switches were given before the queue opened, [`seed_local`]).
    pub(super) async fn seed_queue(&self, name: &str) -> Result<(), RegError> {
        let all = self.cfg.store.list().await.map_err(failed)?;
        let Some(rec) = all.iter().find(|r| r.name == name) else {
            return Ok(());
        };
        if rec.paused.is_some() {
            self.cfg
                .queue
                .set_paused(&rec.name, true)
                .await
                .map_err(owner)?;
        }
        if rec.battery_pause {
            self.cfg
                .queue
                .set_battery_pause(&rec.name, true)
                .await
                .map_err(owner)?;
        }
        if rec.name == LOCAL {
            self.cfg
                .queue
                .set_local_features(rec.enabled.clone())
                .await
                .map_err(owner)?;
        }
        Ok(())
    }
}

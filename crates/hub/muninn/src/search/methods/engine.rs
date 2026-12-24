//! The hub's side of the local engine: the access a caller gets from the engine owner's snapshots, the one-time notice
//! for GPUs beyond the chosen one, and the task that gives open projects their sources again when the engine moves. A
//! child of [`super`] so it reads the hub's state as the other methods do.

use super::Hub;
use crate::host::Host;
use crate::search::engine_owner::{Access, EngineView, Purpose};
use crate::search::engine_pool::EnginePool;
use crate::search::reads::{self, logged};
use runstav::methods::gateway::ProviderKind;
use std::path::PathBuf;
use std::sync::Arc;

#[cfg(test)]
pub(super) mod tests;

impl Hub {
    /// The roots of the open projects now (a project whose turn runs is not in it: it is being opened or closed).
    fn open_roots(&self) -> Vec<PathBuf> {
        self.projects
            .all()
            .iter()
            .filter_map(|slot| slot.peek(|o| o.project.root().to_path_buf()))
            .collect()
    }

    /// Starts, once, the task that follows the engine owner's snapshots (when both the host and the search are there):
    /// the engine came, went or changed devices, so each open project gets its sources again, with no new open and tier
    /// 2 kept. A project's reason for waiting follows the same snapshots by itself ([`Project::set_engine_view`]); this
    /// is the one place that builds sources, which needs the host and the settings.
    pub(super) fn follow_engine(&self) {
        let (Some(weak), Some(search)) = (self.host.get().cloned(), self.search.get()) else {
            return;
        };
        if self.following.set(()).is_err() {
            return;
        }
        let hub = self.this.clone();
        let mut view = search.engine_owner().view();
        self.shots.spawn("search:engine-follow", async move {
            let sig = |v: &mut EngineView| v.borrow_and_update().access(Purpose::Bulk).sig();
            let mut last = sig(&mut view);
            // each snapshot is an event; only a change of what the sources depend on does work
            while view.changed().await.is_ok() {
                let now = sig(&mut view);
                if now == last {
                    continue;
                }
                last = now;
                let (Some(host), Some(hub)) = (weak.upgrade(), hub.upgrade()) else {
                    break;
                };
                // the hub's stop: nothing is opened for an engine that ended with it
                if last == "stopped" {
                    break;
                }
                host.chain_moved(false).await;
                for root in hub.open_roots() {
                    annall::done(
                        hub.project(&*host, &root).await,
                        "search: a project follows the engine",
                    );
                }
            }
        });
    }

    /// The local engine and the provider id its step goes by, when the `embed` role names a provider of kind `llama`
    /// and the engine may run: its download was consented and its files are in the cache. None otherwise, so a chain
    /// that names it falls through.
    pub async fn engine(&self, host: &dyn Host) -> Option<(String, Arc<EnginePool>)> {
        let (id, access) = self.engine_access(host, Purpose::Question).await?;
        access.pool().cloned().map(|pool| (id, pool))
    }

    /// The local engine for bulk work (the index's embeds, the entity embedder): none while the host is on battery in
    /// `search.battery-gpu = pause`, where only a question uses the engine.
    pub async fn engine_bulk(&self, host: &dyn Host) -> Option<(String, Arc<EnginePool>)> {
        let (id, access) = self.engine_access(host, Purpose::Bulk).await?;
        access.pool().cloned().map(|pool| (id, pool))
    }

    /// The local engine's access for PURPOSE, with the provider id its step goes by: one value of the engine owner's
    /// snapshot, so each caller holds its own reason (a query's notice, a project's pause) and no shared field says it.
    /// None when the `embed` chain does not name the engine or the hub has no search.
    pub async fn engine_access(
        &self,
        host: &dyn Host,
        purpose: Purpose,
    ) -> Option<(String, Access<Arc<EnginePool>>)> {
        let id = {
            let from = host.reads();
            let roles = logged(reads::ROLES.get(&*from))?;
            let user = logged(reads::PROVIDERS.get(&*from))?;
            let defaults = hattr::defaults();
            let steps = hattr::providers::role_chain(&roles, &defaults.roles, "embed");
            let providers = hattr::providers::effective(&defaults.presets, &user);
            steps.into_iter().find_map(|s| {
                providers
                    .iter()
                    .any(|p| p.id == s.provider && p.kind == Some(ProviderKind::Llama))
                    .then_some(s.provider)
            })?
        };
        let dirs = self.dirs().ok()?;
        let gguf = hrafn_embed::default_gguf();
        let consented = crate::search::stored_engine_consent(&dirs.kept)
            .await
            .is_some_and(|c| c.model == gguf.id);
        let settings = crate::search::engine_setup::EngineSettings::read(&*host.reads());
        let settings = logged(settings)?;
        let on_battery = crate::clock::blocking(|b| {
            crate::search::power::on_battery(b, &crate::search::power::root())
        })
        .await
        .unwrap_or(false);
        let access = self
            .search
            .get()?
            .access(consented, &settings, on_battery, purpose)
            .await;
        match access.reason() {
            None => self.offer_extra_gpus(host),
            Some(why) => tracing::debug!("search: no local engine: {}", why.text()),
        }
        Some((id, access))
    }

    /// The one-time notice for GPUs beyond the chosen one: sent once per set, never when it was answered.
    fn offer_extra_gpus(&self, host: &dyn Host) {
        let Some(search) = self.search.get() else {
            return;
        };
        // not read: no notice now, for it may be answered
        let Some(answered) = logged(reads::GPUS_NOTICED.get(&*host.reads())) else {
            return;
        };
        if let Some(n) = search
            .offer()
            .notice(&search.extra_gpus(), answered.as_deref())
        {
            host.broadcast("notice", n);
        }
    }
}

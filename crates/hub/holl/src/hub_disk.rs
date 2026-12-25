//! The hub's own disk, at its start (runner disk spec §5.4 and §12): the policy of every machine as the settings give it,
//! and the hub's producers of items (the model files and the recorded debug runs; the shadow repositories and the vector
//! caches as reports only; the job folders, the records and the
//! recordings, and the streams join where they open). The runner plans, the hub keeps the policy and the view
//! (`leidangr::runners::disk`).

use std::sync::Arc;

use forseti::disk::DiskSource;
use forseti::disk::policy::OwnerCaps;
use hattr::host::Base as _;
use leidangr::runners::disk_policy::policy_for;

use crate::front::Front;
use crate::models_disk::ModelsSource;
use crate::reported_disk::{ShadowReposSource, VectorCachesSource};

/// The settings are the policy's one source: each pass and each runner report reads the stack as it is now.
pub fn start(front: &Arc<Front>) {
    let Ok(queue) = crate::exec::queue(&**front) else {
        return;
    };
    let settings = front.settings().clone();
    queue.set_disk_policy(Arc::new(move |machine, total, profile| {
        let snap = settings.stack().snapshot();
        let projects: Vec<String> = snap.project_ids().into_iter().collect();
        policy_for(
            &snap,
            machine,
            total,
            profile,
            OwnerCaps::default(),
            &projects,
        )
        .0
    }));
    for source in sources(front) {
        saman::lock(&front.disk_sources).push(source.clone());
        queue.add_disk_source(source);
    }
}

/// The hub's own producers of items: the model files, the recorded debug runs, and the shadow repositories and the
/// vector caches (reports only).
fn sources(front: &Arc<Front>) -> Vec<Arc<dyn DiskSource>> {
    let state = runstav::paths::state_dir(&front.shell_env.paths_env());
    vec![
        Arc::new(ModelsSource::new(muninn::search::models_root(
            &front.shell_env.paths_env(),
        ))),
        Arc::new(crate::runs_disk::RunsSource::new(front)),
        Arc::new(ShadowReposSource::new(
            state.join("hub").join("checkpoints"),
        )),
        Arc::new(VectorCachesSource::new(hrafn::VectorCache::dir_of(&state))),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] the hub's start gives the disk register its four producers; the shadow repositories and the vector caches are
    // among them (they report, and are never planned)
    #[test]
    fn the_hub_registers_the_shadow_repositories_and_the_vector_caches() {
        saman::block_on_current(async move {
            let d = tempfile::tempdir().unwrap();
            let dir = d.path().to_owned();
            let front = Arc::new(
                crate::clock::blocking(move |b| {
                    Front::new(
                        runstav::proof::Cap::generate().unwrap(),
                        dir.join("hub-x.sock"),
                        crate::store::WorkDb::spawn(dir.join("work.db")).unwrap(),
                        norn::store::CoordDb::spawn(b, dir.join("work.db")),
                    )
                })
                .await
                .unwrap(),
            );
            let names: Vec<&str> = sources(&front).iter().map(|s| s.name()).collect();
            assert_eq!(
                names,
                ["models", "debug-runs", "shadow-repos", "vector-caches"]
            );
            front.end_now().await;
        })
    }
}

//! The hub's own disk, at its start (runner disk spec §5.4 and §12): the hub's producers of items (the model files and the recorded debug runs; the shadow repositories and the vector
//! caches as reports only; the job folders, the records and the
//! recordings, and the streams join where they open). The jobs service plans over them and keeps the policy and the view
//! (`leidangr::runners::disk`); the hub alone removes its files (`runners_port::disk`).

use std::sync::Arc;

use forseti::disk::DiskSource;

use crate::front::Front;
use crate::models_disk::ModelsSource;
use crate::reported_disk::{ShadowReposSource, VectorCachesSource};

/// The hub's producers join its disk sources; the jobs service plans over them and holds the policy.
pub fn start(front: &Arc<Front>) {
    saman::lock(&front.disk_sources).extend(sources(front));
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

//! The hub's own disk, at its start (runner disk spec §5.4 and §12): the policy of every machine as the settings give it,
//! and the hub's producers of items (the model files and the recorded debug runs; the shadow repositories and the vector
//! caches as reports only; the job folders, the records and the
//! recordings, and the streams join where they open). The runner plans, the hub keeps the policy and the view
//! (`leidangr::runners::disk`).

use std::sync::Arc;

use forseti::disk::policy::OwnerCaps;
use leidangr::runners::disk_policy::policy_for;
use stjorn::host::Host;

use crate::front::Front;
use crate::reported_disk::{ShadowReposSource, VectorCachesSource};
use crate::search::models_disk::ModelsSource;

/// The settings are the policy's one source: each pass and each runner report reads the stack as it is now.
pub fn start(front: &Arc<Front>) {
    let Ok(queue) = front.exec_queue() else {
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
    queue.add_disk_source(Arc::new(ModelsSource::new(muninn::search::models_root(
        &front.shell_env.paths_env(),
    ))));
    queue.add_disk_source(Arc::new(crate::debug::runs_disk::RunsSource::new(front)));
    let state = runstav::paths::state_dir(&front.shell_env.paths_env());
    queue.add_disk_source(Arc::new(ShadowReposSource::new(
        state.join("hub").join("checkpoints"),
    )));
    queue.add_disk_source(Arc::new(VectorCachesSource::new(state.join("vectors"))));
}

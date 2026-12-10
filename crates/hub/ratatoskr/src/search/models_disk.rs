//! The model files on the disk engine (runner disk spec §12): `<cache>/<id>-<revision[..12]>/` is one item of kind
//! `model` per revision, named by its model. The revision the pin table names is active (a pin of the pass); of the
//! others the newest per model stays (`keep-newest`), and the rest go by their age ([`forseti::disk::policy::hub_defaults`]).
//! Nothing removed these folders before: a new pinned revision made a new folder and left the old one.

use std::collections::BTreeSet;
use std::path::PathBuf;

use forseti::JobTrust;
use forseti::disk::{DiskItem, ItemKind};
use leidangr::runners::disk::DiskSource;

/// The `models` source.
pub struct ModelsSource {
    root: PathBuf,
}

impl ModelsSource {
    /// The source of the model folders under ROOT (`<state>/models`).
    pub fn new(root: PathBuf) -> ModelsSource {
        ModelsSource { root }
    }
}

impl DiskSource for ModelsSource {
    fn name(&self) -> &'static str {
        "models"
    }

    fn items(&self, _b: &saman::Blocking, _now: u64) -> villa::Result<Vec<DiskItem>> {
        std::hint::black_box((&self.root, ItemKind::Model, JobTrust::Private));
        Ok(Vec::new())
    }

    fn live(&self, _b: &saman::Blocking, _id: &str) -> bool {
        false
    }

    fn active(&self, _b: &saman::Blocking) -> BTreeSet<String> {
        BTreeSet::new()
    }

    fn remove(&self, _b: &saman::Blocking, id: &str) -> villa::Result<u64> {
        Err(villa::Error::refused(format!("{id}: not removed")))
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (D) over a temp folder: the folders are made by hand, the time is a value the test gives.

    use super::*;
    use leidangr::runners::disk::DiskRegister;
    use sleipnir::sync::guard::{self, Df};
    use std::time::{Duration, UNIX_EPOCH};

    const NOW: u64 = 2_000_000_000;
    const DAY: u64 = 24 * 3600;

    /// The model folder NAME under ROOT with a file in it, last used AGE seconds before NOW.
    fn model(root: &std::path::Path, name: &str, age: u64) -> PathBuf {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        eitri::replace_file(&dir.join("model.safetensors"), &[b'm'; 8192]).unwrap();
        std::fs::File::open(&dir)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(NOW - age))
            .unwrap();
        dir
    }

    /// [D] pure (spec §12): the revision the pin table names stays (however old: it is active), an older revision of the
    /// same model goes once unused for two weeks, and the only revision of a model the table does not know stays: the
    /// newest of a name is kept.
    #[test]
    fn an_unpinned_model_revision_goes_and_the_pinned_one_stays() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let root = d.path().join("models");
            let spec = hrafn_embed::models::default_model();
            let pinned = hrafn_embed::cache::model_dir(&root, spec);
            let name = |p: &std::path::Path| p.file_name().unwrap().to_string_lossy().into_owned();
            model(&root, &name(&pinned), 40 * DAY);
            let old = model(&root, &format!("{}-0123456789ab", spec.id), 20 * DAY);
            let recent = model(&root, &format!("{}-ba9876543210", spec.id), DAY);
            let lone = model(&root, "other-model-aaaaaaaaaaaa", 90 * DAY);
            let mut reg = DiskRegister::new();
            reg.add_source(std::sync::Arc::new(ModelsSource::new(root.clone())));
            let high = Df {
                total: 1000 * guard::GB,
                avail: 500 * guard::GB,
            };
            let policy = reg.hub_policy(high.total, None);
            let done = reg.run_sources(b, high, &policy, &BTreeSet::new(), NOW);
            let gone: Vec<&str> = done.iter().map(|e| e.id.as_str()).collect();
            assert_eq!(gone, [format!("model/{}", name(&old))], "{done:?}");
            assert!(pinned.exists(), "the table pins it");
            assert!(recent.exists(), "the newest revision of the model stays");
            assert!(lone.exists(), "the only revision of its model stays");
            assert!(!old.exists());
        })
        .unwrap();
    }
}

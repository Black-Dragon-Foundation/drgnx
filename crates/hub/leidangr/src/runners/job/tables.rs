//! The runner side's small state, in the job store's own tables (runners rebuild, item 9): a runner's health, a project's
//! allow-lists and this machine's opt-in features were `kv` rows written through the queue's second connection. Each is
//! now a row of the store's own, written by the store's connection, so the store has one writer and `kv` holds none of
//! the runners' state.

use super::store::Store;

impl Store {
    /// PROJECT's CLASS allow-list is VALUES now (empty: the list is gone with its row).
    pub fn put_allow(
        &mut self,
        project: &str,
        class: &str,
        values: &[String],
    ) -> villa::Result<()> {
        let _stub = (project, class, values);
        Ok(())
    }

    /// Every allow-list kept: `(project, class, values)`, by project and class.
    pub fn allow_rows(&self) -> Vec<(String, String, Vec<String>)> {
        vec![]
    }

    /// This machine's opt-in features for PROJECT are FEATURES now (empty: none, and no row).
    pub fn put_local_features(&mut self, project: &str, features: &[String]) -> villa::Result<()> {
        let _stub = (project, features);
        Ok(())
    }

    /// This machine's opt-in features by project, as kept.
    pub fn local_feature_rows(&self) -> Vec<(String, Vec<String>)> {
        vec![]
    }
}

#[cfg(test)]
mod tests {
    use super::super::testkit::*;
    use crate::runners::health::Health;

    // [D] pure (a file): what the runner side keeps is in the store's tables, read back after a restart, and `kv` holds
    // none of it
    #[test]
    fn health_allow_lists_and_features_are_the_stores_own_rows_not_kv() {
        let dir = tempfile::tempdir().unwrap();
        {
            let mut s = store(dir.path());
            s.set_health("r1", Some(&Health::Unproven)).unwrap();
            s.put_allow("p1", "image", &["sha256:aa".into(), "sha256:bb".into()])
                .unwrap();
            s.put_allow("p1", "host", &["h".into()]).unwrap();
            s.put_allow("p2", "image", &["sha256:cc".into()]).unwrap();
            s.put_local_features("p1", &["podman".into()]).unwrap();
            assert_eq!(s.kv_count(), 0, "no kv row of the runners' state");
        }
        let mut s = reload(dir.path());
        assert_eq!(s.health("r1"), Health::Unproven);
        assert_eq!(
            s.allow_rows(),
            vec![
                ("p1".to_string(), "host".to_string(), vec!["h".to_string()]),
                (
                    "p1".to_string(),
                    "image".to_string(),
                    vec!["sha256:aa".to_string(), "sha256:bb".to_string()]
                ),
                (
                    "p2".to_string(),
                    "image".to_string(),
                    vec!["sha256:cc".to_string()]
                ),
            ]
        );
        assert_eq!(
            s.local_feature_rows(),
            vec![("p1".to_string(), vec!["podman".to_string()])]
        );
        // an emptied list and a runner gone leave no row
        s.put_allow("p2", "image", &[]).unwrap();
        s.put_local_features("p1", &[]).unwrap();
        s.set_health("r1", None).unwrap();
        assert_eq!(s.allow_rows().len(), 2);
        assert!(s.local_feature_rows().is_empty());
        assert_eq!(s.kv_count(), 0);
    }
}

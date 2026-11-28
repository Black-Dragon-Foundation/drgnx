//! The allow-lists (docs/guide/jobs.md, "Allow-lists"): what the user lets a project's jobs pull or run, per project.
//!
//! - **Classes:** `image` (a registry digest a job may pull: an index digest, or a platform digest; an index entry
//!   allows every platform it lists), `tool` (a pinned tool), `host` (a `host` stage: the job runs on the machine, not
//!   in a container) and `fetch` (reserved).
//! - **Per project.** A project's list never applies to another's: the lookup is keyed by the project first.
//! - **Only the user** edits a list (`jobs/allow` is a user-class method): a connection that is an agent's is refused
//!   at the dispatch, whatever the class, `host` included.
//! - Stored in `runtime.db`'s `kv` as `allow/<project>/<class>` (a JSON array), so no migration number is taken.

use std::collections::{BTreeMap, BTreeSet};

use forseti::ProjectId;

/// The classes of an allow-list.
pub const CLASSES: [&str; 4] = ["image", "tool", "host", "fetch"];

/// The `kv` key of PROJECT's CLASS list.
pub fn kv_key(project: &str, class: &str) -> String {
    format!("allow/{project}/{class}")
}

/// Every project's lists.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Allow {
    rows: BTreeMap<(ProjectId, String), BTreeSet<String>>,
}

impl Allow {
    /// Rows `(kv key, JSON array)` as `runtime.db` holds them; a key or value that does not parse is dropped.
    pub fn from_kv(rows: impl IntoIterator<Item = (String, String)>) -> Allow {
        let mut a = Allow::default();
        for (key, value) in rows {
            let mut parts = key.splitn(3, '/');
            let (Some("allow"), Some(project), Some(class)) =
                (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            if !CLASSES.contains(&class) {
                continue;
            }
            if let Ok(values) = serde_json::from_str::<BTreeSet<String>>(&value) {
                a.rows
                    .insert((ProjectId(project.to_string()), class.to_string()), values);
            }
        }
        a
    }

    /// PROJECT's CLASS list.
    pub fn list(&self, project: &ProjectId, class: &str) -> Vec<String> {
        self.rows
            .get(&(project.clone(), class.to_string()))
            .map(|s| s.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// VALUE added to (ON) or removed from PROJECT's CLASS list; the list and its JSON for `runtime.db`.
    pub fn set(
        &mut self,
        project: &ProjectId,
        class: &str,
        value: &str,
        on: bool,
    ) -> villa::Result<(Vec<String>, String)> {
        if !CLASSES.contains(&class) {
            return Err(villa::Error::invalid(format!(
                "{class:?} is not an allow class: image, tool, host or fetch"
            )));
        }
        if value.is_empty() || value.contains(['\0', '\n']) {
            return Err(villa::Error::invalid(
                "an allow entry is one non-empty line",
            ));
        }
        if class == "image" && on && !forseti::image_entry_ok(value) {
            return Err(villa::Error::invalid(format!(
                "{value:?} is not an image entry: an image entry is one digest, sha256:<64 hex> (an image's \
                 platform digest, or its registry's index digest)"
            )));
        }
        let set = self
            .rows
            .entry((project.clone(), class.to_string()))
            .or_default();
        if on {
            set.insert(value.to_string());
        } else {
            set.remove(value);
        }
        let list: Vec<String> = set.iter().cloned().collect();
        let json =
            serde_json::to_string(&list).map_err(|e| villa::Error::internal(e.to_string()))?;
        Ok((list, json))
    }

    /// Whether PROJECT's list of CLASS has VALUE. The project is the first key of the lookup: another project's list
    /// is never read.
    pub fn allowed(&self, project: &ProjectId, class: &str, value: &str) -> bool {
        self.rows
            .get(&(project.clone(), class.to_string()))
            .is_some_and(|s| s.contains(value))
    }

    /// Whether PROJECT may pull the image of platform digest PLATFORM, listed by the index INDEX (when the registry
    /// has one): the platform digest itself on the list, or its index.
    pub fn image_allowed(&self, project: &ProjectId, platform: &str, index: Option<&str>) -> bool {
        forseti::image_allowed(|e| self.allowed(project, "image", e), platform, index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> ProjectId {
        ProjectId(s.into())
    }

    fn dg(c: char) -> String {
        format!("sha256:{}", c.to_string().repeat(64))
    }

    // [D] pure
    #[test]
    fn another_projects_allow_list_does_not_apply() {
        let mut a = Allow::default();
        a.set(&p("drgnx"), "image", &dg('a'), true).unwrap();
        assert!(a.allowed(&p("drgnx"), "image", &dg('a')));
        assert!(!a.allowed(&p("other"), "image", &dg('a')));
        assert!(!a.allowed(&p("drgnx"), "tool", &dg('a')));
    }

    // [D] pure
    #[test]
    fn an_index_digest_allows_its_platforms() {
        let (index, amd64, other) = (dg('1'), dg('2'), dg('3'));
        let mut a = Allow::default();
        a.set(&p("drgnx"), "image", &index, true).unwrap();
        assert!(a.image_allowed(&p("drgnx"), &amd64, Some(&index)));
        assert!(!a.image_allowed(&p("drgnx"), &amd64, Some(&other)));
        assert!(!a.image_allowed(&p("drgnx"), &amd64, None));
        a.set(&p("drgnx"), "image", &amd64, true).unwrap();
        assert!(a.image_allowed(&p("drgnx"), &amd64, None));
    }

    // [D] pure (runners batch 2): an `image` entry is a digest, the one format the runner reads too; a repository or a
    // tag is refused with the format, so no list holds an entry the runner can't match
    #[test]
    fn an_image_entry_that_is_not_a_digest_is_refused() {
        let mut a = Allow::default();
        for bad in [
            "registry.example/img",
            "registry.example/img:45",
            "sha256:aa",
        ] {
            let e = a.set(&p("drgnx"), "image", bad, true).unwrap_err();
            assert!(e.message().contains("sha256:<64 hex>"), "{bad}: {e}");
        }
        assert_eq!(a, Allow::default());
        // the other classes keep their own values
        a.set(&p("drgnx"), "tool", "sha256:aa", true).unwrap();
    }

    // [D] pure
    #[test]
    fn a_list_round_trips_through_the_kv_rows() {
        let mut a = Allow::default();
        let (_, json) = a.set(&p("drgnx"), "host", "make-docs", true).unwrap();
        let back = Allow::from_kv([(kv_key("drgnx", "host"), json)]);
        assert_eq!(back, a);
        // a stray key or a broken value is dropped, never read as a list
        let back = Allow::from_kv([
            ("allow/drgnx/bogus".to_string(), "[\"x\"]".to_string()),
            ("allow/drgnx/image".to_string(), "not json".to_string()),
            ("other".to_string(), "[]".to_string()),
        ]);
        assert_eq!(back, Allow::default());
        assert!(a.set(&p("drgnx"), "bogus", "x", true).is_err());
        assert!(a.set(&p("drgnx"), "host", "", true).is_err());
    }
}

//! The allow-lists (docs/guide/jobs.md, "Allow-lists"): what the user lets a project's jobs pull or run, per project.
//!
//! - **Classes:** `image` (a registry digest a job may pull: an index digest, or a platform digest; an index entry
//!   allows every platform it lists; or `any`, every image of the project, still by digest), `tool` (a pinned tool),
//!   `host` (a `host` stage: the job runs on the machine, not in a container) and `net` (a host a networked job may reach, as `host:port` or `*.suffix:port`; or `NAME@HASH`,
//!   a new or changed networked entry the user lets run: [`super::netid`]) and `build-net` (its one value `mine`: every
//!   `mine` runner may build the project's images from the tree with the network; placement spec, decision 2).
//! - **Per project.** A project's list never applies to another's: the lookup is keyed by the project first.
//! - **Only the user** edits a list (`jobs/allow` is a user-class method): a connection that is an agent's is refused
//!   at the dispatch, whatever the class, `host` included.
//! - Kept in the job store's `runner_allow` table (one row per project and class), written by the store's one
//!   connection ([`crate::runners::job::Store::put_allow`]); this is the in-memory read of it.

use std::collections::{BTreeMap, BTreeSet};

use forseti::ProjectId;
use gleipnir::net::host::{AllowEntry, Target, parse_allow, suffix_warning};

use super::job::rows::BadRow;

/// The classes of an allow-list.
pub const CLASSES: [&str; 5] = ["image", "tool", "host", "net", "build-net"];

/// Every project's lists.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Allow {
    rows: BTreeMap<(ProjectId, String), BTreeSet<String>>,
    /// The lists whose row cannot be read, each with what to say of it: nothing on them counts, until the user sets one
    /// again.
    lost: BTreeMap<(ProjectId, String), String>,
}

impl Allow {
    /// These lists, and the ones of ROWS lost: each a `runner_allow` row (project, class) that cannot be read.
    pub fn with_lost(mut self, rows: &[BadRow]) -> Allow {
        for r in rows {
            if let [project, class] = r.keys.as_slice() {
                let says = format!(
                    "the {class} allow-list of {project} cannot be read ({}), so nothing on it counts: set it again",
                    r.why
                );
                self.lost
                    .insert((ProjectId(project.clone()), class.clone()), says);
            }
        }
        self
    }

    /// What to say of PROJECT's CLASS list when it cannot be read.
    pub fn lost(&self, project: &ProjectId, class: &str) -> Option<String> {
        self.lost
            .get(&(project.clone(), class.to_string()))
            .cloned()
    }

    /// Rows `(project, class, values)` as the store holds them; a row of a class nobody knows is dropped.
    pub fn from_rows(rows: impl IntoIterator<Item = (String, String, Vec<String>)>) -> Allow {
        let mut a = Allow::default();
        for (project, class, values) in rows {
            if CLASSES.contains(&class.as_str()) {
                a.rows
                    .insert((ProjectId(project), class), values.into_iter().collect());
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

    /// VALUE added to (ON) or removed from PROJECT's CLASS list; the list after, for the store. A value added to a lost
    /// list is a new list; nothing is removed from a lost one.
    pub fn set(
        &mut self,
        project: &ProjectId,
        class: &str,
        value: &str,
        on: bool,
    ) -> villa::Result<Vec<String>> {
        if !CLASSES.contains(&class) {
            return Err(villa::Error::invalid(format!(
                "{class:?} is not an allow class: image, tool, host, net or build-net"
            )));
        }
        if class == "build-net" && on && value != "mine" {
            return Err(villa::Error::invalid(format!(
                "{value:?} is not a build-net entry: its one value is `mine` (every `mine` runner may build the \
                 project's images from the tree with the network)"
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
                 platform digest, or its registry's index digest), or `any` for every image of the project"
            )));
        }
        // a net entry is kept in normal form; an entry that is not readable is still removed as it was written
        let value = if class == "net" {
            match net_value(value) {
                Ok(v) => v,
                Err(e) if on => return Err(e),
                Err(_) => value.to_string(),
            }
        } else {
            value.to_string()
        };
        let value = value.as_str();
        match self.lost(project, class) {
            Some(says) if !on => return Err(villa::Error::invalid(says)),
            _ => self.lost.remove(&(project.clone(), class.to_string())),
        };
        let set = self
            .rows
            .entry((project.clone(), class.to_string()))
            .or_default();
        if on {
            // the user's approval of a newer hash of a networked entry replaces the older ones of its NAME
            if class == "net"
                && let Some(name) = name_of(value)
            {
                set.retain(|e| name_of(e).as_deref() != Some(name.as_str()));
            }
            set.insert(value.to_string());
        } else {
            set.remove(value);
        }
        Ok(set.iter().cloned().collect())
    }

    /// Whether PROJECT's list of CLASS has VALUE. The project is the first key of the lookup: another project's list
    /// is never read.
    pub fn allowed(&self, project: &ProjectId, class: &str, value: &str) -> bool {
        self.rows
            .get(&(project.clone(), class.to_string()))
            .is_some_and(|s| s.contains(value))
    }

    /// What the user last let the networked entry NAME of PROJECT run as: its `NAME@HASH` ([`Allow::set`] keeps one).
    pub fn entry_allowed(&self, project: &ProjectId, name: &str) -> Option<&str> {
        let set = self.rows.get(&(project.clone(), "net".to_string()))?;
        set.iter()
            .find(|v| name_of(v).as_deref() == Some(name))
            .map(String::as_str)
    }

    /// Whether PROJECT may pull the image of platform digest PLATFORM, listed by the index INDEX (when the registry
    /// has one): the platform digest itself on the list, or its index.
    pub fn image_allowed(&self, project: &ProjectId, platform: &str, index: Option<&str>) -> bool {
        forseti::image_allowed(|e| self.allowed(project, "image", e), platform, index)
    }

    /// Whether PROJECT's `net` list lets a job reach TARGET: an exact entry, or a suffix entry that matches.
    pub fn net_allowed(&self, project: &ProjectId, target: &Target) -> bool {
        self.net_entries(project).iter().any(|e| e.matches(target))
    }

    /// PROJECT's `net` entries that are hosts (exact or suffix), as the proxy reads them; a `NAME@HASH` entry is not one.
    pub fn net_entries(&self, project: &ProjectId) -> Vec<AllowEntry> {
        self.list(project, "net")
            .iter()
            .filter(|v| !v.contains('@'))
            .filter_map(|v| parse_allow(v).ok())
            .collect()
    }

    /// The warning that `jobs allow` prints for a VALUE added to a CLASS list that opens more than one thing: a `net` suffix
    /// of fewer than three labels, and the `image` entry `any`.
    pub fn warning(class: &str, value: &str) -> Option<String> {
        match class {
            "net" => suffix_warning(&parse_allow(value).ok()?),
            "image" if value == forseti::ANY_IMAGE => Some(
                "warning: every image that this project's job pack names may now be pulled and run without a question, on \
                 each branch and for each later change of the pack; `--rm` ends it"
                    .into(),
            ),
            _ => None,
        }
    }
}

/// The second way that the words of a wait name after the exact COMMAND, which adds the image VALUE: the entry that allows
/// every image of the project. None: COMMAND adds something else.
pub fn any_image_way(command: &str, value: &str) -> Option<String> {
    let head = command
        .strip_suffix(value)
        .filter(|h| h.ends_with(" image "))?;
    Some(format!(
        "or `{head}{}` for every image of the project",
        forseti::ANY_IMAGE
    ))
}

/// The `net` entry that lets a changed networked entry NAME run: `NAME@HASH`, HASH the full SHA-256 in lower-case hex.
pub fn entry_value(name: &str, hash: &str) -> String {
    format!("{name}@{hash}")
}

/// The NAME of a `NAME@HASH` `net` entry; none for a host entry.
fn name_of(entry: &str) -> Option<String> {
    entry.split_once('@').map(|(name, _)| name.to_string())
}

/// The formats of a `net` entry, in every refusal.
const NET_FORMATS: &str = "a `net` entry is `host:port`, `*.suffix:port` or `NAME@HASH` (NAME a networked entry of \
                           the job pack, HASH the full SHA-256 that the wait gives: 64 lower-case hex digits, and the \
                           `+` parts that follow them)";

/// VALUE as it is stored in the `net` class: a host entry in normal form (by the one parser, `parse_allow`), or
/// `NAME@HASH` with the full digest and its marks ([`super::netid::value`]). A refusal names the entry and the formats.
fn net_value(value: &str) -> villa::Result<String> {
    if let Some((name, hash)) = value.split_once('@') {
        let name_ok = !name.is_empty()
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'));
        let hex = |s: &str, n: usize| {
            s.len() == n
                && s.bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        };
        let mut parts = hash.split('+');
        let hash_ok =
            parts.next().is_some_and(|h| hex(h, 64)) && parts.all(|m| hex(m, super::netid::MARK));
        if name_ok && hash_ok {
            return Ok(entry_value(name, hash));
        }
        return Err(villa::Error::invalid(format!(
            "{value:?} is not a net entry: {NET_FORMATS}"
        )));
    }
    parse_allow(value)
        .map(|e| e.normal())
        .map_err(|e| villa::Error::invalid(format!("{e}: {NET_FORMATS}")))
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

    // [D] pure: `any` allows every image of its project and of no other, the list shows it, `--rm` ends it and leaves the
    // digests; the refusal of a bad entry names it
    #[test]
    fn any_allows_every_image_of_its_project_until_it_is_removed() {
        let mut a = Allow::default();
        let e = a.set(&p("drgnx"), "image", "all", true).unwrap_err();
        assert!(e.message().contains("`any`"), "{e}");
        a.set(&p("drgnx"), "image", &dg('a'), true).unwrap();
        assert_eq!(
            a.set(&p("drgnx"), "image", "any", true).unwrap(),
            ["any".to_string(), dg('a')]
        );
        assert!(a.image_allowed(&p("drgnx"), &dg('b'), None));
        assert!(!a.image_allowed(&p("other"), &dg('b'), None));
        assert_eq!(
            a.set(&p("drgnx"), "image", "any", false).unwrap(),
            [dg('a')]
        );
        assert!(!a.image_allowed(&p("drgnx"), &dg('b'), None));
        assert!(a.image_allowed(&p("drgnx"), &dg('a'), None));
        // it opens the images alone: `any` is no value of the other classes that check theirs
        assert!(a.set(&p("drgnx"), "build-net", "any", true).is_err());
        assert!(a.set(&p("drgnx"), "net", "any", true).is_err());
    }

    // [D] pure
    #[test]
    fn a_list_round_trips_through_the_stores_rows() {
        let mut a = Allow::default();
        let list = a.set(&p("drgnx"), "host", "make-docs", true).unwrap();
        let back = Allow::from_rows([("drgnx".to_string(), "host".to_string(), list)]);
        assert_eq!(back, a);
        // a row of a class nobody knows is dropped, never read as a list
        let back = Allow::from_rows([("drgnx".to_string(), "bogus".to_string(), vec!["x".into()])]);
        assert_eq!(back, Allow::default());
        assert!(a.set(&p("drgnx"), "bogus", "x", true).is_err());
        assert!(a.set(&p("drgnx"), "host", "", true).is_err());
    }

    fn at(s: &str) -> Target {
        gleipnir::net::host::parse_target(s).unwrap()
    }

    // [D] pure: a `net` entry is one allow entry (exact or suffix) or `NAME@HASH`; each refusal names the formats
    #[test]
    fn a_net_entry_is_a_host_port_or_a_suffix_or_a_name_at_hash() {
        let mut a = Allow::default();
        let full = "a".repeat(64);
        for good in [
            "index.crates.io:443".to_string(),
            "*.hf.co:443".to_string(),
            format!("deny-data@{full}"),
        ] {
            assert!(a.set(&p("drgnx"), "net", &good, true).is_ok(), "{good}");
        }
        for bad in [
            "index.crates.io",
            "*.com:443",
            "*.google.internal:80",
            "metadata.google.internal:80",
            "10.0.0.1:443",
            "https://index.crates.io",
            "@aaaa",
            "x@",
            "x@zz",
            "bad name@aaaa",
        ] {
            let e = a.set(&p("drgnx"), "net", bad, true).unwrap_err();
            assert!(e.message().contains("NAME@HASH"), "{bad}: {e}");
        }
        assert_eq!(a.list(&p("drgnx"), "net").len(), 3);
    }

    // [D] pure: the old reserved class is not read as a list
    #[test]
    fn a_fetch_row_is_dropped_on_read() {
        assert_eq!(CLASSES, ["image", "tool", "host", "net", "build-net"]);
        let back =
            Allow::from_rows([("drgnx".to_string(), "fetch".to_string(), vec!["x:1".into()])]);
        assert_eq!(back, Allow::default());
        let mut a = Allow::default();
        assert!(a.set(&p("drgnx"), "fetch", "x.test:443", true).is_err());
    }

    // [D] pure
    #[test]
    fn another_projects_net_list_does_not_apply() {
        let mut a = Allow::default();
        a.set(&p("drgnx"), "net", "index.crates.io:443", true)
            .unwrap();
        a.set(&p("drgnx"), "net", "*.hf.co:443", true).unwrap();
        assert!(a.net_allowed(&p("drgnx"), &at("index.crates.io:443")));
        assert!(!a.net_allowed(&p("other"), &at("index.crates.io:443")));
        assert!(!a.net_allowed(&p("other"), &at("x.hf.co:443")));
        assert!(a.net_entries(&p("other")).is_empty());
        assert_eq!(a.net_entries(&p("drgnx")).len(), 2);
    }

    // [D] pure
    #[test]
    fn net_allowed_matches_suffix_entries() {
        let mut a = Allow::default();
        a.set(&p("drgnx"), "net", "*.hf.co:443", true).unwrap();
        assert!(a.set(&p("drgnx"), "net", "deny-data@", true).is_err());
        a.set(
            &p("drgnx"),
            "net",
            &format!("deny-data@{}", "b".repeat(64)),
            true,
        )
        .unwrap();
        for yes in ["cas-bridge.xethub.hf.co:443", "A.B.hf.co.:443"] {
            assert!(a.net_allowed(&p("drgnx"), &at(yes)), "{yes}");
        }
        for no in ["hf.co:443", "evilhf.co:443", "x.hf.co:80"] {
            assert!(!a.net_allowed(&p("drgnx"), &at(no)), "{no}");
        }
        // a `NAME@HASH` entry is no host
        assert_eq!(a.net_entries(&p("drgnx")).len(), 1);
    }

    // [D] pure: `*.HF.co.:443` and `*.hf.co:443` are one row, and either spelling removes it
    #[test]
    fn a_net_entry_is_stored_and_removed_in_normal_form() {
        let mut a = Allow::default();
        a.set(&p("drgnx"), "net", "*.HF.co.:443", true).unwrap();
        let list = a.set(&p("drgnx"), "net", "*.hf.co:443", true).unwrap();
        assert_eq!(list, vec!["*.hf.co:443".to_string()]);
        let list = a.set(&p("drgnx"), "net", "*.HF.CO:443", false).unwrap();
        assert!(list.is_empty(), "{list:?}");
        assert!(Allow::warning("net", "*.HF.co.:443").is_some());
        assert_eq!(Allow::warning("net", "*.cdn.hf.co:443"), None);
    }

    // [D] pure (W3 row try 3: the user's list kept old `NAME@HASH` entries): the user's approval of a newer hash of
    // a networked entry replaces the older ones of that NAME, in the same write
    #[test]
    fn a_newer_hash_of_a_name_replaces_the_older_ones() {
        let mut a = Allow::default();
        let old = entry_value("deny-data", &"a".repeat(64));
        let new = entry_value("deny-data", &"b".repeat(64));
        a.set(&p("drgnx"), "net", &old, true).unwrap();
        let list = a.set(&p("drgnx"), "net", &new, true).unwrap();
        assert_eq!(list, vec![new.clone()]);
        assert!(!a.allowed(&p("drgnx"), "net", &old));
        // the same hash again changes nothing
        assert_eq!(a.set(&p("drgnx"), "net", &new, true).unwrap(), vec![new]);
    }

    // [D] pure: another NAME, a host entry and another project's list are kept
    #[test]
    fn a_new_hash_keeps_every_other_entry() {
        let mut a = Allow::default();
        let (h1, h2, h3) = ("a".repeat(64), "b".repeat(64), "c".repeat(64));
        for v in [
            entry_value("deny-data", &h1),
            entry_value("ghostty-vt-tarballs", &h2),
            "*.hf.co:443".to_string(),
        ] {
            a.set(&p("drgnx"), "net", &v, true).unwrap();
        }
        a.set(&p("other"), "net", &entry_value("deny-data", &h1), true)
            .unwrap();
        let new = entry_value("deny-data", &h3);
        let list = a.set(&p("drgnx"), "net", &new, true).unwrap();
        let mut want = vec![
            "*.hf.co:443".to_string(),
            new,
            entry_value("ghostty-vt-tarballs", &h2),
        ];
        want.sort();
        assert_eq!(list, want);
        assert!(a.allowed(&p("other"), "net", &entry_value("deny-data", &h1)));
        // a host entry replaces nothing
        let list = a.set(&p("drgnx"), "net", "x.hf.co:443", true).unwrap();
        assert_eq!(list.len(), 4, "{list:?}");
    }

    // [D] pure (the user's question, 2026-12-09): a suffix entry covers the names under it, never the bare name
    #[test]
    fn a_suffix_entry_does_not_match_the_bare_name() {
        let mut a = Allow::default();
        a.set(&p("drgnx"), "net", "*.huggingface.co:443", true)
            .unwrap();
        assert!(a.net_allowed(&p("drgnx"), &at("cdn-lfs.huggingface.co:443")));
        assert!(!a.net_allowed(&p("drgnx"), &at("huggingface.co:443")));
        a.set(&p("drgnx"), "net", "huggingface.co:443", true)
            .unwrap();
        assert!(a.net_allowed(&p("drgnx"), &at("huggingface.co:443")));
    }

    // [D] pure: the full 64-digit SHA-256 only
    #[test]
    fn a_name_at_hash_needs_the_full_digest() {
        let mut a = Allow::default();
        let full = "0123456789abcdef".repeat(4);
        assert_eq!(entry_value("deny-data", &full), format!("deny-data@{full}"));
        assert!(
            a.set(
                &p("drgnx"),
                "net",
                &format!("deny-data@{}", &full[..12]),
                true
            )
            .is_err()
        );
        assert!(
            a.set(
                &p("drgnx"),
                "net",
                &format!("deny-data@{}", &full[..63]),
                true
            )
            .is_err()
        );
        assert!(
            a.set(&p("drgnx"), "net", &format!("deny-data@{full}0"), true)
                .is_err()
        );
        assert!(
            a.set(
                &p("drgnx"),
                "net",
                &format!("deny-data@{}", full.to_uppercase()),
                true
            )
            .is_err()
        );
        assert!(
            a.set(&p("drgnx"), "net", &format!("deny-data@{full}"), true)
                .is_ok()
        );
        assert!(a.allowed(&p("drgnx"), "net", &entry_value("deny-data", &full)));
    }
}

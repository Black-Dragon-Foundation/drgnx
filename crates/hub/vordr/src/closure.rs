//! The closure of a lock file (`docs/guide/job-packs.md`, "A closure of packages"): which external packages an entry
//! builds, read from the preset's declaration of its lock as a graph of records. Pure: the lock's text in, key pairs out.
//!
//! The declaration is data (`[fetch.closure]` of a preset): the file, the array of records, the fields that name a
//! record, the field that lists its edges and the fields that fix an external package. No tool is named here.

use villa::{Error, Result};

/// A preset's `[fetch.closure]`: how its lock file is a graph of records.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClosureDecl {
    /// The lock file (a path of the tree).
    pub file: String,
    /// The array of tables that holds the records.
    pub array: String,
    /// The fields that name a record and give its version.
    pub name: String,
    pub version: String,
    /// The field that lists a record's edges: each entry is `NAME`, `NAME VERSION` or `NAME VERSION (SOURCE)`.
    pub edges: String,
    /// A record that has this field is external (fetched); one that has not is a member of the tree.
    pub external: String,
    /// The fields of an external record that fix its content (the key holds their values).
    pub identity: Vec<String>,
}

/// The key pairs of the closure of ROOTS in TEXT (the lock's content) under DECL: one `(closure:NAME VERSION, identity)`
/// for each external record that a walk of the edges from the records named ROOTS reaches, sorted. A member of the tree
/// is walked, never listed: its code is the tree's, and a new external package that it uses is listed.
pub fn key_pairs(
    text: &str,
    decl: &ClosureDecl,
    roots: &[String],
) -> Result<Vec<(String, String)>> {
    let doc = text
        .parse::<toml_edit::DocumentMut>()
        .map_err(|e| Error::invalid(format!("{}: {e}", decl.file)))?;
    let records: Vec<Rec> = doc
        .get(&decl.array)
        .and_then(|a| a.as_array_of_tables())
        .map(|a| a.iter().map(|t| Rec::read(t, decl)).collect())
        .unwrap_or_default();
    let mut seen: Vec<bool> = vec![false; records.len()];
    let mut todo: Vec<usize> = vec![];
    for root in roots {
        let hits: Vec<usize> = (0..records.len())
            .filter(|&i| records[i].name == *root)
            .collect();
        if hits.is_empty() {
            return Err(Error::not_found(format!(
                "the closure names `{root}`, which `{}` has no record of",
                decl.file
            )));
        }
        todo.extend(hits);
    }
    while let Some(i) = todo.pop() {
        if std::mem::replace(&mut seen[i], true) {
            continue;
        }
        for edge in &records[i].edges {
            let mut words = edge.split_whitespace();
            let Some(name) = words.next() else {
                continue;
            };
            let version = words.next().filter(|w| !w.starts_with('('));
            for (j, r) in records.iter().enumerate() {
                if r.name == name && version.is_none_or(|v| r.version == v) {
                    todo.push(j);
                }
            }
        }
    }
    let mut out: Vec<(String, String)> = records
        .iter()
        .zip(&seen)
        .filter(|(r, reached)| **reached && r.external)
        .map(|(r, _)| {
            (
                format!("closure:{} {}", r.name, r.version),
                r.identity.join(" "),
            )
        })
        .collect();
    out.sort();
    out.dedup();
    Ok(out)
}

/// One record of the lock: its name, version, edges, whether it is external and the values that fix its content.
struct Rec {
    name: String,
    version: String,
    edges: Vec<String>,
    external: bool,
    identity: Vec<String>,
}

impl Rec {
    fn read(t: &toml_edit::Table, d: &ClosureDecl) -> Rec {
        let word = |k: &str| t.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        Rec {
            name: word(&d.name),
            version: word(&d.version),
            edges: t
                .get(&d.edges)
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|e| e.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default(),
            external: t.get(&d.external).is_some(),
            identity: d.identity.iter().map(|k| word(k)).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decl() -> ClosureDecl {
        ClosureDecl {
            file: "Cargo.lock".into(),
            array: "package".into(),
            name: "name".into(),
            version: "version".into(),
            edges: "dependencies".into(),
            external: "source".into(),
            identity: vec!["source".into(), "checksum".into()],
        }
    }

    const SRC: &str = "registry+https://github.com/rust-lang/crates.io-index";

    /// A lock of members `app` (needs `liba`, `serde 1.0.1`), `tool` (needs `libb`) and `libm` (a member that `app` needs),
    /// and external `liba`, `libb`, `serde 1.0.1`, `serde 2.0.0`, `leaf`.
    fn lock(extra: &str) -> String {
        format!(
            "version = 4\n\n\
             [[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\"liba\", \"libm\", \"serde 1.0.1\"]\n\n\
             [[package]]\nname = \"libm\"\nversion = \"0.1.0\"\ndependencies = [\"leaf\"]\n\n\
             [[package]]\nname = \"tool\"\nversion = \"0.1.0\"\ndependencies = [\"libb\", \"serde 2.0.0\"]\n\n\
             [[package]]\nname = \"liba\"\nversion = \"1.0.0\"\nsource = \"{SRC}\"\nchecksum = \"aaaa\"\ndependencies = [\"serde 1.0.1 (registry+https://github.com/rust-lang/crates.io-index)\"]\n\n\
             [[package]]\nname = \"libb\"\nversion = \"1.0.0\"\nsource = \"{SRC}\"\nchecksum = \"bbbb\"\n\n\
             [[package]]\nname = \"leaf\"\nversion = \"0.3.0\"\nsource = \"{SRC}\"\nchecksum = \"1eaf\"\n\n\
             [[package]]\nname = \"serde\"\nversion = \"1.0.1\"\nsource = \"{SRC}\"\nchecksum = \"5e01\"\n\n\
             [[package]]\nname = \"serde\"\nversion = \"2.0.0\"\nsource = \"{SRC}\"\nchecksum = \"5e02\"\n{extra}"
        )
    }

    fn names(p: &[(String, String)]) -> Vec<&str> {
        p.iter().map(|(k, _)| k.as_str()).collect()
    }

    /// [D] pure: the walk goes through members and edges with a version, and lists only external packages
    #[test]
    fn the_closure_lists_the_external_packages_reached_and_no_member() {
        let p = key_pairs(&lock(""), &decl(), &["app".into()]).unwrap();
        assert_eq!(
            names(&p),
            [
                "closure:leaf 0.3.0",
                "closure:liba 1.0.0",
                "closure:serde 1.0.1"
            ]
        );
        assert_eq!(p[0].1, format!("{SRC} 1eaf"));
    }

    /// [D] pure: two roots give the union, and a version in an edge picks that version only
    #[test]
    fn two_roots_give_the_union_and_an_edge_with_a_version_picks_it() {
        let p = key_pairs(&lock(""), &decl(), &["app".into(), "tool".into()]).unwrap();
        assert_eq!(
            names(&p),
            [
                "closure:leaf 0.3.0",
                "closure:liba 1.0.0",
                "closure:libb 1.0.0",
                "closure:serde 1.0.1",
                "closure:serde 2.0.0"
            ]
        );
    }

    /// [D] pure: a package outside the closure, and a member's own record, change nothing in the pairs
    #[test]
    fn a_package_outside_the_closure_and_a_new_member_keep_the_pairs() {
        let extra = format!(
            "\n[[package]]\nname = \"newbie\"\nversion = \"9.9.9\"\nsource = \"{SRC}\"\nchecksum = \"9999\"\n\n\
             [[package]]\nname = \"other\"\nversion = \"0.1.0\"\ndependencies = [\"newbie\"]\n"
        );
        let a = key_pairs(&lock(""), &decl(), &["app".into()]).unwrap();
        let b = key_pairs(&lock(&extra), &decl(), &["app".into()]).unwrap();
        assert!(!a.is_empty());
        assert_eq!(a, b);
    }

    /// [D] pure: a changed checksum inside the closure changes the pairs
    #[test]
    fn a_changed_checksum_inside_the_closure_changes_the_pairs() {
        let a = key_pairs(&lock(""), &decl(), &["app".into()]).unwrap();
        let b = key_pairs(&lock("").replace("1eaf", "1eb0"), &decl(), &["app".into()]).unwrap();
        assert_ne!(a, b);
    }

    /// [D] pure: a root that the lock does not have is refused by name
    #[test]
    fn a_root_that_is_not_in_the_lock_is_refused() {
        let e = key_pairs(&lock(""), &decl(), &["nope".into()]).unwrap_err();
        assert!(e.to_string().contains("nope"), "{e}");
    }
}

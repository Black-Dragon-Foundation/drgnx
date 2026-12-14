//! The download list of a lock file (`docs/guide/job-packs.md`, "A closure of packages" and "files"): the `URL SHA256 NAME`
//! lines of every external package of one or more locks, made from the preset's declaration. Pure: the locks' text in,
//! the list's text out.
//!
//! The declaration is data (`[fetch.list]` of a preset), as `[fetch.closure]` is: the lock files, the array of records,
//! the fields that name a record, the `source` that a fetched record has and the one value of it the download knows, and
//! a line template. No tool is named here.
//!
//! This code is the hub's, not the runner's (the runner holds no project code): the hub reads the frozen tree's locks at
//! submit, writes the list into the fetch job's `derived.fetch.list`, and the runner's `files` download reads that list.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;

use villa::{Error, Result};

/// A preset's `[fetch.list]`: how its lock files are a list of downloads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListDecl {
    /// The lock files (globs of the tree, `/`-separated); every match is read, and their records give one union.
    pub files: Vec<String>,
    /// The array of tables that holds the records.
    pub array: String,
    /// The fields that name a record and give its version.
    pub name: String,
    pub version: String,
    /// The field that says where a record comes from: a record without it is a member of the tree (no download).
    pub source: String,
    /// The one value of `source` that the line template can download. Any other value is refused, by the package's name.
    pub registry: String,
    /// The field that holds a record's SHA-256.
    pub checksum: String,
    /// One list line, with `{name}`, `{version}` and `{checksum}`.
    pub line: String,
}

/// The list of every external record of LOCKS (`(path, text)` of each lock file) under DECL: one line each, sorted, with
/// one line for a package that two locks hold (the same checksum under the same name and version). A record that has a
/// `source` other than the declared one, or no checksum, is refused and named.
pub fn list_text(locks: &[(String, String)], decl: &ListDecl) -> Result<String> {
    // (name, version) to its sum: a package that two locks hold with one sum is one line, with two sums it is refused
    let mut found: BTreeMap<(String, String), String> = BTreeMap::new();
    for (path, text) in locks {
        let doc = text
            .parse::<toml_edit::DocumentMut>()
            .map_err(|e| Error::invalid(format!("{path}: {e}")))?;
        let Some(records) = doc.get(&decl.array).and_then(|a| a.as_array_of_tables()) else {
            continue;
        };
        for t in records.iter() {
            let word = |k: &str| t.get(k).and_then(|v| v.as_str()).unwrap_or("");
            let (name, version) = (word(&decl.name), word(&decl.version));
            let source = word(&decl.source);
            // no source: a member of the tree, which has nothing to download
            if t.get(&decl.source).is_none() {
                continue;
            }
            if source != decl.registry {
                return Err(Error::refused(format!(
                    "{path}: the package {name} {version} comes from `{source}`, which the preset's download list cannot fetch \
                     (only `{}`)",
                    decl.registry
                )));
            }
            let sum = word(&decl.checksum);
            if sum.is_empty() {
                return Err(Error::invalid(format!(
                    "{path}: the package {name} {version} has no `{}`, and a download line needs its sum",
                    decl.checksum
                )));
            }
            match found.entry((name.to_string(), version.to_string())) {
                Entry::Vacant(v) => {
                    v.insert(sum.to_string());
                }
                Entry::Occupied(o) if o.get() != sum => {
                    return Err(Error::invalid(format!(
                        "{path}: the package {name} {version} has the sum {sum}, and another lock has {}",
                        o.get()
                    )));
                }
                Entry::Occupied(_) => {}
            }
        }
    }
    let mut lines: Vec<String> = found
        .into_iter()
        .map(|((name, version), sum)| {
            decl.line
                .replace("{name}", &name)
                .replace("{version}", &version)
                .replace("{checksum}", &sum)
        })
        .collect();
    lines.sort();
    Ok(lines.iter().map(|l| format!("{l}\n")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const REG: &str = "registry+https://github.com/rust-lang/crates.io-index";
    const SUM_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SUM_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn decl() -> ListDecl {
        ListDecl {
            files: vec!["Cargo.lock".into(), "**/Cargo.lock".into()],
            array: "package".into(),
            name: "name".into(),
            version: "version".into(),
            source: "source".into(),
            registry: REG.into(),
            checksum: "checksum".into(),
            line: "https://dl.example/{name}/{name}-{version}.crate {checksum} crates/{name}-{version}.crate".into(),
        }
    }

    fn pkg(name: &str, version: &str, extra: &str) -> String {
        format!("[[package]]\nname = \"{name}\"\nversion = \"{version}\"\n{extra}\n")
    }

    fn reg(name: &str, version: &str, sum: &str) -> String {
        pkg(
            name,
            version,
            &format!("source = \"{REG}\"\nchecksum = \"{sum}\""),
        )
    }

    fn lock(path: &str, body: &str) -> (String, String) {
        (path.into(), format!("version = 4\n\n{body}"))
    }

    /// [D] pure: each external record is one line of the template, sorted; a member of the tree (no `source`) has none
    #[test]
    fn each_external_record_is_one_line_and_a_member_is_none() {
        let l = lock(
            "Cargo.lock",
            &format!(
                "{}\n{}\n{}",
                pkg("app", "0.1.0", ""),
                reg("serde", "1.0.1", SUM_B),
                reg("anyhow", "2.0.0", SUM_A)
            ),
        );
        let text = list_text(&[l], &decl()).unwrap();
        assert_eq!(
            text,
            format!(
                "https://dl.example/anyhow/anyhow-2.0.0.crate {SUM_A} crates/anyhow-2.0.0.crate\n\
                 https://dl.example/serde/serde-1.0.1.crate {SUM_B} crates/serde-1.0.1.crate\n"
            )
        );
    }

    /// [D] pure: several locks give one union: a package that two hold is one line, one that only the second holds is there
    #[test]
    fn two_locks_give_the_union_by_package() {
        let one = lock("Cargo.lock", &reg("serde", "1.0.1", SUM_A));
        let two = lock(
            "tools/Cargo.lock",
            &format!(
                "{}\n{}",
                reg("serde", "1.0.1", SUM_A),
                reg("leaf", "0.3.0", SUM_B)
            ),
        );
        let text = list_text(&[one, two], &decl()).unwrap();
        assert_eq!(text.lines().count(), 2, "{text}");
        assert!(text.contains("leaf-0.3.0.crate"), "{text}");
        assert!(text.contains("serde-1.0.1.crate"), "{text}");
    }

    /// [D] pure: a package at a source the template cannot download (git, another registry) is refused, by its name
    #[test]
    fn a_package_of_another_source_is_refused_by_name() {
        let git = pkg(
            "gitdep",
            "0.2.0",
            "source = \"git+https://example.org/gitdep#abc\"",
        );
        let e = list_text(&[lock("Cargo.lock", &git)], &decl()).unwrap_err();
        assert!(e.to_string().contains("gitdep"), "{e}");
    }

    /// [D] pure: a registry package with no checksum is refused, by its name (a list line needs the sum)
    #[test]
    fn a_registry_package_with_no_checksum_is_refused_by_name() {
        let bare = pkg("nosum", "1.0.0", &format!("source = \"{REG}\""));
        let e = list_text(&[lock("Cargo.lock", &bare)], &decl()).unwrap_err();
        assert!(e.to_string().contains("nosum"), "{e}");
    }

    /// [D] pure: two locks that hold one name and version with different sums are refused, by the package (one list line
    /// per name in the artifact's `crates/` folder cannot hold both)
    #[test]
    fn one_package_with_two_sums_is_refused_by_name() {
        let one = lock("Cargo.lock", &reg("serde", "1.0.1", SUM_A));
        let two = lock("tools/Cargo.lock", &reg("serde", "1.0.1", SUM_B));
        let e = list_text(&[one, two], &decl()).unwrap_err();
        assert!(e.to_string().contains("serde"), "{e}");
    }

    /// [D] pure: the same locks in another order give the same text (the list is part of a job's input)
    #[test]
    fn the_order_of_the_locks_does_not_change_the_list() {
        let one = lock("Cargo.lock", &reg("serde", "1.0.1", SUM_A));
        let two = lock("tools/Cargo.lock", &reg("leaf", "0.3.0", SUM_B));
        assert_eq!(
            list_text(&[one.clone(), two.clone()], &decl()).unwrap(),
            list_text(&[two, one], &decl()).unwrap()
        );
    }
}

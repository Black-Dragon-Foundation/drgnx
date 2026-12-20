//! Base-side policy (`docs/develop/orchestration.md`, "Policy from the base"): the rule pack a job was approved with,
//! and the policy files (`vordr::pack::POLICY_PATHS`) read at the line's base commit, never at the tip, so a tip
//! can't change the rules it is judged by.  A tip that edits a policy file asks the user at its merge
//! (`runner::git`, `code.ci-config`).

use std::path::Path;

use huginn::read::{Limits, read_all};
use huginn::value::{Datum, Node};
use vordr::pack::Pack;

/// The pack drgnx ships: the one a plan run meets unless its plan names another (`**Pack:** FILE`).
pub const DEFAULT_PACK: &str = include_str!("../../../../../etc/orch/drgnx-default.eld");

/// The most a procedure's text may hold (it rides in the pack's record and in briefs).
pub const PROCEDURE_CAP: usize = 8 * 1024;

/// One row of `test/frozen.eld`: a test file and its tests switched off.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Frozen {
    pub file: String,
    pub tests: Vec<String>,
}

/// The policy a gate reads for one line.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Policy {
    pub pack: Pack,
    /// `test/frozen.eld`'s rows: known reds a gate doesn't count.
    pub frozen: Vec<Frozen>,
    /// `test/flaky.eld`'s test names.
    pub flaky: Vec<String>,
}

impl Policy {
    /// The policy at commit REV of REPO, with PACK (the job's, frozen at its approval).  A policy file REV doesn't
    /// have reads as empty; one that doesn't read is an error.
    pub async fn at(repo: &Path, rev: &str, pack: &Pack) -> villa::Result<Policy> {
        let (repo, rev) = (repo.to_owned(), rev.to_owned());
        let (frozen, flaky) = crate::clock::blocking(move |b| {
            Ok::<_, villa::Error>((
                show(b, &repo, &rev, "test/frozen.eld")?,
                show(b, &repo, &rev, "test/flaky.eld")?,
            ))
        })
        .await
        .map_err(|e| villa::Error::internal(e.to_string()))??;
        Ok(Policy {
            pack: pack.clone(),
            frozen: frozen_rows(&frozen).map_err(|e| villa::Error::invalid(e.to_string()))?,
            flaky: heads(&flaky).map_err(|e| villa::Error::invalid(e.to_string()))?,
        })
    }
}

/// FILE at REV in REPO; empty when REV has no such file.
fn show(b: &saman::Blocking, repo: &Path, rev: &str, file: &str) -> villa::Result<String> {
    let out = crate::proc::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["show", &format!("{rev}:{file}")])
        .output(b)
        .map_err(|e| villa::Error::invalid(format!("git show {rev}:{file}: {e}")))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    // a missing path is "no rows"; a missing revision is an error
    let has_rev = crate::proc::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["cat-file", "-e", &format!("{rev}^{{commit}}")])
        .status(b)
        .map_err(|e| villa::Error::invalid(format!("git cat-file {rev}: {e}")))?;
    if has_rev.success() {
        Ok(String::new())
    } else {
        Err(villa::Error::invalid(format!(
            "no commit {rev} in {}",
            repo.display()
        )))
    }
}

/// TEXT's one top-level list (a policy file), as its items.
fn top(text: &str) -> villa::Result<Vec<Node>> {
    let nodes = read_all(text.as_bytes(), Limits::default())
        .map_err(|r| villa::Error::invalid(r.to_string()))?;
    match nodes.into_iter().next().map(|n| n.datum) {
        None => Ok(Vec::new()),
        Some(Datum::List(items)) => Ok(items),
        Some(Datum::Sym(s)) if s == "nil" => Ok(Vec::new()),
        Some(_) => Err(villa::Error::invalid("a policy file is one list")),
    }
}

fn text(n: &Node) -> Option<&str> {
    match &n.datum {
        Datum::Sym(s) | Datum::Str(s) => Some(s),
        _ => None,
    }
}

/// Each row's head (a row is `(NAME :key value …)`).
fn heads(text_: &str) -> villa::Result<Vec<String>> {
    Ok(top(text_)?
        .iter()
        .filter_map(|row| match &row.datum {
            Datum::List(items) => items.first().and_then(text).map(str::to_owned),
            _ => None,
        })
        .collect())
}

/// `test/frozen.eld`'s rows: `(FILE … :tests (NAME …) …)`.
fn frozen_rows(text_: &str) -> villa::Result<Vec<Frozen>> {
    let mut out = Vec::new();
    for row in top(text_)? {
        let Datum::List(items) = &row.datum else {
            continue;
        };
        let Some(file) = items.first().and_then(text) else {
            continue;
        };
        let mut tests = Vec::new();
        for pair in items[1..].chunks(2) {
            if let [k, v] = pair
                && text(k) == Some(":tests")
                && let Datum::List(names) = &v.datum
            {
                tests.extend(names.iter().filter_map(text).map(str::to_owned));
            }
        }
        out.push(Frozen {
            file: file.to_owned(),
            tests,
        });
    }
    Ok(out)
}

/// TEXT (a pack file) as a pack; refused when it doesn't read or names what the hub doesn't know.
pub fn read_pack(_text: &str) -> villa::Result<Pack> {
    Err(villa::Error::invalid("not read yet"))
}

/// The old reader of a Lisp pack file, kept for the golden test until the switch.
#[cfg(test)]
fn read_pack_eld(text_: &str) -> villa::Result<Pack> {
    let nodes = read_all(text_.as_bytes(), Limits::default())
        .map_err(|e| villa::Error::invalid(e.to_string()))?;
    let node = nodes
        .first()
        .ok_or_else(|| villa::Error::invalid("the pack file is empty"))?;
    let pack: Pack =
        huginn::de::from_node(node).map_err(|e| villa::Error::invalid(e.to_string()))?;
    let problems = pack.problems();
    if problems.is_empty() {
        Ok(pack)
    } else {
        Err(villa::Error::invalid(problems.join("; ")))
    }
}

/// The pack drgnx ships.
pub fn default_pack() -> Pack {
    read_pack(DEFAULT_PACK).expect("etc/orch/drgnx-default.eld reads (orch::policy::tests)")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shipped_pack_reads() {
        let p = default_pack();
        assert_eq!(p.name, "drgnx-default");
        // red first, the author check and affected groups; a project's own pack adds the rest (the push gate needs
        // the project's tiers)
        assert!(p.on("red-first") && p.on("author-check") && p.on("affected-groups"));
        assert!(!p.on("push-gate"));
        assert!(!p.on("merge-notes") && !p.on("trailers"));
        assert!(p.build_reds("rust"));
        assert_eq!(p.batch(), 3);
        assert!(p.is_test_path("runtime/crates/x/src/a/tests.rs"));
        // any project's: no project's commands (the author check is the task's own tests)
        assert!(p.author_check.is_empty() && p.rule_tests.is_empty() && p.push_tiers.is_empty());
        assert!(p.groups.is_empty() && p.shared_paths.is_empty());
        assert!(read_pack("(:name \"x\" :rules ((:id \"nope\" :kind \"enforced\")))").is_err());
    }

    #[test]
    fn frozen_and_flaky_rows_read() {
        let f = frozen_rows(
            ";; c\n((\"a.el\" :by \"p\" :tests (x y) :keep (z)) (\"b.el\" :tests (w)))\n",
        )
        .unwrap();
        assert_eq!(
            f,
            vec![
                Frozen {
                    file: "a.el".into(),
                    tests: vec!["x".into(), "y".into()]
                },
                Frozen {
                    file: "b.el".into(),
                    tests: vec!["w".into()]
                },
            ]
        );
        assert!(frozen_rows("()\n").unwrap().is_empty());
        assert_eq!(
            heads("((t1 :reason \"r\") (t2))").unwrap(),
            vec!["t1", "t2"]
        );
    }

    /// Golden: the shipped pack reads the same from `drgnx-default.eld` and `drgnx-default.toml` (the third rule's doc
    /// names the new policy file).
    #[test]
    fn the_default_pack_reads_the_same_from_toml() {
        let mut old = read_pack_eld(include_str!("../../../../../etc/orch/drgnx-default.eld"))
            .expect("the Lisp pack reads");
        old.rules[2].doc = old.rules[2].doc.replace("affected.eld", "affected.toml");
        let new = read_pack(include_str!("../../../../../etc/orch/drgnx-default.toml")).ok();
        assert_eq!(new, Some(old));
    }

    #[test]
    fn a_pack_of_another_version_is_refused() {
        let ok = include_str!("../../../../../etc/orch/drgnx-default.toml");
        let said = read_pack(&ok.replace("version = 1", "version = 2"))
            .map(|_| String::new())
            .unwrap_or_else(|e| e.message().to_owned());
        assert!(said.contains("version 2"), "{said}");
        // Lisp is no pack
        assert!(read_pack("(:name \"x\")").is_err());
    }

    /// The policy files are TOML: `[[row]]` tables in `test/frozen.toml`, `[[test]]` tables in `test/flaky.toml`; a
    /// key a row does not have, a test both frozen and kept, and an empty `by` or `reason` are refused.
    #[test]
    fn frozen_and_flaky_files_are_toml() {
        let f = frozen_rows(
            "# c\n[[row]]\nfile = \"a.rs\"\nby = \"p\"\ntests = [\"x\", \"y\"]\nkeep = [\"z\"]\n\
             [[row]]\nfile = \"b.rs\"\ntests = [\"w\"]\n",
        )
        .ok();
        assert_eq!(
            f,
            Some(vec![
                Frozen {
                    file: "a.rs".into(),
                    tests: vec!["x".into(), "y".into()]
                },
                Frozen {
                    file: "b.rs".into(),
                    tests: vec!["w".into()]
                },
            ])
        );
        assert_eq!(frozen_rows("").ok(), Some(Vec::new()));
        assert!(frozen_rows("[[row]]\nfile = \"a.rs\"\ntypo = 1\n").is_err());
        assert!(
            frozen_rows("[[row]]\nfile = \"a.rs\"\ntests = [\"x\"]\nkeep = [\"x\"]\n").is_err()
        );
        assert!(frozen_rows("[[row]]\nfile = \"a.rs\"\nby = \"\"\n").is_err());
        assert_eq!(
            heads("[[test]]\nname = \"t1\"\nreason = \"r\"\n[[test]]\nname = \"t2\"\n").ok(),
            Some(vec!["t1".to_owned(), "t2".to_owned()])
        );
        assert_eq!(heads("").ok(), Some(Vec::new()));
        assert!(heads("[[test]]\nname = \"t1\"\nreason = \"\"\n").is_err());
    }
}

//! The stage's own tables (`TraceTables`): the three commands that the preset's script runs at its end write
//! `exec-units.tsv`, `compile-units.tsv` and `unit-edges.tsv` into the stage's trace folder; the helper reads them from the
//! host side of the output mount when the recording ends (docs/develop/sleipnir.md, "The reducer"). A missing or unreadable
//! table is a loss of the stage, never a guess. `.d` files are read only from the `DEPFILE` column, never by a glob.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use forseti::recorded::{Loss, LossReason};
use regex::Regex;

use super::reduce::{CompileSpec, Tables};
use crate::linux::jobexec::RecordSpec;

/// The folder under the stage's first output where the tables are written.
pub const DIR: &str = "drgnx-trace";
const CAP: u64 = 64 << 20;

fn lost(path: &Path) -> Loss {
    Loss {
        reason: LossReason::UnreadPath,
        path: Some(path.to_string_lossy().into_owned()),
    }
}

/// `EXE\tUNIT` lines.
pub fn exec_units(text: &str) -> BTreeMap<PathBuf, String> {
    text.lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(e, u)| (PathBuf::from(e), u.to_string()))
        .collect()
}

/// `UNIT\tCOMPILE_HASH` lines.
pub fn unit_edges(text: &str) -> BTreeMap<String, Vec<String>> {
    let mut m: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (u, h) in text.lines().filter_map(|l| l.split_once('\t')) {
        m.entry(u.to_string()).or_default().push(h.to_string());
    }
    m
}

/// One line of `compile-units.tsv`: `HASH\tPACKAGE_DIR\tDEPFILE|-\tBUILD_OUTPUT|-`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompileRow {
    pub hash: String,
    pub package_dir: String,
    pub depfile: Option<String>,
    pub build_output: Option<String>,
}

pub fn compile_rows(text: &str) -> Vec<CompileRow> {
    let opt = |s: Option<&str>| s.filter(|s| *s != "-" && !s.is_empty()).map(String::from);
    text.lines()
        .filter_map(|l| {
            let mut f = l.split('\t');
            Some(CompileRow {
                hash: f.next().filter(|h| !h.is_empty())?.to_string(),
                package_dir: f.next()?.to_string(),
                depfile: opt(f.next()),
                build_output: opt(f.next()),
            })
        })
        .collect()
}

/// The files that a make-style dep file lists after its colon (`target: a b \` and a continuation; `\ ` is a space).
pub fn depfile_paths(text: &str) -> Vec<String> {
    let joined = text.replace("\\\n", " ");
    let mut out = vec![];
    for rule in joined.lines() {
        let Some((_, deps)) = rule.split_once(": ") else {
            continue;
        };
        let mut cur = String::new();
        let mut chars = deps.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\\' if chars.peek() == Some(&' ') => {
                    cur.push(' ');
                    chars.next();
                }
                c if c.is_whitespace() => {
                    if !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                    }
                }
                c => cur.push(c),
            }
        }
        if !cur.is_empty() {
            out.push(cur);
        }
    }
    out
}

/// The tree-relative form of PATH (inside the container) for a tree at TREE; relative paths are PACKAGE's.
fn tree_rel(tree: &Path, package: &str, path: &str) -> Option<String> {
    let p = Path::new(path);
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        Path::new(package).join(p)
    };
    let abs = if abs.is_absolute() {
        abs
    } else {
        tree.join(abs)
    };
    abs.strip_prefix(tree)
        .ok()
        .and_then(|r| r.to_str())
        .map(String::from)
}

/// A dep file's line as a tree-relative path (STUB).
pub fn depfile_rel(tree: &Path, package: &str, path: &str) -> Option<String> {
    tree_rel(tree, package, path)
}

/// A `rerun-if-changed` line as a tree-relative path (STUB).
pub fn rerun_rel(tree: &Path, package: &str, path: &str) -> Option<String> {
    tree_rel(tree, package, path)
}

/// `PATH` lines of `outputs.tsv`: the output files and folders that the build step named (STUB).
pub fn output_paths(_text: &str) -> Vec<PathBuf> {
    vec![]
}

/// The host path of the container path INSIDE, by the longest mapped prefix.
pub fn host_of(maps: &[(PathBuf, PathBuf)], inside: &Path) -> Option<PathBuf> {
    maps.iter()
        .filter(|(i, _)| inside.starts_with(i))
        .max_by_key(|(i, _)| i.components().count())
        .map(|(i, h)| h.join(inside.strip_prefix(i).unwrap_or(Path::new(""))))
}

/// Reads the tables of SPEC. Losses (a table that could not be read) go with them: the caller adds them to the stage.
pub fn load(b: &saman::Blocking, spec: &RecordSpec, tree: &Path) -> (Tables, Vec<Loss>) {
    let mut t = Tables {
        mounts: spec.mounts.clone(),
        trace: spec.trace.tables.clone(),
        ..Tables::default()
    };
    let mut losses = vec![];
    let Some(dir) = &spec.tables_dir else {
        losses.push(lost(Path::new(DIR)));
        return (t, losses);
    };
    let read = |name: &str, losses: &mut Vec<Loss>| {
        let p = dir.join(name);
        eitri::read_string(b, &p, CAP)
            .map_err(|_| losses.push(lost(&p)))
            .ok()
    };
    if let Some(text) = read("exec-units.tsv", &mut losses) {
        t.exec_units = exec_units(&text);
    }
    if let Some(text) = read("unit-edges.tsv", &mut losses) {
        t.edges = unit_edges(&text);
    }
    let rerun = Regex::new(&spec.trace.tables.rerun_if_changed).ok();
    if let Some(text) = read("compile-units.tsv", &mut losses) {
        for row in compile_rows(&text) {
            let mut lines: Vec<String> = vec![];
            let from = |inside: &str, losses: &mut Vec<Loss>| -> Option<String> {
                let host = host_of(&spec.maps, Path::new(inside))?;
                eitri::read_string(b, &host, CAP)
                    .map_err(|_| losses.push(lost(&host)))
                    .ok()
            };
            if let Some(d) = &row.depfile
                && let Some(text) = from(d, &mut losses)
            {
                lines.extend(
                    depfile_paths(&text)
                        .iter()
                        .filter_map(|p| tree_rel(tree, &row.package_dir, p)),
                );
            }
            if let (Some(o), Some(re)) = (&row.build_output, &rerun)
                && let Some(text) = from(o, &mut losses)
            {
                lines.extend(text.lines().filter_map(|l| {
                    let p = re.captures(l)?.get(1)?.as_str();
                    tree_rel(tree, &row.package_dir, p)
                }));
            }
            lines.sort();
            lines.dedup();
            t.compile_units.insert(row.hash, CompileSpec { lines });
        }
    }
    (t, losses)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dep_file_lists_its_files_with_continuations_and_escaped_spaces() {
        let d = "target/x.rlib: src/lib.rs src/a\\ b.rs \\\n  src/c.rs\nsrc/lib.rs:\n";
        assert_eq!(
            depfile_paths(d),
            vec!["src/lib.rs", "src/a b.rs", "src/c.rs"]
        );
    }

    #[test]
    fn the_compile_table_has_four_columns_and_a_dash_is_none() {
        let rows = compile_rows("abc\t/work/p\t/outputs/t/x.d\t-\nbad line\n");
        assert_eq!(
            rows,
            vec![CompileRow {
                hash: "abc".into(),
                package_dir: "/work/p".into(),
                depfile: Some("/outputs/t/x.d".into()),
                build_output: None,
            }]
        );
    }

    #[test]
    fn a_path_outside_the_tree_is_not_a_line() {
        let tree = Path::new("/work");
        assert_eq!(
            tree_rel(tree, "/work/p", "src/a.rs").as_deref(),
            Some("p/src/a.rs")
        );
        assert_eq!(
            tree_rel(tree, "/work/p", "/work/q/b.rs").as_deref(),
            Some("q/b.rs")
        );
        assert_eq!(tree_rel(tree, "/work/p", "/usr/lib/x.rs"), None);
    }

    /// F6: rustc runs in the workspace root, so a member's `.d` lists `crates/x/src/lib.rs`, not `src/lib.rs`: the line
    /// is relative to the tree. (UNVERIFIED against real rustc here: `trace_tables.rs` of vordr runs real cargo.)
    #[test]
    fn a_dep_file_line_relative_to_the_workspace_root_names_the_tracked_file() {
        let tree = Path::new("/work");
        assert_eq!(
            depfile_rel(tree, "crates/x", "crates/x/src/lib.rs").as_deref(),
            Some("crates/x/src/lib.rs")
        );
        assert_eq!(
            depfile_rel(tree, "crates/x", "/work/crates/x/src/a.rs").as_deref(),
            Some("crates/x/src/a.rs")
        );
        assert_eq!(depfile_rel(tree, "crates/x", "/usr/lib/rustlib/x.rs"), None);
    }

    /// F6: a line with `..` (an `include_str!("../Cargo.toml")`, a build script's `rerun-if-changed=../data`) is
    /// normalised; a build script's lines are relative to its package.
    #[test]
    fn a_dot_dot_line_is_normalised() {
        let tree = Path::new("/work");
        assert_eq!(
            depfile_rel(tree, "crates/x", "crates/x/tests/../Cargo.toml").as_deref(),
            Some("crates/x/Cargo.toml")
        );
        assert_eq!(
            rerun_rel(tree, "crates/x", "../y/data.txt").as_deref(),
            Some("crates/y/data.txt")
        );
        assert_eq!(
            rerun_rel(tree, "crates/x", "build.rs").as_deref(),
            Some("crates/x/build.rs")
        );
        // out of the tree by `..`
        assert_eq!(rerun_rel(tree, "crates/x", "../../../outside"), None);
    }

    #[test]
    fn the_outputs_table_lists_paths_and_skips_blank_lines() {
        assert_eq!(
            output_paths(
                "/outputs/target/debug/deps/libfoo-0123456789abcdef.rlib\n\n/outputs/target/debug/.fingerprint/foo-0123456789abcdef\n"
            ),
            vec![
                PathBuf::from("/outputs/target/debug/deps/libfoo-0123456789abcdef.rlib"),
                PathBuf::from("/outputs/target/debug/.fingerprint/foo-0123456789abcdef"),
            ]
        );
    }

    /// B4: a fresh unit's `.d` is in the lower layer of a borrowed target; the upper holds only what the job wrote.
    #[test]
    fn a_dep_file_in_the_lower_layer_is_read() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let (tables, upper, lower) =
                (d.path().join("t"), d.path().join("u"), d.path().join("l"));
            for p in [&tables, &upper, &lower.join("debug/deps")] {
                eitri::fs::create_dir_all(b, p).unwrap();
            }
            eitri::replace_file(b, &tables.join("exec-units.tsv"), b"").unwrap();
            eitri::replace_file(b, &tables.join("unit-edges.tsv"), b"").unwrap();
            eitri::replace_file(
                b,
                &tables.join("compile-units.tsv"),
                b"0123456789abcdef\tcrates/x\t/outputs/target/debug/deps/x-0123456789abcdef.d\t-\n",
            )
            .unwrap();
            eitri::replace_file(
                b,
                &tables.join("outputs.tsv"),
                b"/outputs/target/debug/deps/libx-0123456789abcdef.rlib\n",
            )
            .unwrap();
            eitri::replace_file(
                b,
                &lower.join("debug/deps/x-0123456789abcdef.d"),
                b"x.rlib: crates/x/src/lib.rs\n",
            )
            .unwrap();
            let spec = RecordSpec {
                nonce: 1,
                untraced: None,
                mounts: njosn::MountTable::default(),
                trace: forseti::recorded::TraceSpec::default(),
                tables_dir: Some(tables),
                maps: vec![("/outputs/target".into(), upper)],
                lowers: vec![("/outputs/target".into(), lower)],
            };
            let (t, losses) = load(b, &spec, Path::new("/work"));
            assert!(losses.is_empty(), "{losses:?}");
            assert_eq!(
                t.compile_units["0123456789abcdef"].lines,
                vec!["crates/x/src/lib.rs".to_string()]
            );
            assert!(t.outputs_named.contains(Path::new(
                "/outputs/target/debug/deps/libx-0123456789abcdef.rlib"
            )));
        })
        .unwrap();
    }

    #[test]
    fn a_container_path_maps_to_its_host_path_by_the_longest_prefix() {
        // a mount inside a mount: the inner one decides, whatever the order of the list
        let maps = vec![
            (PathBuf::from("/outputs/target"), PathBuf::from("/h/t")),
            (PathBuf::from("/outputs"), PathBuf::from("/h/o")),
            (PathBuf::from("/work"), PathBuf::from("/h/w")),
        ];
        assert_eq!(
            host_of(&maps, Path::new("/outputs/other/y")),
            Some("/h/o/other/y".into())
        );
        assert_eq!(
            host_of(&maps, Path::new("/outputs/target/debug/x.d")),
            Some("/h/t/debug/x.d".into())
        );
        assert_eq!(host_of(&maps, Path::new("/usr/x")), None);
    }
}

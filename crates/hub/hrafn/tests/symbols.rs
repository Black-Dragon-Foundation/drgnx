//! Definitions by name and a file's outline, in a view (`hrafn::symbols`): the symbol table as agents ask it.
//!
//! test-pattern: pure (D): the store thread answers in order, nothing here has a clock or a timeout.

use hrafn::symbols::{Find, Match, SymbolsError, find, outline, outline_text};
use hrafn::{CodeStore, DoorKind, FileRow, Listed, Scope, TreeId, View, classify, refresh};
use std::collections::HashMap;
use std::io;

const RS: &str = "\
/// Makes a widget.
pub fn make_widget(n: u32) -> Widget {
    Widget { n }
}

pub struct Widget {
    n: u32,
}

impl Widget {
    /// The size.
    pub fn size(&self) -> u32 {
        self.n
    }
}
";

const C: &str = "\
static int
widget_count (void)
{
  return 0;
}
";

const EL: &str = "(defun widget-mode-on ()\n  \"Turn it on.\"\n  1)\n";

const TEST: &str = "fn make_widget_test() {\n    assert!(true);\n}\n";

const BASE: &[(&str, &str)] = &[
    ("src/a.rs", RS),
    ("src/b.c", C),
    ("lisp/c.el", EL),
    ("tests/a_test.rs", TEST),
];

fn listed(path: &str, text: &str) -> Listed {
    let (lang, class) = classify(path, text.as_bytes());
    Listed {
        path: path.into(),
        blob: format!("b-{path}-{}", text.len()),
        class,
        lang,
        generated: false,
        embed: true,
        size: text.len() as u64,
        digest: None,
        parsed: true,
    }
}

async fn index(s: &CodeStore, files: &[(&str, &str)]) {
    let l: Vec<Listed> = files.iter().map(|(p, t)| listed(p, t)).collect();
    let texts: HashMap<String, String> = files
        .iter()
        .map(|(p, t)| (p.to_string(), t.to_string()))
        .collect();
    refresh(
        s,
        &l,
        &hrafn::read_with(move |_, p| {
            texts
                .get(p)
                .map(|t| t.as_bytes().to_vec())
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
        }),
        &[],
    )
    .await
    .unwrap();
}

async fn store() -> (tempfile::TempDir, CodeStore, TreeId) {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::open_store_on(&dir.path().join("code.db"))
        .await
        .unwrap();
    index(&s, BASE).await;
    let t = s
        .tree_open("t", "/w/t", "/g/t", DoorKind::Cli)
        .await
        .unwrap();
    (dir, s, t)
}

/// TREE's version of PATH with TEXT, chunked as tier 1 chunks it.
async fn put(s: &CodeStore, tree: TreeId, path: &str, text: &str) {
    let l = listed(path, text);
    let (l2, bytes) = (l.clone(), text.as_bytes().to_vec());
    let (chunks, symbols) =
        crate::on_class(move |b| hrafn::index::built(b, crate::set(b), &l2, &bytes)).await;
    let row = FileRow {
        path: path.into(),
        blob: Some(l.blob),
        class: l.class.as_str().into(),
        lang: l.lang.as_str().into(),
        generated: false,
        size: text.len() as u64,
        indexed_at: 1,
        parsed: true,
    };
    s.write_file(View::Tree(tree), row, chunks, symbols)
        .await
        .unwrap();
}

fn f(name: &str, mode: Match) -> Find {
    Find {
        name: name.into(),
        mode,
        kinds: vec![],
        glob: None,
        scope: Scope::All,
        k: 20,
    }
}

/// `(path, name)` of each hit.
async fn names(s: &CodeStore, view: View, q: &Find) -> (Match, Vec<(String, String)>) {
    let found = find(s, view, q).await.unwrap();
    (
        found.matched,
        found.hits.into_iter().map(|h| (h.path, h.name)).collect(),
    )
}

fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
    v.iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

/// What is claimed of a path: a view with files says which globs keep none of them, a view with no file claims nothing.
#[test]
fn a_view_with_no_file_yet_claims_nothing_of_a_path() {
    saman::block_on_current(async {
        let globs = || {
            ["src/", "nothing/"]
                .map(|g| hrafn::files::PathGlobs::new(&[g.to_owned()], &[]))
                .to_vec()
        };
        let (_d, s, _t) = store().await;
        let kept = hrafn::held::kept(&s, View::Base, globs()).await.unwrap();
        assert_eq!(kept, [true, false]);
        let dir = tempfile::tempdir().unwrap();
        let empty = crate::open_store_on(dir.path().join("code.db"))
            .await
            .unwrap();
        let kept = hrafn::held::kept(&empty, View::Base, globs())
            .await
            .unwrap();
        assert_eq!(kept, [true, true]);
    })
}

#[test]
fn exact_name_gives_lines_signature_and_doc() {
    saman::block_on_current(async {
        let (_d, s, _t) = store().await;
        let found = find(&s, View::Base, &f("make_widget", Match::Exact))
            .await
            .unwrap();
        assert_eq!(found.matched, Match::Exact);
        assert_eq!(found.hits.len(), 1);
        let h = &found.hits[0];
        assert_eq!(
            (h.path.as_str(), h.kind.as_str(), h.line_start, h.line_end),
            ("src/a.rs", "function", 2, 4)
        );
        assert_eq!(h.sig, "pub fn make_widget(n: u32) -> Widget");
        assert_eq!(h.doc1.as_deref(), Some("Makes a widget."));
        assert_eq!(h.container, None);
    })
}

#[test]
fn auto_falls_through_to_prefix_then_contains() {
    saman::block_on_current(async {
        let (_d, s, _t) = store().await;
        let (m, hits) = names(&s, View::Base, &f("make_wid", Match::Auto)).await;
        assert_eq!(m, Match::Prefix);
        // code before tests
        assert_eq!(
            hits,
            pairs(&[
                ("src/a.rs", "make_widget"),
                ("tests/a_test.rs", "make_widget_test")
            ])
        );
        let (m, hits) = names(&s, View::Base, &f("idget_cou", Match::Auto)).await;
        assert_eq!(m, Match::Contains);
        assert_eq!(hits, pairs(&[("src/b.c", "widget_count")]));
        let (m, hits) = names(&s, View::Base, &f("Widget", Match::Auto)).await;
        assert_eq!(m, Match::Exact);
        // the struct and the impl both carry the name
        assert_eq!(hits.len(), 2, "{hits:?}");
    })
}

#[test]
fn prefix_ignores_case_and_contains_finds_inner_parts() {
    saman::block_on_current(async {
        let (_d, s, _t) = store().await;
        let (_, hits) = names(&s, View::Base, &f("WIDGET", Match::Prefix)).await;
        let got: Vec<&str> = hits.iter().map(|h| h.1.as_str()).collect();
        assert!(
            got.contains(&"widget_count")
                && got.contains(&"widget-mode-on")
                && got.contains(&"Widget"),
            "{got:?}"
        );
        let (_, hits) = names(&s, View::Base, &f("mode", Match::Contains)).await;
        assert_eq!(hits, pairs(&[("lisp/c.el", "widget-mode-on")]));
        // two characters: below the trigram index, still found
        let (_, hits) = names(&s, View::Base, &f("ze", Match::Contains)).await;
        assert_eq!(hits, pairs(&[("src/a.rs", "size")]));
    })
}

#[test]
fn regex_matches_names_and_a_bad_one_is_refused() {
    saman::block_on_current(async {
        let (_d, s, _t) = store().await;
        let (m, mut hits) = names(&s, View::Base, &f("^widget[-_]", Match::Regex)).await;
        hits.sort();
        assert_eq!(m, Match::Regex);
        assert_eq!(
            hits,
            pairs(&[("lisp/c.el", "widget-mode-on"), ("src/b.c", "widget_count")])
        );
        let err = find(&s, View::Base, &f("(", Match::Regex))
            .await
            .unwrap_err();
        assert!(matches!(err, SymbolsError::BadRegex(_)), "{err:?}");
    })
}

#[test]
fn kind_glob_and_scope_filter() {
    saman::block_on_current(async {
        let (_d, s, _t) = store().await;
        let mut q = f("size", Match::Exact);
        q.kinds = vec!["method".into()];
        let found = find(&s, View::Base, &q).await.unwrap();
        assert_eq!(found.hits.len(), 1);
        assert_eq!(found.hits[0].container.as_deref(), Some("Widget"));
        assert_eq!((found.hits[0].line_start, found.hits[0].line_end), (12, 14));
        q.kinds = vec!["function".into()];
        assert!(find(&s, View::Base, &q).await.unwrap().hits.is_empty());

        let mut q = f("widget", Match::Contains);
        q.glob = Some("src/*.c".into());
        assert_eq!(
            names(&s, View::Base, &q).await.1,
            pairs(&[("src/b.c", "widget_count")])
        );

        // several globs in one string, as a query's `include` takes them (a folder as `src,src/`)
        let mut q = f("widget", Match::Contains);
        q.glob = Some("src,src/".into());
        let mut got = names(&s, View::Base, &q).await.1;
        got.sort();
        assert!(
            got.iter().all(|(p, _)| p.starts_with("src/")) && got.len() >= 2,
            "{got:?}"
        );
        q.glob = Some("lisp/c.el, src/*.c".into());
        let mut got = names(&s, View::Base, &q).await.1;
        got.sort();
        assert_eq!(
            got,
            pairs(&[("lisp/c.el", "widget-mode-on"), ("src/b.c", "widget_count")])
        );

        let mut q = f("make_widget", Match::Prefix);
        q.scope = Scope::Tests;
        assert_eq!(
            names(&s, View::Base, &q).await.1,
            pairs(&[("tests/a_test.rs", "make_widget_test")])
        );
        q.k = 1;
        q.scope = Scope::All;
        assert_eq!(
            names(&s, View::Base, &q).await.1,
            pairs(&[("src/a.rs", "make_widget")])
        );
    })
}

#[test]
fn a_signature_runs_to_the_line_with_the_name() {
    saman::block_on_current(async {
        let (_d, s, _t) = store().await;
        let found = find(&s, View::Base, &f("widget_count", Match::Exact))
            .await
            .unwrap();
        assert_eq!(found.hits[0].sig, "static int widget_count (void)");
        let found = find(&s, View::Base, &f("widget-mode-on", Match::Exact))
            .await
            .unwrap();
        assert_eq!(found.hits[0].sig, "(defun widget-mode-on ()");
        assert_eq!(found.hits[0].doc1.as_deref(), Some("Turn it on."));
    })
}

#[test]
fn a_worktree_sees_its_own_definitions_and_not_its_deleted_ones() {
    saman::block_on_current(async {
        let (_d, s, t) = store().await;
        put(&s, t, "src/new.rs", "fn tree_only() {}\n").await;
        s.write_file(
            View::Tree(t),
            FileRow::tombstone("src/a.rs"),
            vec![],
            vec![],
        )
        .await
        .unwrap();
        let only = f("tree_only", Match::Exact);
        assert_eq!(
            names(&s, View::Tree(t), &only).await.1,
            pairs(&[("src/new.rs", "tree_only")])
        );
        assert!(names(&s, View::Base, &only).await.1.is_empty());
        let made = f("make_widget", Match::Exact);
        assert!(names(&s, View::Tree(t), &made).await.1.is_empty());
        assert_eq!(names(&s, View::Base, &made).await.1.len(), 1);
        assert!(matches!(
            outline(&s, View::Tree(t), "src/a.rs").await,
            Err(SymbolsError::NotIndexed)
        ));
        assert_eq!(
            outline(&s, View::Tree(t), "src/new.rs")
                .await
                .unwrap()
                .entries
                .len(),
            1
        );
    })
}

#[test]
fn outline_is_in_file_order_with_nesting() {
    saman::block_on_current(async {
        let (_d, s, _t) = store().await;
        let o = outline(&s, View::Base, "src/a.rs").await.unwrap();
        assert_eq!(o.lang, "rust");
        let got: Vec<(&str, &str, u32, u32, u32)> = o
            .entries
            .iter()
            .map(|e| {
                (
                    e.name.as_str(),
                    e.kind.as_str(),
                    e.line_start,
                    e.line_end,
                    e.depth,
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![
                ("make_widget", "function", 2, 4, 0),
                ("Widget", "struct", 6, 8, 0),
                ("n", "field", 7, 7, 1),
                ("Widget", "impl", 10, 15, 0),
                ("size", "method", 12, 14, 1),
            ]
        );
        assert_eq!(o.entries[4].doc1.as_deref(), Some("The size."));
        assert_eq!(o.entries[4].sig, "pub fn size(&self) -> u32");
        assert!(matches!(
            outline(&s, View::Base, "src/none.rs").await,
            Err(SymbolsError::NotIndexed)
        ));
    })
}

/// An editor's text (unsaved, or never indexed) outlines as the index does the same text: the same entries in the same
/// order and nesting; plain text has none to find.
#[test]
fn a_text_outlines_as_the_indexed_file() {
    saman::block_on_current(async {
        let (_d, s, _t) = store().await;
        let indexed = outline(&s, View::Base, "src/a.rs").await.unwrap();
        let (lang, entries) = crate::on_class(|b| outline_text(b, crate::set(b), "src/a.rs", RS))
            .await
            .expect("rust has definitions");
        assert_eq!((lang.as_str(), &entries), ("rust", &indexed.entries));
        let edited = format!("{RS}\nfn later() {{}}\n");
        let (_, more) =
            crate::on_class(move |b| outline_text(b, crate::set(b), "src/a.rs", &edited))
                .await
                .unwrap();
        assert_eq!(more.len(), entries.len() + 1);
        assert_eq!((more[5].name.as_str(), more[5].depth), ("later", 0));
        assert!(
            crate::on_class(|b| outline_text(b, crate::set(b), "notes.txt", "just words\n"))
                .await
                .is_none()
        );
    })
}

/// A store built before lines and signatures were stored (an older parse) is parsed again by the next tier 1, and
/// every vector stays: the chunks' content keys do not change.
#[test]
fn a_new_parse_version_re_derives_without_re_embedding() {
    saman::block_on_current(async {
        let (_d, s, _t) = store().await;
        let keys = |s: &CodeStore| {
            let s = s.handle().clone();
            async move {
                s.read(|c| {
                    let mut q = c.prepare("select key from chunk order by parse, start")?;
                    let v = q
                        .query_map([], |r| r.get::<_, Vec<u8>>(0))?
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok(v)
                })
                .await
                .unwrap()
            }
        };
        let before = keys(&s).await;
        // an old store's rows, written from outside the hub (the store's own writer never writes these)
        urdr::open_fixture(s.path())
            .unwrap()
            .execute_batch(
                "update symbol set line_start = 0, line_end = 0, sig = '';
                 update meta set value = '0' where key = 'parse_version'",
            )
            .unwrap();
        index(&s, BASE).await;
        assert_eq!(keys(&s).await, before);
        let found = find(&s, View::Base, &f("make_widget", Match::Exact))
            .await
            .unwrap();
        assert_eq!(
            (found.hits[0].line_start, found.hits[0].sig.as_str()),
            (2, "pub fn make_widget(n: u32) -> Widget")
        );
        assert_eq!(
            s.meta_get("parse_version").await.unwrap().as_deref(),
            Some(hrafn::chunk::PARSE_VERSION.to_string().as_str())
        );
    })
}

/// A plan: ATX headings of three levels, and a fenced block whose `#` line is code, not a heading.
const MD: &str = "\
# Plan

Intro.

## Task 1: one

text
```sh
# not a heading
```

### Step a

## Task 23: the real one

more
";

/// `(name, kind, line_start, line_end, depth)` of each entry.
fn shape(entries: &[hrafn::symbols::OutlineEntry]) -> Vec<(&str, &str, u32, u32, u32)> {
    entries
        .iter()
        .map(|e| {
            (
                e.name.as_str(),
                e.kind.as_str(),
                e.line_start,
                e.line_end,
                e.depth,
            )
        })
        .collect()
}

/// A markdown file's outline is its headings: each runs to the next heading of the same or a higher level, nests under
/// the one above it by level, and a `#` line inside a fence is no heading.
#[test]
fn a_markdown_files_outline_is_its_headings() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::open_store_on(&dir.path().join("code.db"))
            .await
            .unwrap();
        index(&s, &[("docs/plan.md", MD)]).await;
        let o = outline(&s, View::Base, "docs/plan.md").await.unwrap();
        assert_eq!(o.lang, "markdown");
        assert_eq!(
            shape(&o.entries),
            vec![
                ("Plan", "heading", 1, 16, 0),
                ("Task 1: one", "heading", 5, 13, 1),
                ("Step a", "heading", 12, 13, 2),
                ("Task 23: the real one", "heading", 14, 16, 1),
            ]
        );
        assert_eq!(o.entries[1].sig, "## Task 1: one");
        // an editor's buffer outlines the same
        let (_, text) = crate::on_class(|b| outline_text(b, crate::set(b), "docs/plan.md", MD))
            .await
            .expect("markdown has headings");
        assert_eq!(text, o.entries);
    })
}

/// A TOML file: root keys, a table with a multi-line string (its `[` line is no table), an array table, a dotted table and a
/// key whose array runs over lines.
const TOML: &str = "\
name = \"x\"
version = \"1\"

[package]
edition = \"2021\"
desc = \"\"\"
multi # [not a table]
\"\"\"

[[bin]]
path = \"a.rs\"

[dependencies.serde]
features = [
  \"derive\",
]
";

/// B1. A TOML file's outline is its tables and keys: a table runs to the line before the next table, a key to the end of
/// its value, and keys nest under their table.
#[test]
fn a_toml_files_outline_is_its_tables_and_keys() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::open_store_on(&dir.path().join("code.db"))
            .await
            .unwrap();
        index(&s, &[("Cargo.toml", TOML)]).await;
        let o = outline(&s, View::Base, "Cargo.toml").await.unwrap();
        assert_eq!(
            shape(&o.entries),
            vec![
                ("name", "key", 1, 1, 0),
                ("version", "key", 2, 2, 0),
                ("package", "table", 4, 8, 0),
                ("edition", "key", 5, 5, 1),
                ("desc", "key", 6, 8, 1),
                ("bin", "table", 10, 11, 0),
                ("path", "key", 11, 11, 1),
                ("dependencies.serde", "table", 13, 16, 0),
                ("features", "key", 14, 16, 1),
            ]
        );
        assert_eq!(o.entries[2].sig, "[package]");
        assert_eq!(o.entries[5].sig, "[[bin]]");
        // an editor's buffer outlines the same
        let (_, text) = crate::on_class(|b| outline_text(b, crate::set(b), "Cargo.toml", TOML))
            .await
            .expect("a TOML file has tables and keys");
        assert_eq!(text, o.entries);
    })
}

/// `symbols` finds a heading by its text: kind `heading`, in the docs scope.
#[test]
fn symbols_finds_a_heading_by_its_text() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::open_store_on(&dir.path().join("code.db"))
            .await
            .unwrap();
        let mut files = BASE.to_vec();
        files.push(("docs/plan.md", MD));
        index(&s, &files).await;
        let mut q = f("Task 23", Match::Prefix);
        q.scope = Scope::Docs;
        let found = find(&s, View::Base, &q).await.unwrap();
        let got: Vec<(&str, &str, &str, u32, u32)> = found
            .hits
            .iter()
            .map(|h| {
                (
                    h.path.as_str(),
                    h.name.as_str(),
                    h.kind.as_str(),
                    h.line_start,
                    h.line_end,
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![("docs/plan.md", "Task 23: the real one", "heading", 14, 16)]
        );
        let mut q = f("Step a", Match::Exact);
        q.kinds = vec!["heading".into()];
        let found = find(&s, View::Base, &q).await.unwrap();
        assert_eq!(found.hits.len(), 1);
        assert_eq!(found.hits[0].container.as_deref(), Some("Task 1: one"));
    })
}

/// A setext heading (a line underlined with `===` or `---`) counts too; a `---` after a blank line is a rule.
#[test]
fn a_setext_heading_counts_too() {
    saman::entry(|b| {
        let text = "Title\n=====\n\nPara.\n\nPart\n----\n\ntext\n\n---\n\nafter the rule\n";
        let (lang, entries) =
            outline_text(b, crate::set(b), "notes.md", text).expect("markdown has headings");
        assert_eq!(lang.as_str(), "markdown");
        assert_eq!(
            shape(&entries),
            vec![
                ("Title", "heading", 1, 13, 0),
                ("Part", "heading", 6, 13, 1),
            ]
        );
    })
    .unwrap();
}

#[cfg(feature = "host")]
mod listed {
    use super::*;
    use hrafn::{Config, GitCli, list};
    use std::path::Path;

    fn git(b: &saman::Blocking, dir: &Path, args: &[&str]) {
        crate::gitfx::git(b, dir, args);
    }

    /// What the file list leaves out (a secret-looking name, the configuration's excludes) has no definitions and no
    /// outline: the tools answer from the index alone.
    #[test]
    fn excluded_files_never_answer() {
        saman::entry(|b2| {
            saman::block_on_current(async {
                let dir = tempfile::tempdir_in(
                    eitri::fs::canonicalize_async(&std::env::temp_dir())
                        .await
                        .unwrap(),
                )
                .unwrap();
                git(b2, dir.path(), &["init", "-q"]);
                eitri::fs::create_dir_async(dir.path().join("src"))
                    .await
                    .unwrap();
                // a name with "secret" in it hides nothing since B1 (decision 3): a file is hidden by a secret's name
                // or by a secret inside it. This one holds a (fake, built here) private key block in a string.
                let leak = format!(
                    "const K: &str = \"-----{} RSA PRIVATE KEY-----\nQUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVowMTIzNDU2Nzg5\n\";\nfn hidden_fn() {{}}\n",
                    "BEGIN"
                );
                for (p, c) in [
                    ("src/x.rs", "fn shown_fn() {}\n"),
                    ("src/leak.rs", leak.as_str()),
                    ("src/skip.rs", "fn skipped_fn() {}\n"),
                ] {
                    eitri::replace_file_async(&dir.path().join(p), c.as_bytes())
                        .await
                        .unwrap();
                }
                git(b2, dir.path(), &["add", "-A"]);
                git(b2, dir.path(), &["commit", "-q", "-m", "one"]);
                let config = Config {
                    user: hrafn::rules::RuleSet {
                        ignore: vec!["src/skip.rs".into()],
                        ..Default::default()
                    },
                    ..Config::default()
                };
                let root = dir.path().to_path_buf();
                let l = crate::on_class(move |b| list(b, &root, &GitCli, &config, &|_, _| true))
                    .await
                    .unwrap();
                let s = crate::open_store_on(&dir.path().join("code.db"))
                    .await
                    .unwrap();
                let root = dir.path().to_path_buf();
                let read = hrafn::read_with(move |b, p| eitri::fs::read(b, root.join(p)));
                refresh(&s, &l, &read, &[]).await.unwrap();
                assert_eq!(
                    names(&s, View::Base, &f("shown_fn", Match::Exact))
                        .await
                        .1
                        .len(),
                    1
                );
                for n in ["hidden_fn", "skipped_fn"] {
                    assert!(
                        names(&s, View::Base, &f(n, Match::Auto)).await.1.is_empty(),
                        "{n}"
                    );
                }
                for p in ["src/leak.rs", "src/skip.rs"] {
                    assert!(matches!(
                        outline(&s, View::Base, p).await,
                        Err(SymbolsError::NotIndexed)
                    ));
                }
            })
        })
        .unwrap();
    }
}

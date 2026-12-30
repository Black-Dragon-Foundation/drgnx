//! References: the names a file uses (calls, types, macros, commands, Lisp atoms), counted per file with their first
//! lines, from the parse the chunker already made; stored per `(path, blob)` like chunks and symbols, so a view sees
//! them through its `file` rows, the sweep and the reset take them with the pair.
//!
//! test-pattern: pure (D): the store thread answers in order, nothing here has a clock or a timeout.

use hrafn::chunk::{BUDGET, Ref, chunk_file_refs};
use hrafn::refs::{RefRow, references};
use hrafn::{Class, CodeStore, DoorKind, FileRow, Lang, Listed, RefIn, View, refresh, reset};
use std::collections::HashMap;

/// PATH's references in LANG, by name.
fn refs(b: &saman::Blocking, path: &str, lang: Lang, text: &str) -> HashMap<String, Ref> {
    let (_, _, refs) = chunk_file_refs(b, crate::set(b), path, lang, false, text, BUDGET);
    refs.into_iter().map(|r| (r.name.clone(), r)).collect()
}

/// The names, sorted.
fn names(r: &HashMap<String, Ref>) -> Vec<&str> {
    let mut v: Vec<&str> = r.keys().map(String::as_str).collect();
    v.sort();
    v
}

#[test]
fn each_language_gives_its_references() {
    saman::entry(|b| {
        let rust = refs(
            b,
            "src/a.rs",
            Lang::RUST,
            "fn a() {\n    bb();\n    s.cee();\n    mac!();\n    f();\n    bb();\n}\n",
        );
        assert_eq!(
            names(&rust),
            ["bb", "cee", "mac"],
            "a one-letter name is dropped"
        );
        assert_eq!((rust["bb"].n, rust["bb"].lines.clone()), (2, vec![2, 6]));
        let c = refs(
            b,
            "a.c",
            Lang::parse("c"),
            "int a(void) {\n  return bee(1) + bee(2);\n}\n",
        );
        assert_eq!(names(&c), ["bee"]);
        assert_eq!(
            (c["bee"].n, c["bee"].lines.clone()),
            (2, vec![2]),
            "one line, counted twice"
        );
        let py = refs(
            b,
            "a.py",
            Lang::parse("python"),
            "def a():\n    bee()\n    x.cee()\n",
        );
        assert_eq!(names(&py), ["bee", "cee"]);
        let js = refs(
            b,
            "a.js",
            Lang::parse("javascript"),
            "function a() {\n  bee();\n  x.cee(1);\n  new Dee();\n}\n",
        );
        assert_eq!(names(&js), ["Dee", "bee", "cee"]);
        let ts = refs(
            b,
            "a.ts",
            Lang::parse("typescript"),
            "function a(x: Foo): void {\n  bee();\n  x.cee(1);\n  new Dee();\n}\n",
        );
        assert_eq!(names(&ts), ["Dee", "Foo", "bee", "cee"]);
        let tsx = refs(
            b,
            "a.tsx",
            Lang::parse("tsx"),
            "const A = () => {\n  bee();\n  return <div />;\n};\n",
        );
        assert_eq!(names(&tsx), ["bee"]);
        let go = refs(
            b,
            "a.go",
            Lang::parse("go"),
            "package p\n\nfunc a() {\n\tbee()\n\tx.Cee()\n}\n",
        );
        assert!(
            go.contains_key("bee") && go.contains_key("Cee"),
            "{:?}",
            names(&go)
        );
        let java = refs(
            b,
            "A.java",
            Lang::parse("java"),
            "class A {\n  void a() {\n    bee(1);\n    new Dee();\n  }\n}\n",
        );
        assert_eq!(names(&java), ["Dee", "bee"]);
        let sh = refs(
            b,
            "a.sh",
            Lang::parse("shell"),
            "a() {\n  grep -q x f\n}\nbee\n",
        );
        assert_eq!(names(&sh), ["bee", "grep"]);
        let el = refs(
            b,
            "a.el",
            Lang::parse("elisp"),
            "(defun my-a (x)\n  (my-b x :key 1)\n  (when t (my-c-d nil)))\n",
        );
        assert_eq!(
            names(&el),
            ["my-a", "my-b", "my-c-d"],
            "every symbol but keywords, t, nil and special forms (the definition's own name too)"
        );
        for (path, lang) in [
            ("a.org", Lang::ORG),
            ("a.md", Lang::MARKDOWN),
            ("a.txt", Lang::TEXT),
        ] {
            assert!(
                refs(b, path, lang, "* bee()\ncall(x)\n").is_empty(),
                "{path}"
            );
        }
    })
    .unwrap();
}

/// A name used on many lines keeps its count and its first 8 lines.
/// Pattern D (h6 T4). Every segment of a Rust path is a use, called or not: `Params::SearchModelDownload` uses both
/// names, in a pattern, an expression and a type position, and `a::b::Gamma` its tail as well as its head.
#[test]
fn every_segment_of_a_rust_path_is_a_use() {
    saman::entry(|b| {
    let rust = refs(b,
        "src/a.rs",
        Lang::RUST,
        "fn a(p: Params) -> u8 {\n    match p {\n        Params::SearchModelDownload => 1,\n        _ => 0,\n    }\n}\n\
         fn b() {\n    let _x = Params::Other;\n    let _y: top::mid::Gamma = make();\n}\n",
    );
    for want in ["Params", "SearchModelDownload", "Other", "Gamma", "make"] {
        assert!(
            rust.contains_key(want),
            "{want} missing: {:?}",
            names(&rust)
        );
    }
    assert_eq!(rust["SearchModelDownload"].lines, vec![3]);
    assert_eq!(rust["Params"].lines, vec![1, 3, 8]);
}).unwrap();
}

#[test]
fn a_reference_keeps_its_first_eight_lines() {
    saman::entry(|b| {
        let mut text = String::from("fn a() {\n");
        for _ in 0..12 {
            text.push_str("    bee();\n");
        }
        text.push_str("}\n");
        let r = refs(b, "src/a.rs", Lang::RUST, &text);
        assert_eq!(r["bee"].n, 12);
        assert_eq!(r["bee"].lines, (2..10).collect::<Vec<u32>>());
    })
    .unwrap();
}

fn row(path: &str, blob: &str) -> FileRow {
    FileRow {
        path: path.into(),
        blob: Some(blob.into()),
        class: "code".into(),
        lang: "rust".into(),
        generated: false,
        size: 1,
        indexed_at: 1,
        parsed: true,
    }
}

fn r(name: &str, n: u32, lines: &[u32]) -> RefIn {
    RefIn {
        name: name.into(),
        n,
        lines: lines.to_vec(),
    }
}

/// `(path, n, lines)` of NAME's references in VIEW.
async fn seen(s: &CodeStore, view: View, name: &str) -> Vec<(String, u32, Vec<u32>)> {
    references(s, view, name)
        .await
        .unwrap()
        .into_iter()
        .map(|RefRow { path, n, lines, .. }| (path, n, lines))
        .collect()
}

#[test]
fn a_view_sees_its_own_references_and_the_sweep_takes_them() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::open_store_on(&dir.path().join("code.db"))
            .await
            .unwrap();
        let t = s
            .tree_open("t", "/w/t", "/g/t", DoorKind::Cli)
            .await
            .unwrap();
        s.write_file_with_refs(
            View::Base,
            row("a.rs", "A"),
            vec![],
            vec![],
            vec![r("bee", 2, &[3, 9])],
        )
        .await
        .unwrap();
        s.write_file_with_refs(
            View::Base,
            row("b.rs", "B"),
            vec![],
            vec![],
            vec![r("bee", 1, &[4])],
        )
        .await
        .unwrap();
        // T changed a.rs (bee three times now) and removed b.rs
        s.write_file_with_refs(
            View::Tree(t),
            row("a.rs", "A2"),
            vec![],
            vec![],
            vec![r("bee", 3, &[1, 2, 3])],
        )
        .await
        .unwrap();
        s.write_file(View::Tree(t), FileRow::tombstone("b.rs"), vec![], vec![])
            .await
            .unwrap();
        assert_eq!(
            seen(&s, View::Base, "bee").await,
            [("a.rs".into(), 2, vec![3, 9]), ("b.rs".into(), 1, vec![4])]
        );
        assert_eq!(
            seen(&s, View::Tree(t), "bee").await,
            [("a.rs".into(), 3, vec![1, 2, 3])]
        );
        // the base lets go of b.rs: its pair is named by nothing, and its references go with it
        s.delete_file("b.rs").await.unwrap();
        let left: i64 = s
            .handle()
            .read(|c| {
                Ok(c.query_row(
                    "select count(*) from ref r
                          where not exists (select 1 from file f where f.parse = r.parse)",
                    [],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(left, 0);
        // the tree's own pair stays while T names it
        s.remove_file(View::Tree(t), "a.rs").await.unwrap();
        assert_eq!(
            seen(&s, View::Tree(t), "bee").await,
            [("a.rs".into(), 2, vec![3, 9])]
        );
    })
}

/// Tier 1 writes a file's references, and the reset clears them with everything else.
#[test]
fn tier1_writes_references_and_the_reset_clears_them() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::open_store_on(&dir.path().join("code.db"))
            .await
            .unwrap();
        let text = "fn a() {\n    bee();\n}\n\nfn bee() {}\n";
        let l = vec![Listed {
            path: "src/a.rs".into(),
            blob: "b1".into(),
            class: Class::Code,
            lang: Lang::RUST,
            generated: false,
            embed: true,
            size: text.len() as u64,
            digest: None,
            parsed: true,
        }];
        let read = hrafn::read_with(move |_, _| Ok(text.as_bytes().to_vec()));
        refresh(&s, &l, &read, &[]).await.unwrap();
        assert_eq!(
            seen(&s, View::Base, "bee").await,
            [("src/a.rs".into(), 1, vec![2])]
        );
        reset(&s).await.unwrap();
        assert!(seen(&s, View::Base, "bee").await.is_empty());
        let rows: i64 = s
            .handle()
            .read(|c| Ok(c.query_row("select count(*) from ref", [], |r| r.get(0))?))
            .await
            .unwrap();
        assert_eq!(rows, 0);
    })
}

/// Tier 1 writes with a large page cache (the name index's inserts land all over it) and gives it back after: the
/// cache size is what it was, and the store keeps no more pages than that.
#[test]
fn tier1_gives_back_its_page_cache() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::open_store_on(&dir.path().join("code.db"))
            .await
            .unwrap();
        let size = |s: &CodeStore| {
            let h = s.handle().clone();
            async move {
                h.read(|c| Ok(c.query_row("pragma cache_size", [], |r| r.get::<_, i64>(0))?))
                    .await
                    .unwrap()
            }
        };
        let before = size(&s).await;
        let text = "fn a() {\n    bee();\n}\n";
        let l = vec![Listed {
            path: "src/a.rs".into(),
            blob: "b1".into(),
            class: Class::Code,
            lang: Lang::RUST,
            generated: false,
            embed: true,
            size: text.len() as u64,
            digest: None,
            parsed: true,
        }];
        let read = hrafn::read_with(move |_, _| Ok(text.as_bytes().to_vec()));
        refresh(&s, &l, &read, &[]).await.unwrap();
        assert_eq!(size(&s).await, before);
    })
}

/// A store stamped with parse 7 holds no references: 7 was also a parse before them (one reverted), so a store from
/// then is parsed again and gains them.
#[test]
fn a_store_from_the_parse_before_references_gains_them() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::open_store_on(&dir.path().join("code.db"))
            .await
            .unwrap();
        let text = "fn a() {\n    bee();\n}\n\nfn bee() {}\n";
        let l = vec![Listed {
            path: "src/a.rs".into(),
            blob: "b1".into(),
            class: Class::Code,
            lang: Lang::RUST,
            generated: false,
            embed: true,
            size: text.len() as u64,
            digest: None,
            parsed: true,
        }];
        let read = hrafn::read_with(move |_, _| Ok(text.as_bytes().to_vec()));
        refresh(&s, &l, &read, &[]).await.unwrap();
        // an old store's rows, written from outside the hub (the store's own writer never writes these)
        urdr::open_fixture(s.path())
            .unwrap()
            .execute_batch(
                "delete from ref;
                 update meta set value = '7' where key = 'parse_version'",
            )
            .unwrap();
        refresh(&s, &l, &read, &[]).await.unwrap();
        assert_eq!(
            seen(&s, View::Base, "bee").await,
            [("src/a.rs".into(), 1, vec![2])]
        );
    })
}

//! C# is a language of its own (language packs Task 10b): `.cs` files are C#; its pack's `chunks.scm` and `tags.scm` give
//! symbols (namespaces, classes, structs, interfaces, enums, records, delegates, methods, constructors, destructors,
//! operators, properties, events), references and chunks; a golden keeps the chunks and their vector keys as designed.
//!
//! test-pattern: pure (D).

use hrafn::chunk::{BUDGET, chunk_file, chunk_file_refs, embed_text_and_key};
use hrafn::{Lang, classify};
use std::fmt::Write;
use std::path::PathBuf;

fn fixture(b: &saman::Blocking, name: &str) -> String {
    eitri::read_string(
        b,
        &PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/langs")
            .join(name),
        4 << 20,
    )
    .unwrap()
}

#[test]
fn cs_files_are_csharp() {
    assert_eq!(classify("A.cs", b"").0, Lang::parse("csharp"));
    assert_eq!(classify("a.csx", b"").0, Lang::TEXT);
    assert_eq!(Lang::parse("csharp").as_str(), "csharp");
    assert_eq!(Lang::parse("csharp"), Lang::parse("csharp"));
}

#[test]
fn csharp_symbols_types_members_and_namespaces() {
    saman::entry(|b| {
        let text = fixture(b, "Cache.cs");
        let (_, symbols) = chunk_file(
            b,
            crate::set(b),
            "Cache.cs",
            Lang::parse("csharp"),
            false,
            &text,
            BUDGET,
        );
        let got: Vec<(String, String)> = symbols
            .iter()
            .map(|s| (s.name.clone(), s.kind.clone()))
            .collect();
        let has = |name: &str, kind: &str| {
            assert!(
                got.iter().any(|(n, k)| n == name && k == kind),
                "{name} {kind} in {got:?}"
            )
        };
        has("Store", "namespace");
        has("Evicted", "delegate");
        has("Policy", "enum");
        has("Cache", "class");
        has("Cache", "constructor");
        has("Cache", "destructor");
        has("Capacity", "property");
        has("OnEvicted", "event");
        has("Get", "method");
        has("Put", "method");
        has("Evict", "method");
        has("==", "operator");
        has("!=", "operator");
        has("Stats", "struct");
        has("ICache", "interface");
        has("Entry", "record");
        has("Describe", "class");
        has("Print", "method");
    })
    .unwrap();
}

#[test]
fn csharp_references_are_calls_constructions_and_bases() {
    saman::entry(|b| {
    let text = "class B : Base, IFoo<int>, System.IDisposable, System.IEquatable<B> {\n  void F() {\n    Bee(1);\n    obj.Cee();\n    Dee<int>(3);\n    var e = new Eff(2);\n    var g = new Gen<int>();\n    var s = new System.Text.StringBuilder();\n    var l = new System.Collections.Generic.List<int>();\n  }\n}\n";
    let (_, _, refs) = chunk_file_refs(b, crate::set(b), "a.cs", Lang::parse("csharp"), false, text, BUDGET);
    let mut names: Vec<&str> = refs.iter().map(|r| r.name.as_str()).collect();
    names.sort();
    assert_eq!(
        names,
        [
            "Base",
            "Bee",
            "Cee",
            "Dee",
            "Eff",
            "Gen",
            "IDisposable",
            "IEquatable",
            "IFoo",
            "List",
            "StringBuilder"
        ]
    );
}).unwrap();
}

#[test]
fn csharp_chunks_and_their_vector_keys_stay_as_designed() {
    saman::entry(|b2| {
        let text = fixture(b2, "Cache.cs");
        let (chunks, symbols) = chunk_file(
            b2,
            crate::set(b2),
            "Cache.cs",
            Lang::parse("csharp"),
            false,
            &text,
            BUDGET,
        );
        let mut out = String::new();
        for c in &chunks {
            let key: String = embed_text_and_key(c)
                .1
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            writeln!(
                out,
                "chunk {} {} {} {} {:?} {} {}",
                c.start, c.end, c.line_start, c.line_end, c.symbol, c.embed, key
            )
            .unwrap();
        }
        for s in &symbols {
            writeln!(
                out,
                "symbol {} {} {} {} {} {} {:?}",
                s.name, s.kind, s.start, s.end, s.chunk, s.definer, s.doc1
            )
            .unwrap();
        }
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/golden/chunks-csharp.golden");
        if !eitri::fs::present(b2, &path) {
            eitri::replace_file(b2, &path, out.as_bytes()).unwrap();
            panic!("chunks-csharp.golden was missing and is written now: read it, then commit it");
        }
        assert_eq!(eitri::read_string(b2, &path, 4 << 20).unwrap(), out);
    })
    .unwrap();
}

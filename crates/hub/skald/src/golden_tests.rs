//! The golden test of the move from Lisp data to TOML: every built-in pack reads the same from its `pack.eld` and its
//! `pack.toml`; and the TOML readers' refusals (a misspelt key, another schema). test-pattern: pure (D): compiled-in
//! texts, no file read.

use crate::lock::{self, Lock, LockGrammar, LockPack};
use crate::manifest::{read, read_eld};

macro_rules! pairs {
    ($($p:literal),* $(,)?) => {
        [$((
            $p,
            include_str!(concat!("../../../../packs/", $p, "/pack.eld")),
            include_str!(concat!("../../../../packs/", $p, "/pack.toml")),
        )),*]
    };
}

const PAIRS: [(&str, &str, &str); 27] = pairs![
    "c",
    "cpp",
    "csharp",
    "css",
    "dart",
    "elixir",
    "go",
    "haskell",
    "html",
    "java",
    "javascript",
    "json",
    "kotlin",
    "lua",
    "php",
    "python",
    "ruby",
    "rust",
    "shell",
    "sql",
    "swift",
    "terraform",
    "toml",
    "tsx",
    "typescript",
    "yaml",
    "zig",
];

#[test]
fn every_builtin_pack_reads_the_same_from_toml() {
    for (name, eld, toml) in PAIRS {
        let old = read_eld(eld.as_bytes()).unwrap_or_else(|e| panic!("{name}: pack.eld: {e}"));
        assert_eq!(read(toml.as_bytes()).ok(), Some(old), "{name}");
    }
    // the fields only some packs carry are in the pairs
    let has = |p: &str, f: &dyn Fn(&crate::Manifest) -> bool| {
        let (_, eld, _) = PAIRS.iter().find(|(n, ..)| *n == p).unwrap();
        f(&read_eld(eld.as_bytes()).unwrap())
    };
    for p in ["kotlin", "swift", "zig"] {
        assert!(
            has(p, &|m| m
                .mode
                .as_ref()
                .is_some_and(|m| !m.indent.is_empty())),
            "{p}"
        );
    }
    assert!(has("java", &|m| m.adapters.iter().any(|a| a
        .install
        .as_ref()
        .is_some_and(|i| !i.parts.is_empty()))));
}

/// A pack author misspells a key: the reader names its path and its line, never a silent default.
#[test]
fn a_misspelt_pack_key_names_its_path_and_line() {
    let (_, _, rust) = PAIRS.iter().find(|(n, ..)| *n == "rust").unwrap();
    let line = rust
        .lines()
        .position(|l| l.starts_with("tree_sha256"))
        .unwrap()
        + 1;
    let e = read(rust.replace("tree_sha256", "tree_sha265").as_bytes())
        .expect_err("a misspelt key is refused");
    assert!(
        e.path
            .as_deref()
            .is_some_and(|p| p.starts_with("grammars[0]")),
        "{e:?}"
    );
    assert!(e.message.contains("tree_sha265"), "{e:?}");
    assert!(e.message.contains(&format!("line {line}")), "{e:?}");
    // another schema, and Lisp, are refused too
    let e = read(rust.replace("schema = 1", "schema = 2").as_bytes()).expect_err("schema 2");
    assert_eq!(e.path.as_deref(), Some("schema"));
    assert!(read(b"(:pack \"x\")").is_err());
}

fn a_lock() -> Lock {
    Lock {
        schema: 1,
        removed_packs: vec!["gone".into()],
        packs: vec![LockPack {
            name: "mylang".into(),
            commit: Some("abc".into()),
            wanted: true,
        }],
        grammars: vec![LockGrammar {
            name: "rust".into(),
            commit: "18b0515f".into(),
            lib_sha256: "aa".into(),
        }],
    }
}

#[test]
fn the_lock_round_trips_through_toml() {
    let text = lock::to_text(&a_lock()).unwrap();
    assert!(text.contains("schema = 1"), "{text}");
    assert_eq!(lock::read(text.as_bytes()).ok(), Some(a_lock()));
    // an empty lock is a lock of no grammars
    assert_eq!(
        lock::read(b"schema = 1\n").ok(),
        Some(Lock {
            schema: 1,
            ..Lock::default()
        })
    );
}

#[test]
fn a_lock_of_another_schema_or_key_is_refused() {
    for (text, why) in [
        ("schema = 2\n", "schema 2"),
        ("schema = 1\npackages = []\n", "packages"),
        ("(:version 1 :grammars nil)", "could not be read"),
    ] {
        let said = lock::read(text.as_bytes())
            .map(|_| String::new())
            .unwrap_or_else(|e| format!("{} {}", e.message(), e.detail().unwrap_or("")));
        assert!(said.contains(why), "{text}: {said}");
    }
}

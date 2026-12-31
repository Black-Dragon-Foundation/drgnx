//! The TOML readers: every built-in pack's `pack.toml` reads, with the fields only some packs carry; and the readers'
//! refusals (a misspelt key, another schema, Lisp). test-pattern: pure (D): compiled-in texts, no file read.

use crate::builtin::{self, FOLDERS};
use crate::lock::{self, Lock, LockGrammar, LockPack};
use crate::manifest::{read, read_extension};

#[test]
fn every_builtin_pack_reads_from_toml() {
    for (name, _) in FOLDERS {
        let m = builtin::get(name).unwrap_or_else(|| panic!("{name}: no manifest"));
        assert_eq!(m.pack, *name);
    }
    // the fields only some packs carry are read
    let has = |p: &str, f: &dyn Fn(&crate::Manifest) -> bool| f(builtin::get(p).unwrap());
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
    let top = builtin::file("rust", "extension.toml").unwrap().as_bytes();
    let rust = builtin::file("rust", "pack.toml").unwrap();
    let read_rust = |part: &str| read_extension(top, part.as_bytes());
    let line = rust
        .lines()
        .position(|l| l.starts_with("tree_sha256"))
        .unwrap()
        + 1;
    let e = read_rust(&rust.replace("tree_sha256", "tree_sha265"))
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
    let e = read_rust(&rust.replace("schema = 1", "schema = 2")).expect_err("schema 2");
    assert_eq!(e.path.as_deref(), Some("schema"));
    assert!(read(b"(:pack \"x\")").is_err());
}

/// A language name has a fixed room: a longer one is refused with its key, and is never cut.
#[test]
fn a_language_name_that_is_too_long_is_refused() {
    let top = builtin::file("rust", "extension.toml").unwrap().as_bytes();
    let rust = builtin::file("rust", "pack.toml").unwrap();
    let long = "x".repeat(crate::manifest::MAX_LANG_NAME + 1);
    let part = rust.replace("lang = \"rust\"", &format!("lang = \"{long}\""));
    assert_ne!(part, rust);
    let e = read_extension(top, part.as_bytes()).expect_err("a long name");
    assert_eq!(e.path.as_deref(), Some("hrafn.lang"), "{e:?}");
}

/// The proof decides who runs outside the sandbox: our own text and what a signed list names, and no foreign
/// extension, also when it names a grammar of ours or a library stands in the grammars folder.
#[test]
fn a_foreign_language_is_known_by_its_proof() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let (release, data, config) = (
            dir.path().join("release"),
            dir.path().join("data"),
            dir.path().join("config"),
        );
        let folder = |at: std::path::PathBuf, id: &str| {
            eitri::fs::create_dir_all(b, &at).unwrap();
            let top = builtin::file("rust", "extension.toml")
                .unwrap()
                .replace("id = \"rust\"", &format!("id = \"{id}\""));
            eitri::fs::write(b, at.join("extension.toml"), top).unwrap();
            let part = builtin::file("rust", "pack.toml").unwrap();
            eitri::fs::write(b, at.join("pack.toml"), part).unwrap();
        };
        let texts = builtin::download_texts(&release);
        for id in ["rust", "go"] {
            folder(texts.join(id), id);
        }
        let entry = |id: &str, hash: &str, address: &str| crate::store::Entry {
            id: id.to_owned(),
            version: "1".to_owned(),
            hash: hash.to_owned(),
            address: address.to_owned(),
            commit: String::new(),
            parsers: Vec::new(),
            endings: Vec::new(),
            previous: None,
        };
        let record = crate::store::Store {
            schema: crate::store::SCHEMA,
            extensions: vec![
                // adopted from the download
                entry("go", "h1", ""),
                // a stranger's files under an id of ours
                entry("rust", "h2", "https://example.invalid/r"),
                entry("zzlisted", "h3", "https://example.invalid/l"),
                entry("zzforeign", "h4", "https://example.invalid/f"),
            ],
            ..Default::default()
        };
        eitri::fs::create_dir_all(b, &config).unwrap();
        crate::store::write(b, &config, &record).unwrap();
        for e in &record.extensions {
            folder(crate::store::folder(&data, &e.id, &e.hash), &e.id);
        }
        // a library in the grammars folder proves nothing
        let lib = crate::registry::lib_path(&data.join("grammars"), "rust", "abc");
        eitri::fs::create_dir_all(b, lib.parent().unwrap()).unwrap();
        eitri::fs::write(b, &lib, "a library").unwrap();
        let list = "schema = 1\nnumber = 1\ndate = \"2026-12-31\"\n\
                    [[extension]]\nid = \"zzlisted\"\nhash = \"h3\"\n\
                    [[extension]]\nid = \"zzforeign\"\nhash = \"other\"\n";
        eitri::fs::write(b, release.join(crate::store::LIST), list).unwrap();
        let signature = crate::signature::testkey::sign(list.as_bytes());
        eitri::fs::write(b, release.join(crate::store::SIGNATURE), signature).unwrap();
        let keys = [crate::signature::testkey::key()];
        let set = builtin::read_set_signed(b, &data, &config, Some(&release), &keys);
        for (id, here) in [
            ("go", true),
            ("zzlisted", true),
            ("rust", false),
            ("zzforeign", false),
        ] {
            assert!(set.get(id).is_some(), "{id} is read");
            assert_eq!(set.runs_here(id), here, "{id}");
        }
    })
    .unwrap();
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

//! The built-in packs in `packs/` (language packs Task 2b): each passes the schema rules, names its own folder, and
//! together they claim no extension, grammar or mode twice. Their pins are the Emacs modes' (pin test: test/unit).

use std::collections::HashMap;
use std::path::PathBuf;

use skald::{Claims, Manifest, Source, check_dir};

fn packs_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../packs")
}

fn all(b2: &saman::Blocking) -> Vec<(String, Manifest)> {
    let mut out = Vec::new();
    for e in eitri::fs::read_dir(b2, packs_dir()).expect("packs/ exists") {
        let e = e.unwrap();
        if !e.file_type().unwrap().is_dir() {
            continue;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        let r = check_dir(b2, &e.path(), Source::Builtin, &Claims::default());
        assert!(r.problems.is_empty(), "{name}: {:?}", r.problems);
        out.push((name, r.manifest.expect("reads")));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

#[test]
fn every_server_of_our_packs_says_its_ready_rule_its_memory_and_what_project_code_it_runs() {
    saman::entry(|b| {
        let packs = all(b);
        let mut servers = 0;
        for (name, m) in &packs {
            for s in &m.servers {
                servers += 1;
                let at = format!("{name}: {}", s.id);
                assert!(s.ready.is_some(), "{at}: ready");
                assert!(s.memory.is_some(), "{at}: memory");
                assert!(s.project_code.is_some(), "{at}: project_code");
                for language in &s.languages {
                    assert!(packs.iter().any(|(n, _)| n == language), "{at}: {language}");
                }
            }
        }
        assert!(servers >= 13, "{servers} servers");
    })
    .unwrap();
}

/// The .rs files under DIR that are not tests.
fn sources(b: &saman::Blocking, dir: &std::path::Path, out: &mut Vec<PathBuf>) {
    for e in eitri::fs::read_dir(b, dir).expect("a folder of crates/") {
        let e = e.unwrap();
        let name = e.file_name().to_string_lossy().into_owned();
        if e.file_type().unwrap().is_dir() {
            // the debugger starts its own server
            if name != "target" && name != "tests" && name != "skyggna" {
                sources(b, &e.path(), out);
            }
        } else if name.ends_with(".rs") && !name.starts_with("test") && !name.ends_with("tests.rs")
        {
            out.push(e.path());
        }
    }
}

#[test]
fn no_crate_names_a_server() {
    saman::entry(|b| {
        let ids: Vec<String> = all(b)
            .iter()
            .flat_map(|(_, m)| m.servers.iter().map(|s| format!("\"{}\"", s.id)))
            .collect();
        let mut files = Vec::new();
        sources(
            b,
            &PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."),
            &mut files,
        );
        assert!(files.len() > 500, "{} files", files.len());
        let named: Vec<String> = files
            .iter()
            .flat_map(|path| {
                let text = eitri::fs::read_to_string(b, path).expect("a source file");
                ids.iter()
                    .filter(|id| text.contains(id.as_str()))
                    .map(|id| format!("{}: {id}", path.display()))
                    .collect::<Vec<_>>()
            })
            .collect();
        assert!(named.is_empty(), "{named:#?}");
    })
    .unwrap();
}

#[test]
fn every_builtin_pack_passes_and_is_named_for_its_folder() {
    saman::entry(|b| {
        let packs = all(b);
        assert!(packs.len() >= 26, "{} packs", packs.len());
        for (folder, m) in &packs {
            assert_eq!(&m.pack, folder);
        }
    })
    .unwrap();
}

/// The stage `packs-check` builds each pinned grammar of a pack, compiles the pack's queries against it and parses
/// broken, cut and hostile text with it (`packs check`). It says nothing of a pack that has no grammar of its own: its
/// queries are then compiled nowhere. So each pack pins one, and the ones that need none have no query.
#[test]
fn every_pack_has_a_grammar_that_the_packs_check_builds() {
    // plain text with a name: no colours, no grammar
    const NO_GRAMMAR: [&str; 1] = ["tsv"];
    saman::entry(|b| {
        for (name, m) in all(b) {
            let pinned = skald::builtin::units_of(&m).len();
            if !NO_GRAMMAR.contains(&name.as_str()) {
                assert!(pinned > 0, "{name}: no grammar is built for it");
                continue;
            }
            let queries = packs_dir().join(&name).join("queries");
            assert!(
                pinned == 0 && !eitri::fs::present(b, &queries),
                "{name}: it is not a pack without a grammar and queries"
            );
        }
    })
    .unwrap();
}

#[test]
fn the_languages_of_today_are_all_there() {
    saman::entry(|b| {
        let names: Vec<String> = all(b).into_iter().map(|p| p.0).collect();
        // the 17 grammar languages (bash is the shell pack's grammar), and the two format-only ones
        for want in [
            "python",
            "javascript",
            "typescript",
            "tsx",
            "go",
            "rust",
            "java",
            "c",
            "cpp",
            "shell",
            "ruby",
            "lua",
            "html",
            "css",
            "json",
            "yaml",
            "toml",
            "terraform",
            "dart",
        ] {
            assert!(names.iter().any(|n| n == want), "no {want} pack");
        }
    })
    .unwrap();
}

#[test]
fn no_extension_grammar_or_mode_is_claimed_twice() {
    saman::entry(|b| {
        let (mut ext, mut gram, mut modes): (
            HashMap<String, String>,
            HashMap<String, String>,
            HashMap<String, String>,
        ) = Default::default();
        for (name, m) in all(b) {
            for e in &m.files.extensions {
                if let Some(o) = ext.insert(e.clone(), name.clone()) {
                    panic!(".{e} is claimed by {o} and {name}");
                }
            }
            for g in m.grammars.iter().filter(|g| g.from_pack.is_none()) {
                if let Some(o) = gram.insert(g.name.clone(), name.clone()) {
                    panic!("the {} grammar is pinned by {o} and {name}", g.name);
                }
            }
            for mode in m
                .mode
                .iter()
                .flat_map(|m| m.ts.iter().chain(m.classic.iter()))
            {
                if let Some(o) = modes.insert(mode.clone(), name.clone()) {
                    panic!("{mode} is named by {o} and {name}");
                }
            }
        }
    })
    .unwrap();
}

#[test]
fn the_languages_hrafn_stores_today_keep_their_names_and_files() {
    saman::entry(|b| {
        // hrafn::files::lang_of (Task 5 moves it onto these packs): extension -> stored language name
        let want = [
            ("rs", "rust"),
            ("c", "c"),
            ("h", "c"),
            ("sh", "shell"),
            ("bash", "shell"),
            ("zsh", "shell"),
            ("py", "python"),
            ("pyi", "python"),
            ("js", "javascript"),
            ("mjs", "javascript"),
            ("cjs", "javascript"),
            ("jsx", "javascript"),
            ("ts", "typescript"),
            ("mts", "typescript"),
            ("cts", "typescript"),
            ("tsx", "tsx"),
            ("go", "go"),
            ("java", "java"),
        ];
        let packs = all(b);
        for (ext, lang) in want {
            let owner = packs
                .iter()
                .find(|(_, m)| m.files.extensions.iter().any(|e| e == ext));
            let owner = owner.unwrap_or_else(|| panic!("no pack owns .{ext}"));
            assert_eq!(
                owner.1.hrafn.as_ref().map(|h| h.lang.as_str()),
                Some(lang),
                ".{ext}"
            );
        }
    })
    .unwrap();
}

#[test]
fn a_file_with_no_ending_finds_its_pack() {
    for (name, pack) in [
        ("Dockerfile", "dockerfile"),
        ("Containerfile", "dockerfile"),
        ("a.Dockerfile", "dockerfile"),
        ("Cargo.lock", "toml"),
        ("Pipfile", "toml"),
        ("composer.lock", "json"),
        (".babelrc", "json"),
        (".clang-format", "yaml"),
        ("log.jsonl", "json"),
        ("notes.mkd", "markdown"),
    ] {
        assert_eq!(
            skald::builtin::language_of(std::path::Path::new(name)),
            Some(pack),
            "{name}"
        );
    }
    assert_eq!(
        skald::builtin::language_of(std::path::Path::new("a.lock")),
        None
    );
}

#[test]
fn a_name_before_the_first_dot_finds_its_pack_after_the_extension() {
    for (name, pack) in [
        ("Dockerfile.dev", Some("dockerfile")),
        ("Containerfile.test.arm64", Some("dockerfile")),
        // the ending of a pack wins
        ("Dockerfile.md", Some("markdown")),
        ("Pipfile.lock", Some("json")),
        (".dockerfile.swp", None),
    ] {
        assert_eq!(
            skald::builtin::language_of(std::path::Path::new(name)),
            pack,
            "{name}"
        );
    }
}

#[test]
fn the_markdown_pack_has_no_search_section() {
    // search reads Markdown with a chunker of its own
    let m = skald::builtin::get("markdown").expect("the markdown pack");
    assert!(m.hrafn.is_none());
}

#[test]
fn only_go_rust_terraform_and_dart_format_every_project() {
    saman::entry(|b| {
        let standard: Vec<String> = all(b)
            .into_iter()
            .filter(|p| p.1.format.as_ref().is_some_and(|f| f.standard))
            .map(|p| p.0)
            .collect();
        assert_eq!(
            standard,
            ["dart", "elixir", "go", "rust", "terraform", "zig"]
        );
    })
    .unwrap();
}

#[test]
fn the_php_pack_names_the_grammars_its_mode_needs_and_owns_only_its_own() {
    saman::entry(|b| {
        let packs = all(b);
        let php = &packs.iter().find(|p| p.0 == "php").unwrap().1;
        let names: Vec<(String, Option<String>)> = php
            .grammars
            .iter()
            .map(|g| (g.name.clone(), g.from_pack.clone()))
            .collect();
        for (need, owner) in [
            ("html", "html"),
            ("javascript", "javascript"),
            ("css", "css"),
        ] {
            assert!(
                names.contains(&(need.into(), Some(owner.into()))),
                "{need}: {names:?}"
            );
        }
        // every referenced grammar exists in the pack it names
        for (_, m) in &packs {
            for g in m
                .grammars
                .iter()
                .filter_map(|g| g.from_pack.as_ref().map(|p| (g, p)))
            {
                let owner = &packs
                    .iter()
                    .find(|p| &p.0 == g.1)
                    .unwrap_or_else(|| panic!("no pack {}", g.1))
                    .1;
                assert!(
                    owner
                        .grammars
                        .iter()
                        .any(|o| o.name == g.0.name && o.from_pack.is_none()),
                    "{} is not owned by {}",
                    g.0.name,
                    g.1
                );
            }
        }
    })
    .unwrap();
}

#[test]
fn the_compiled_in_manifests_are_the_packs_folder() {
    saman::entry(|b| {
        let mut folders: Vec<String> = eitri::fs::read_dir(b, packs_dir())
            .unwrap()
            .flatten()
            .filter(|e| e.file_type().unwrap().is_dir())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        folders.sort();
        let compiled: Vec<&str> = skald::builtin::FOLDERS.iter().map(|s| s.0).collect();
        assert_eq!(compiled, folders);
        for (name, files) in skald::builtin::FOLDERS {
            // every file that a reader of drgnx may ask for: the two manifests and each query
            let queries = eitri::fs::read_dir(b, packs_dir().join(name).join("queries"));
            let mut want = vec!["extension.toml".to_owned(), "pack.toml".to_owned()];
            for e in queries.into_iter().flatten().flatten() {
                let file = e.file_name().to_string_lossy().into_owned();
                if file.ends_with(".scm") {
                    want.push(format!("queries/{file}"));
                }
            }
            let helpers = eitri::fs::read_dir(b, packs_dir().join(name).join("helpers"));
            for e in helpers.into_iter().flatten().flatten() {
                want.push(format!("helpers/{}", e.file_name().to_string_lossy()));
            }
            want.sort();
            let mut got: Vec<String> = files.iter().map(|f| f.0.to_owned()).collect();
            got.sort();
            assert_eq!(got, want, "{name}");
            assert_eq!(skald::builtin::get(name).unwrap().pack, *name);
        }
    })
    .unwrap();
}

// Proves: no key of an extension stands in two of its files, and a part that says one again is refused.
#[test]
fn each_key_has_one_owner() {
    saman::entry(|b| {
        for (name, _) in all(b) {
            let read = |file: &str| {
                let path = packs_dir().join(&name).join(file);
                eitri::read_string(b, &path, 1 << 24).unwrap()
            };
            let top: toml::Table = toml::from_str(&read("extension.toml")).unwrap();
            let part: toml::Table = toml::from_str(&read("pack.toml")).unwrap();
            assert_eq!(
                top["parts"]["language"].as_str(),
                Some("pack.toml"),
                "{name}"
            );
            let twice: Vec<&String> = part
                .keys()
                .filter(|k| *k != "schema" && (*k == "pack" || top.contains_key(*k)))
                .collect();
            assert_eq!(twice, Vec::<&String>::new(), "{name}");
        }
        let top = "schema = 1\nid = \"x\"\nname = \"X\"\nversion = \"1\"\nlicense = \"MIT\"\n[parts]\n\
                   language = \"pack.toml\"\n";
        let part = "schema = 1\nsummary = \"x\"\nversion = \"2\"\n";
        let e = skald::read_extension(top.as_bytes(), part.as_bytes()).unwrap_err();
        assert_eq!(e.path.as_deref(), Some("version"), "{e}");
    })
    .unwrap();
}

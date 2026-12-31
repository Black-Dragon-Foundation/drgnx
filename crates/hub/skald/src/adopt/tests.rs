use super::*;
use std::path::PathBuf;

/// A release folder, a config and a data folder under ROOT.
fn places(root: &Path) -> (PathBuf, PathBuf, PathBuf) {
    (root.join("release"), root.join("config"), root.join("data"))
}

/// The languages that a release had in its binary (xtask/runner-bundle.sh copies these).
const HAD: [&str; 30] = [
    "c",
    "cpp",
    "csharp",
    "css",
    "dart",
    "dockerfile",
    "elisp",
    "elixir",
    "go",
    "haskell",
    "html",
    "java",
    "javascript",
    "json",
    "kotlin",
    "lua",
    "markdown",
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

/// The release with the texts of those, as they are.
fn release(b: &saman::Blocking, at: &Path) {
    for (name, folder) in crate::builtin::FOLDERS
        .iter()
        .filter(|(name, _)| HAD.contains(name))
    {
        for (file, text) in *folder {
            let path = at.join(TEXTS).join(name).join(file);
            eitri::fs::create_dir_all(b, path.parent().unwrap()).unwrap();
            eitri::fs::write(b, path, text).unwrap();
        }
    }
}

fn old_lock(b: &saman::Blocking, config: &Path, rest: &str) {
    eitri::fs::create_dir_all(b, config).unwrap();
    eitri::fs::write(b, config.join(lock::FILE), format!("schema = 1\n{rest}")).unwrap();
}

#[test]
fn each_of_30_languages_keeps_its_server_and_adapter() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (from, config, data) = places(root.path());
        release(b, &from);
        old_lock(b, &config, "");
        compare(b, &data, &config, &from).unwrap();
        let record = store::read(b, &config).unwrap();
        let installed = store::installed(b, &data, &record);
        assert_eq!(installed.len(), HAD.len());
        let had = crate::builtin::manifests()
            .iter()
            .filter(|m| HAD.contains(&m.pack.as_str()));
        for built_in in had {
            let now = installed.iter().find(|i| i.manifest.pack == built_in.pack);
            let now = &now
                .unwrap_or_else(|| panic!("{} is lost", built_in.pack))
                .manifest;
            assert_eq!(now.servers, built_in.servers, "{}", built_in.pack);
            assert_eq!(now.adapters, built_in.adapters, "{}", built_in.pack);
        }
    })
    .unwrap();
}

/// The trial of an update, with a made-up install of 30 languages: after it the user changes one and removes one. The
/// next comparison leaves the 28 others as they were, keeps the change and does not bring the removed one back.
#[test]
fn an_update_keeps_what_the_user_changed_and_removed() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (from, config, data) = places(root.path());
        release(b, &from);
        let rows: String = HAD
            .iter()
            .map(|n| format!("[[packs]]\nname = \"{n}\"\nwanted = true\n"))
            .collect();
        old_lock(b, &config, &rows);
        compare(b, &data, &config, &from).unwrap();
        let mut record = store::read(b, &config).unwrap();
        assert_eq!(record.extensions.len(), HAD.len());
        let mut changed = record.get("rust").unwrap().clone();
        changed.endings = vec!["rsx".to_owned()];
        record.put(changed.clone());
        record.remove("lua");
        store::write(b, &config, &record).unwrap();
        // the older release writes its lock again, so the next start of the newer one compares
        let more = "[[grammars]]\nname = \"c\"\ncommit = \"0\"\nlib_sha256 = \"0\"\n";
        old_lock(b, &config, &format!("{rows}{more}"));
        compare(b, &data, &config, &from).unwrap();
        let after = store::read(b, &config).unwrap();
        assert_eq!(after.get("rust"), Some(&changed));
        assert_eq!(after.get("lua"), None);
        assert_eq!(after.extensions.len(), HAD.len() - 1);
        for id in HAD.iter().filter(|id| !matches!(**id, "rust" | "lua")) {
            assert_eq!(after.get(id), record.get(id), "{id}");
        }
    })
    .unwrap();
}

/// The parsers of the installed release: (grammar, commit).
fn c78() -> Vec<(&'static str, &'static str)> {
    include_str!("../../../../../etc/parsers-c78")
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split_once(' '))
        .collect()
}

/// Catches: an update from the installed release that leaves one of its languages with no parser, with no network.
#[test]
fn an_update_from_c78_keeps_a_parser_for_each_of_the_30_languages() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (from, config, data) = places(root.path());
        release(b, &from);
        let put = |at: &Path, name: &str, commit: &str| {
            let lib = registry::lib_path(at, name, commit);
            eitri::fs::create_dir_all(b, lib.parent().unwrap()).unwrap();
            eitri::fs::write(b, lib, name.as_bytes()).unwrap();
        };
        // the store as that release leaves it: its lock and its libraries
        let mut rows = String::new();
        for (name, commit) in c78() {
            put(&data.join("grammars"), name, commit);
            let sha256 = job::sha256(name.as_bytes());
            rows.push_str(&format!(
                "[[grammars]]\nname = \"{name}\"\ncommit = \"{commit}\"\nlib_sha256 = \"{sha256}\"\n"
            ));
        }
        old_lock(b, &config, &rows);
        // the pins of today, and the download's parsers for the ones that moved
        let now: Vec<(String, String)> = crate::builtin::manifests()
            .iter()
            .filter(|m| HAD.contains(&m.pack.as_str()))
            .flat_map(|m| &m.grammars)
            .filter(|g| g.from_pack.is_none())
            .filter_map(|g| Some((g.name.clone(), g.commit.clone()?)))
            .filter(|(name, _)| c78().iter().any(|(old, _)| old == name))
            .collect();
        for (name, commit) in &now {
            if !c78().contains(&(name.as_str(), commit.as_str())) {
                put(&from.join(PARSERS), name, commit);
            }
        }
        compare(b, &data, &config, &from).unwrap();
        let record = store::read(b, &config).unwrap();
        for (name, commit) in &now {
            let has = record
                .extensions
                .iter()
                .flat_map(|e| &e.parsers)
                .any(|p| p.name == *name && p.commit == *commit);
            assert!(has, "{name} at {commit} has no parser");
        }
    })
    .unwrap();
}

/// Catches: an extension that came from an address takes the parser of the older release, and so its queries run in
/// the editor on a parser of `<data>/grammars`.
#[test]
fn an_extension_from_an_address_takes_no_parser_of_the_older_release() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (from, config, data) = places(root.path());
        release(b, &from);
        let (name, commit) = c78().into_iter().find(|(n, _)| *n == "rust").unwrap();
        let lib = registry::lib_path(&data.join("grammars"), name, commit);
        eitri::fs::create_dir_all(b, lib.parent().unwrap()).unwrap();
        eitri::fs::write(b, &lib, name.as_bytes()).unwrap();
        let sha256 = job::sha256(name.as_bytes());
        let row = format!(
            "[[grammars]]\nname = \"{name}\"\ncommit = \"{commit}\"\nlib_sha256 = \"{sha256}\"\n"
        );
        old_lock(b, &config, &row);
        // an installed extension whose id and grammar are those of ours
        let at = store::folder(&data, "rust", "h1");
        eitri::fs::create_dir_all(b, &at).unwrap();
        let extension = "schema = 1\nid = \"rust\"\nname = \"r\"\nversion = \"1\"\nlicense = \"MIT\"\n\
                         [parts]\nlanguage = \"pack.toml\"\n";
        eitri::fs::write(b, at.join("extension.toml"), extension).unwrap();
        let pack = format!(
            "schema = 1\nsummary = \"s\"\n[files]\nextensions = [\"m1\"]\n[[grammars]]\nname = \"{name}\"\n\
             repo = \"https://example.org/theirs\"\ncommit = \"{commit}\"\ntree_sha256 = \"{}\"\n",
            "0".repeat(64)
        );
        eitri::fs::write(b, at.join("pack.toml"), pack).unwrap();
        let taken = |address: &str| {
            let mut record = store::read(b, &config).unwrap();
            record.put(store::Entry {
                id: "rust".to_owned(),
                version: "1".to_owned(),
                hash: "h1".to_owned(),
                address: address.to_owned(),
                commit: String::new(),
                parsers: Vec::new(),
                endings: Vec::new(),
                previous: None,
            });
            record.old_lock = None;
            store::write(b, &config, &record).unwrap();
            compare(b, &data, &config, &from).unwrap();
            let record = store::read(b, &config).unwrap();
            !record.get("rust").unwrap().parsers.is_empty()
        };
        assert!(!taken("https://example.org/theirs"));
        // the same files with no address are a language of the older release: the test sees what it looks for
        assert!(taken(""));
    })
    .unwrap();
}

#[test]
fn a_fresh_install_takes_the_languages_of_the_download() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (from, config, data) = places(root.path());
        release(b, &from);
        assert_eq!(compare(b, &data, &config, &from).unwrap().len(), HAD.len());
        let record = store::read(b, &config).unwrap();
        assert_eq!(record.extensions.len(), HAD.len());
        assert!(record.extensions.iter().all(|e| e.parsers.is_empty()));
        // a removal stays at the next start
        let mut record = record;
        record.remove("lua");
        store::write(b, &config, &record).unwrap();
        assert!(compare(b, &data, &config, &from).unwrap().is_empty());
        assert!(store::read(b, &config).unwrap().get("lua").is_none());
    })
    .unwrap();
}

/// An install of the 30 gets the other languages of the download too: in the record, with no parser, "available" by
/// its lock, which stays as it was.
#[test]
fn the_new_languages_of_an_update_are_only_available() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (from, config, data) = places(root.path());
        for (name, folder) in crate::builtin::FOLDERS {
            for (file, text) in *folder {
                let path = from.join(TEXTS).join(name).join(file);
                eitri::fs::create_dir_all(b, path.parent().unwrap()).unwrap();
                eitri::fs::write(b, path, text).unwrap();
            }
        }
        let rows: String = HAD
            .iter()
            .map(|n| format!("[[packs]]\nname = \"{n}\"\nwanted = true\n"))
            .collect();
        old_lock(b, &config, &rows);
        let before = eitri::fs::read_to_string(b, config.join(lock::FILE)).unwrap();
        compare(b, &data, &config, &from).unwrap();
        let record = store::read(b, &config).unwrap();
        let now = eitri::fs::read_to_string(b, config.join(lock::FILE)).unwrap();
        assert_eq!(now, before);
        assert!(!eitri::fs::exists(b, data.join("grammars")).unwrap());
        let held = lock::read(now.as_bytes()).unwrap();
        let new: Vec<&str> = crate::builtin::FOLDERS
            .iter()
            .map(|f| f.0)
            .filter(|n| !HAD.contains(n))
            .collect();
        assert!(!new.is_empty());
        for id in new {
            assert!(record.get(id).unwrap().parsers.is_empty(), "{id}");
            let state = crate::operate::shipped_state(&held, id);
            // a folder with no grammar has nothing to build: its name, endings and icon are there at once
            let bare = crate::builtin::units(id).unwrap_or_default().is_empty();
            let absent = matches!(state, crate::state::State::Absent);
            assert_eq!(absent, !bare, "{id}");
        }
    })
    .unwrap();
}

/// What a release build reads its languages from: the download's texts before the first comparison, then the record.
#[test]
fn the_languages_come_from_the_download_then_from_the_record() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (from, config, data) = places(root.path());
        release(b, &from);
        let read = || {
            crate::builtin::read_set(b, &data, &config, Some(&from))
                .manifests()
                .to_vec()
        };
        let names = |m: Vec<crate::manifest::Manifest>| -> Vec<String> {
            m.into_iter().map(|m| m.pack).collect()
        };
        assert_eq!(names(read()), HAD);
        old_lock(b, &config, "removed_packs = [\"lua\"]\n");
        assert_eq!(read().len(), HAD.len() - 1);
        compare(b, &data, &config, &from).unwrap();
        let mut record = store::read(b, &config).unwrap();
        record.remove("go");
        store::write(b, &config, &record).unwrap();
        let now = names(read());
        assert_eq!(now.len(), HAD.len() - 2);
        assert!(!now.iter().any(|n| n == "lua" || n == "go"));
        assert!(
            crate::builtin::read_set(b, &data, &config, None)
                .manifests()
                .is_empty()
        );
    })
    .unwrap();
}

#[test]
fn a_newer_text_reaches_only_a_language_the_user_did_not_change() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (from, config, data) = places(root.path());
        release(b, &from);
        compare(b, &data, &config, &from).unwrap();
        let first = store::read(b, &config).unwrap();
        let query = |dir: &Path| dir.join("queries").join("highlights.scm");
        let own = query(&store::folder(&data, "go", &first.get("go").unwrap().hash));
        eitri::fs::write(b, &own, "; the user's").unwrap();
        for id in ["go", "rust"] {
            let at = query(&from.join(TEXTS).join(id));
            eitri::fs::write(b, &at, "; newer").unwrap();
        }
        let changed = compare(b, &data, &config, &from).unwrap();
        assert_eq!(changed, BTreeSet::from(["rust".to_owned()]));
        let now = store::read(b, &config).unwrap();
        assert_eq!(now.get("go"), first.get("go"));
        assert_eq!(eitri::fs::read_to_string(b, &own).unwrap(), "; the user's");
        let rust = now.get("rust").unwrap();
        let text = query(&store::folder(&data, "rust", &rust.hash));
        assert_eq!(eitri::fs::read_to_string(b, text).unwrap(), "; newer");
        assert_eq!(
            rust.previous.as_ref().map(|p| &p.hash),
            first.get("rust").map(|e| &e.hash)
        );
    })
    .unwrap();
}

#[test]
fn the_way_back_keeps_every_language() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (from, config, data) = places(root.path());
        release(b, &from);
        old_lock(b, &config, "");
        compare(b, &data, &config, &from).unwrap();
        let first = store::read(b, &config).unwrap();
        // the older release changed nothing: the next start of the newer one does nothing
        assert!(compare(b, &data, &config, &from).unwrap().is_empty());
        assert_eq!(store::read(b, &config).unwrap(), first);
        // the older release removed one
        old_lock(b, &config, "removed_packs = [\"yaml\"]\n");
        let changed = compare(b, &data, &config, &from).unwrap();
        assert_eq!(changed, BTreeSet::from(["yaml".to_owned()]));
        let record = store::read(b, &config).unwrap();
        assert!(record.get("yaml").is_none());
        assert_eq!(record.extensions.len(), first.extensions.len() - 1);
    })
    .unwrap();
}

#[test]
fn a_language_added_in_the_old_release_comes_over() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (from, config, data) = places(root.path());
        release(b, &from);
        old_lock(b, &config, "");
        compare(b, &data, &config, &from).unwrap();
        // removed in the newer release: it stays away while the older one says nothing new of it
        let mut record = store::read(b, &config).unwrap();
        record.remove("lua");
        store::write(b, &config, &record).unwrap();
        old_lock(b, &config, "removed_packs = [\"yaml\"]\n");
        compare(b, &data, &config, &from).unwrap();
        assert!(store::read(b, &config).unwrap().get("lua").is_none());
        old_lock(b, &config, "[[packs]]\nname = \"lua\"\nwanted = true\n");
        compare(b, &data, &config, &from).unwrap();
        assert!(store::read(b, &config).unwrap().get("lua").is_some());
    })
    .unwrap();
}

#[test]
fn a_stop_in_the_move_loses_nothing() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (from, config, data) = places(root.path());
        release(b, &from);
        old_lock(b, &config, "");
        compare(b, &data, &config, &from).unwrap();
        let whole = store::read(b, &config).unwrap();
        // a stop before the record was written: the folders are there, the record is not
        eitri::fs::remove_file(b, config.join(store::FILE)).unwrap();
        compare(b, &data, &config, &from).unwrap();
        assert_eq!(store::read(b, &config).unwrap(), whole);
    })
    .unwrap();
}

/// The release brings the texts of its own pins only (docs/develop/packs.md): a parser at an older commit stays
/// behind, also when its library is whole. The language keeps its text.
#[test]
fn a_parser_of_an_older_commit_does_not_come_over() {
    // the YAML parser of the releases before, which wrote past the runtime's buffer
    const OLDER: &str = "b733d3f5f5005890f324333dd57e1f0badec5c87";
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (from, config, data) = places(root.path());
        release(b, &from);
        let lib = registry::lib_path(&data.join("grammars"), "yaml", OLDER);
        eitri::fs::create_dir_all(b, lib.parent().unwrap()).unwrap();
        eitri::fs::write(b, &lib, b"made").unwrap();
        let sum = job::sha256(b"made");
        old_lock(
            b,
            &config,
            &format!(
                "[[grammars]]\nname = \"yaml\"\ncommit = \"{OLDER}\"\nlib_sha256 = \"{sum}\"\n"
            ),
        );
        compare(b, &data, &config, &from).unwrap();
        let record = store::read(b, &config).unwrap();
        assert!(record.get("yaml").unwrap().parsers.is_empty());
        let installed = store::installed(b, &data, &record);
        let yaml = installed
            .iter()
            .find(|i| i.manifest.pack == "yaml")
            .unwrap();
        let built_in = crate::builtin::get("yaml").unwrap();
        assert_eq!(yaml.manifest.grammars, built_in.grammars);
        // the old library stays for the older release
        assert!(eitri::fs::exists(b, &lib).unwrap());
    })
    .unwrap();
}

#[test]
fn the_move_downloads_nothing_and_takes_only_a_library_with_its_hash() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (from, config, data) = places(root.path());
        release(b, &from);
        let rust = crate::builtin::get("rust").unwrap();
        let commit = rust.grammars[0].commit.clone().unwrap();
        let lib = registry::lib_path(&data.join("grammars"), "rust", &commit);
        eitri::fs::create_dir_all(b, lib.parent().unwrap()).unwrap();
        eitri::fs::write(b, &lib, b"made").unwrap();
        let row = |sum: &str| {
            format!(
                "[[grammars]]\nname = \"rust\"\ncommit = \"{commit}\"\nlib_sha256 = \"{sum}\"\n"
            )
        };
        old_lock(b, &config, &row("0"));
        compare(b, &data, &config, &from).unwrap();
        let parsers = |b| {
            store::read(b, &config)
                .unwrap()
                .get("rust")
                .unwrap()
                .parsers
                .len()
        };
        assert_eq!(parsers(b), 0);
        old_lock(b, &config, &row(&job::sha256(b"made")));
        compare(b, &data, &config, &from).unwrap();
        assert_eq!(parsers(b), 1);
    })
    .unwrap();
}

//! The settings that the search reads by name ([`crate::search::reads`]).
//!
//! test-pattern: plain (A): the hub's real settings, and the source of this crate.

use super::engine::tests::repo;
use super::kit_tests::rig;
use crate::host::Host as _;
use crate::search::engine_setup::EngineSettings;
use crate::search::reads;
use hattr::host::Reader as _;
use hattr::overrides::Override;
use hattr::reads::Reads;
use serde_json::{Value, json};
use std::path::Path;

fn run(f: impl AsyncFnOnce(&saman::Blocking)) {
    saman::entry(|b| saman::Executor::new(2).unwrap().block_on(f(b))).unwrap();
}

/// A value of each setting that the search reads. None is the shipped one, and no two of one type are the same.
fn samples() -> Vec<(&'static str, Value)> {
    vec![
        ("search.base", json!("/projects/base")),
        (
            "search.rules",
            json!({"include": ["kept/**"], "ignore": ["out/**"], "no-embed": ["*.json"]}),
        ),
        ("search.off", json!(true)),
        (
            "ai.providers",
            json!({"mine": {"kind": "openai", "url": "https://m.example"}}),
        ),
        (
            "ai.roles",
            json!([{"role": "embed", "chain": [{"provider": "mine", "model": "m1"}]}]),
        ),
        ("search.builtin", json!(false)),
        ("search.rerank", json!(true)),
        ("search.model-mirror", json!("https://mirror.example")),
        ("search.gpus", json!("all")),
        ("search.gpus-noticed", json!("gpu-1")),
        ("search.no-gpu", json!("cpu")),
        ("search.gpu-busy", json!(61)),
        ("search.battery-gpu", json!("igpu")),
        ("search.battery-engine", json!(false)),
        ("search.engine.keep-warm", json!("on-demand")),
        ("search.cpu-limit", json!(62)),
        ("search.memory-limit", json!(63)),
        ("search.vram-limit", json!(64)),
        ("search.cache-cap", json!(65)),
        ("search.fresh-ms", json!(66)),
    ]
}

fn overrides(samples: Vec<(&'static str, Value)>) -> Vec<Override> {
    let one = |(name, value): (&str, Value)| Override {
        name: name.into(),
        value,
        source: "test".into(),
    };
    samples.into_iter().map(one).collect()
}

#[test]
fn each_setting_that_the_search_reads_has_the_users_value() {
    run(async |_| {
        let dir = tempfile::tempdir().unwrap();
        let (_hub, host, _runtime, _kept) = rig(dir.path()).await;
        let samples = samples();
        let mut names: Vec<&str> = samples.iter().map(|(name, _)| *name).collect();
        let mut declared = reads::NAMES.to_vec();
        names.sort_unstable();
        declared.sort_unstable();
        assert_eq!(names, declared, "a sample for each declared name");
        for (name, sample) in &samples {
            assert_ne!(hattr::defaults().json.get(*name), Some(sample), "{name}");
        }
        let set = overrides(samples);
        host.settings.set_overrides(None, set).await.unwrap();

        let from = host.reads();
        let from = &*from;
        let text = |s: hattr::reads::Setting<Option<String>>| s.get(from).unwrap().unwrap();
        assert_eq!(text(reads::BASE), "/projects/base");
        assert_eq!(text(reads::MODEL_MIRROR), "https://mirror.example");
        assert_eq!(text(reads::GPUS), "all");
        assert_eq!(text(reads::GPUS_NOTICED), "gpu-1");
        assert_eq!(text(reads::NO_GPU), "cpu");
        assert_eq!(text(reads::BATTERY_GPU), "igpu");
        assert_eq!(text(reads::KEEP_WARM), "on-demand");
        let rules = reads::RULES.get(from).unwrap();
        assert_eq!(rules.include, ["kept/**"]);
        assert_eq!(rules.ignore, ["out/**"]);
        assert_eq!(rules.no_embed, ["*.json"]);
        assert!(reads::OFF.get(from).unwrap());
        assert!(reads::RERANK.get(from).unwrap());
        assert!(!reads::BUILTIN.get(from).unwrap());
        assert!(!reads::BATTERY_ENGINE.get(from).unwrap());
        let providers = reads::PROVIDERS.get(from).unwrap();
        assert_eq!(providers.len(), 1);
        assert_eq!(providers[0].id, "mine");
        assert_eq!(providers[0].url.as_deref(), Some("https://m.example"));
        let roles = reads::ROLES.get(from).unwrap();
        assert_eq!(roles.len(), 1);
        assert_eq!(roles[0].role, "embed");
        assert_eq!(roles[0].chain[0].provider, "mine");
        assert_eq!(reads::GPU_BUSY.get(from).unwrap(), Some(61));
        assert_eq!(reads::CPU_LIMIT.get(from).unwrap(), Some(62));
        assert_eq!(reads::MEMORY_LIMIT.get(from).unwrap(), Some(63));
        assert_eq!(reads::VRAM_LIMIT.get(from).unwrap(), Some(64));
        assert_eq!(reads::CACHE_CAP.get(from).unwrap(), Some(65));
        assert_eq!(reads::FRESH_MS.get(from).unwrap(), Some(66));

        // the engine's settings by name are those of the values in effect
        let values = host.settings.current().loaded.values.clone();
        assert_eq!(
            format!("{:?}", EngineSettings::read(from).unwrap()),
            format!("{:?}", EngineSettings::from_values(&values))
        );
        host.end().await;
    });
}

/// What FROM says of the setting NAME: for no project, and for each of PROJECTS by its files and by what was sent.
fn all_of(from: &dyn Reads, name: &str, projects: &[String]) -> Vec<Result<Value, String>> {
    let text = |e: villa::Error| e.to_string();
    let mut all = vec![from.read(name, None).map(|(v, _)| v).map_err(text)];
    for project in projects {
        all.push(from.read_strict(name, project).map_err(text));
        let sent = from.read_sent(name, project);
        all.push(sent.map(|v| json!({"sent": v})).map_err(text));
    }
    all
}

/// The process of the search has the settings from its hub. Each one that it declares has the value there that it has in the
/// hub: the user's, a project's from its files, and one that a client sent. A project's file that does not read is the same
/// error, and what crossed holds nothing of the file's text.
#[test]
fn the_process_of_the_search_has_the_hubs_value_of_each_setting() {
    run(async |b| {
        let dir = tempfile::tempdir().unwrap();
        let (_hub, host, _runtime, _kept) = rig(dir.path()).await;
        let root = repo(b, dir.path());
        let settings = &host.settings;
        settings
            .set_overrides(None, overrides(samples()))
            .await
            .unwrap();
        let file = root.join(".drgnx/settings.toml");
        eitri::fs::create_dir_all(b, file.parent().unwrap()).unwrap();
        let says = |text: &str| eitri::replace_file(b, &file, text.as_bytes()).unwrap();
        says("search.rules = { ignore = [\"of-the-repository/**\"] }\n");
        // the id first, whose files are read with it, then the name of the folder, under which a client sends
        let mut projects = host.settings_of(&root).await.unwrap();
        let sent = overrides(vec![
            ("search.fresh-ms", json!(77)),
            ("search.off", json!(false)),
        ]);
        settings
            .set_overrides(Some(&projects[1]), sent)
            .await
            .unwrap();
        projects.push("never-seen".into());
        let same = |when: &str| {
            let view = hattr::View::new(&settings.view_data(reads::NAMES)).unwrap();
            for name in reads::NAMES {
                let ours = all_of(&**settings, name, &projects);
                assert_eq!(all_of(&view, name, &projects), ours, "{when}: {name}");
            }
        };
        settings.refresh().await;
        same("each file reads");

        let secret = "hunter2-of-the-file";
        says(&format!("search.off = \"{secret}\"\n"));
        settings.refresh().await;
        same("an entry does not read");
        let crossed = settings.view_data(reads::NAMES).to_string();
        assert!(!crossed.contains(secret), "{crossed}");
        host.end().await;
    });
}

/// A project has its own value only when it sent its settings: a value for every project is not taken for one of its own.
#[test]
fn a_project_that_sent_no_settings_has_no_value_of_its_own() {
    run(async |_| {
        let dir = tempfile::tempdir().unwrap();
        let (_hub, host, _runtime, _kept) = rig(dir.path()).await;
        let base = |at: &str| overrides(vec![("search.base", json!(at))]);
        let settings = &host.settings;
        settings
            .set_overrides(None, base("/for/all"))
            .await
            .unwrap();
        let from = host.reads();
        assert_eq!(reads::BASE.get_for(&*from, "p1").unwrap(), None);
        settings
            .set_overrides(Some("p1"), base("/of/p1"))
            .await
            .unwrap();
        let own = reads::BASE.get_for(&*from, "p1").unwrap();
        assert_eq!(own, Some(Some("/of/p1".into())));
        assert_eq!(reads::BASE.get_for(&*from, "p2").unwrap(), None);
        host.end().await;
    });
}

/// `search.battery-gpu = "pause"` alone also stops the built-in model on battery. Only the values in effect say so.
#[test]
fn a_pause_on_battery_reaches_the_search_by_name() {
    run(async |_| {
        let dir = tempfile::tempdir().unwrap();
        let (_hub, host, _runtime, _kept) = rig(dir.path()).await;
        assert!(reads::BATTERY_ENGINE.get(&*host.reads()).unwrap());
        let pause = overrides(vec![("search.battery-gpu", json!("pause"))]);
        host.settings.set_overrides(None, pause).await.unwrap();
        assert!(!reads::BATTERY_ENGINE.get(&*host.reads()).unwrap());
        host.end().await;
    });
}

/// The places in the files of DIR and below that read a setting on another way than a constant of `search/reads.rs`, and
/// the count of files read.
fn other_ways(b: &saman::Blocking, dir: &Path, found: &mut Vec<String>, read: &mut usize) {
    for entry in eitri::fs::read_dir(b, dir).unwrap().flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            other_ways(b, &path, found, read);
            continue;
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let own = path.ends_with("search/reads.rs") || name.ends_with("tests.rs");
        if own || !name.ends_with(".rs") {
            continue;
        }
        *read += 1;
        let source = eitri::fs::read_to_string(b, &path).unwrap();
        for way in [".settings()", "Setting::new(", "Reads::read", ".read(\""] {
            if source.contains(way) {
                found.push(format!("{}: {way}", path.display()));
            }
        }
    }
}

/// The process of the search gets the settings that `reads::NAMES` declares. A setting that is read on another way would be
/// missing there, and the user would be the first to see it.
#[test]
fn the_search_reads_no_setting_that_it_does_not_declare() {
    saman::entry(|b| {
        let (mut found, mut read) = (Vec::new(), 0);
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        other_ways(b, &src, &mut found, &mut read);
        assert!(read > 50, "the source was not read: {read} files");
        assert_eq!(found, Vec::<String>::new());
    })
    .unwrap();
}

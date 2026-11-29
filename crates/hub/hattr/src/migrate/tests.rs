//! `migrate`: the converter on the retired defaults file and on a user's file.

use super::*;
use crate::{DEFAULTS, Kv, Settings};
use std::os::unix::fs::PermissionsExt;

/// The old `runtime-defaults.el`, as it was shipped before the TOML defaults (the golden).
const OLD_DEFAULTS: &str =
    include_str!("../../../../../test/fixtures/settings/runtime-defaults.el");

fn parse(toml: &str) -> Value {
    skipan::parse_toml(toml).unwrap()
}

#[test]
fn the_old_defaults_convert_to_the_new_defaults() {
    let c = convert_el(OLD_DEFAULTS).unwrap();
    assert_eq!(c.skipped, Vec::<String>::new());
    // the same data as the shipped defaults.toml, table for table
    let (mut now, mut shipped) = (flat(&parse(&c.toml)), flat(&parse(DEFAULTS)));
    // the old file never held the three last-good settings (their default is empty), and `:caps ()` is no caps
    // nor the two store settings that became files (`records.adopt`, `work.only-user-closes`), nor the settings made
    // after it (`agents.hook-exempt`, `work.integration-branches`, `work.flake-proof-runs`, `jobs.wait-limit`, the
    // sessions' life: `agents.after-exit`, `agents.relaunch-limit`, `agents.ended-days`)
    for k in [
        ".agents.after-exit",
        ".agents.ended-days",
        ".agents.hook-exempt",
        ".agents.hook-search",
        ".agents.local-builds",
        ".agents.check-command",
        ".agents.remote-commands",
        ".agents.hook-generators",
        ".agents.hook-stop-decisions",
        ".agents.relaunch-limit",
        ".ai.providers",
        ".ai.roles",
        ".sandbox.proxy-pinned-addresses",
        ".records.adopt",
        ".work.only-user-closes",
        ".work.integration-branches",
        ".work.flake-proof-runs",
        ".jobs.wait-limit",
        ".search.rerank",
    ] {
        shipped.remove(k);
    }
    for tables in [&mut now, &mut shipped] {
        if let Some(Value::Array(presets)) = tables.get_mut(".ai.presets") {
            for p in presets {
                if p["caps"] == json!([]) {
                    p.as_object_mut().unwrap().remove("caps");
                }
            }
        }
    }
    let differ: Vec<String> = now
        .keys()
        .chain(shipped.keys())
        .filter(|k| now.get(*k) != shipped.get(*k))
        .map(|k| format!("{k}: {:?} against {:?}", now.get(k), shipped.get(k)))
        .collect();
    assert_eq!(differ, Vec::<String>::new());
}

/// V's leaves by dotted path (an array is one leaf).
fn flat(v: &Value) -> std::collections::BTreeMap<String, Value> {
    fn walk(prefix: &str, v: &Value, out: &mut std::collections::BTreeMap<String, Value>) {
        match v {
            Value::Object(m) if !m.is_empty() => {
                for (k, x) in m {
                    walk(&format!("{prefix}.{k}"), x, out);
                }
            }
            _ => {
                out.insert(prefix.to_string(), v.clone());
            }
        }
    }
    let mut out = std::collections::BTreeMap::new();
    walk("", v, &mut out);
    out
}

#[test]
fn the_converted_defaults_read_as_the_runtime_values_the_old_reader_gave() {
    let c = convert_el(OLD_DEFAULTS).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("settings.toml");
    stofn::fsio::write(&file, &c.toml).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let loaded = Settings::load(dir.path(), &Kv::default());
    assert_eq!(loaded.problems, vec![]);
    assert_eq!(loaded.values, crate::defaults().values);
}

#[test]
fn a_users_file_keeps_its_comments_and_renames_its_keys() {
    let el = r#"(settings
 :version 1
 ;; the work profile
 (drgnx-agents-profiles (("review" :command ("claude-agent-acp") :job-safe t)))
 (drgnx-agents-allow-unsandboxed t) ; only here
 (drgnx-search-battery-gpu "dgpu")
 (drgnx-ai-providers ((work :kind openai :url "https://llm.example/v1" :key-env "WORK_KEY" :price (3 . 15))))
 (drgnx-ai-roles ((chat (work . "m1") (ollama))))
 (drgnx-runners-jobs-overlay nil)
 (drgnx-not-a-setting 1))
"#;
    let c = convert_el(el).unwrap();
    assert_eq!(c.skipped.len(), 1, "{:?}", c.skipped);
    assert!(
        c.toml.contains("# the work profile\nagents.profiles = "),
        "{}",
        c.toml
    );
    assert!(
        c.toml
            .contains("agents.allow-unsandboxed = true # only here"),
        "{}",
        c.toml
    );
    let v = parse(&c.toml);
    assert_eq!(v["search"]["battery-gpu"], "dgpu");
    assert_eq!(
        v["agents"]["profiles"],
        json!({"review": {"command": ["claude-agent-acp"], "job_safe": true}})
    );
    assert_eq!(
        v["ai"]["providers"],
        json!({"work": {"kind": "openai", "url": "https://llm.example/v1", "key_env": "WORK_KEY", "price": [3, 15]}})
    );
    assert_eq!(
        v["ai"]["roles"],
        json!([{"role": "chat", "chain": [{"provider": "work", "model": "m1"}, {"provider": "ollama"}]}])
    );
    // and the hub reads the result
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("settings.toml");
    stofn::fsio::write(&file, &c.toml).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let loaded = Settings::load(dir.path(), &Kv::default());
    assert_eq!(loaded.problems, vec![]);
    assert!(loaded.values.agents_allow_unsandboxed);
    assert_eq!(loaded.values.search_battery_gpu.as_deref(), Some("dgpu"));
    assert_eq!(loaded.values.agents_profiles[0].name, "review");
}

#[test]
fn an_alist_key_becomes_the_tables_key() {
    let c = convert_el(
        "(settings (drgnx-agents-silent-after ((task . 5) (brainstorm . 7))) (drgnx-agents-net-hosts ((packages \"a:1\" \"b:2\"))))",
    )
    .unwrap();
    let v = parse(&c.toml);
    assert_eq!(
        v["agents"]["silent-after"],
        json!({"task": 5, "brainstorm": 7})
    );
    assert_eq!(
        v["agents"]["net-hosts"],
        json!({"packages": ["a:1", "b:2"]})
    );
}

#[test]
fn a_file_that_is_not_the_settings_form_is_refused() {
    assert!(convert_el("(other 1)").is_err());
    assert!(convert_el("(settings").is_err());
    assert!(convert_el("(settings) (settings)").is_err());
}

fn read(path: &std::path::Path) -> String {
    eitri::read_string(path, crate::load::MAX_BYTES).unwrap()
}

#[test]
fn the_users_settings_el_becomes_settings_toml_once() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join(OLD_FILE);
    stofn::fsio::write(
        &old,
        "(settings :version 1 (drgnx-search-battery-gpu \"dgpu\") (drgnx-nope 1))",
    )
    .unwrap();
    let moved = move_user_file(dir.path()).unwrap();
    let FileMove::Moved { skipped } = moved else {
        panic!("the file should move");
    };
    assert_eq!(skipped.len(), 1, "{skipped:?}");
    let toml = read(&dir.path().join("settings.toml"));
    assert_eq!(parse(&toml)["search"]["battery-gpu"], "dgpu");
    assert!(!old.exists());
    assert!(dir.path().join(MIGRATED_FILE).exists());
    // a second run changes nothing
    assert_eq!(move_user_file(dir.path()).unwrap(), FileMove::Nothing);
    assert_eq!(read(&dir.path().join("settings.toml")), toml);
}

#[test]
fn a_different_settings_toml_is_never_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join(OLD_FILE);
    stofn::fsio::write(&old, "(settings (drgnx-search-battery-gpu \"dgpu\"))").unwrap();
    let mine = "search.battery-gpu = \"igpu\"\n";
    stofn::fsio::write(dir.path().join("settings.toml"), mine).unwrap();
    assert!(move_user_file(dir.path()).is_err());
    assert!(old.exists(), "the old file stays where it was");
    assert_eq!(read(&dir.path().join("settings.toml")), mine);
    // the same content only puts the old file aside
    let same = convert_el("(settings (drgnx-search-battery-gpu \"dgpu\"))")
        .unwrap()
        .toml;
    stofn::fsio::write(dir.path().join("settings.toml"), &same).unwrap();
    assert!(matches!(
        move_user_file(dir.path()).unwrap(),
        FileMove::Moved { .. }
    ));
    assert!(!old.exists());
}

#[test]
fn old_rows_land_in_their_files_and_a_failed_write_keeps_the_row() {
    let dir = tempfile::tempdir().unwrap();
    let db_dir = tempfile::tempdir().unwrap();
    let (_store, db) = vitni::runtime_db::open(db_dir.path()).unwrap();
    let s = Settings::new();
    s.open(dir.path().to_path_buf(), db);
    let rows = vec![
        // a folder that no longer exists still lands, by its own path
        (format!("{ROW_ADOPT}/gone/for/good"), "off".to_owned()),
        (ROW_ONLY_USER_CLOSES.to_owned(), "true".to_owned()),
        ("setting:something-else".to_owned(), "1".to_owned()),
    ];
    assert_eq!(
        s.take_old_rows(&rows),
        vec![rows[0].0.clone(), rows[1].0.clone()]
    );
    assert_eq!(
        s.project_local_value(std::path::Path::new("/gone/for/good"), "records.adopt"),
        Some(json!(false))
    );
    assert!(s.only_user_closes_for(None));
    // the same rows again write the same values: nothing changes
    assert_eq!(s.take_old_rows(&rows).len(), 2);
    assert!(s.adopt_off(std::path::Path::new("/gone/for/good/below")));
    // a hub with no config folder cannot write: no row lands, so none is deleted
    assert!(Settings::new().take_old_rows(&rows).is_empty());
}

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
    for k in [
        ".ai.providers",
        ".ai.roles",
        ".sandbox.proxy-pinned-addresses",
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
    let el = r#"(drgnx-settings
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
        "(drgnx-settings (drgnx-agents-silent-after ((task . 5) (brainstorm . 7))) (drgnx-agents-net-hosts ((packages \"a:1\" \"b:2\"))))",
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
    assert!(convert_el("(drgnx-settings").is_err());
    assert!(convert_el("(drgnx-settings) (drgnx-settings)").is_err());
}

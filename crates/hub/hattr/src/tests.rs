//! `settings::tests`: the shipped defaults, the runtime entries, the fallbacks and the file checks (unified
//! settings Task 20), on TOML files read through skipan.

use super::*;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// A config folder holding settings.toml with the text TEXT (mode 0600).
fn config(b: &saman::Blocking, text: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    write(b, dir.path(), text);
    dir
}

fn write(b: &saman::Blocking, dir: &Path, text: &str) {
    let file = dir.join("settings.toml");
    eitri::fs::write(b, &file, text).unwrap();
    eitri::fs::set_permissions(b, &file, std::fs::Permissions::from_mode(0o600)).unwrap();
}

fn ids(l: &Loaded) -> Vec<&str> {
    l.providers.iter().map(|p| p.id.as_str()).collect()
}

// [D] pure: `jobs.wait-limit` takes seconds, at least one: a zero would end every wait at once
#[test]
fn the_wait_limit_refuses_zero() {
    let mut v = defaults().values.clone();
    assert!(overrides::from_json("jobs.wait-limit", &json!(0), &mut v).is_err());
    overrides::from_json("jobs.wait-limit", &json!(600), &mut v).unwrap();
    assert_eq!(v.jobs_wait_limit, 600);
    assert_eq!(overrides::to_json("jobs.wait-limit", &v), Some(json!(600)));
}

// [D] pure: `jobs.quiet-minutes` takes whole minutes, at least one, and ships as 10
#[test]
fn quiet_minutes_is_a_setting() {
    let mut v = defaults().values.clone();
    assert_eq!(v.jobs_quiet_minutes, 10);
    assert!(overrides::from_json("jobs.quiet-minutes", &json!(0), &mut v).is_err());
    overrides::from_json("jobs.quiet-minutes", &json!(25), &mut v).unwrap();
    assert_eq!(v.jobs_quiet_minutes, 25);
    assert_eq!(
        overrides::to_json("jobs.quiet-minutes", &v),
        Some(json!(25))
    );
}

// [D] pure: `jobs.manifests-per-key` takes at least one manifest, and ships as 4
#[test]
fn manifests_per_key_is_a_setting() {
    let mut v = defaults().values.clone();
    assert_eq!(v.jobs_manifests_per_key, 4);
    assert!(overrides::from_json("jobs.manifests-per-key", &json!(0), &mut v).is_err());
    overrides::from_json("jobs.manifests-per-key", &json!(6), &mut v).unwrap();
    assert_eq!(v.jobs_manifests_per_key, 6);
    assert_eq!(
        overrides::to_json("jobs.manifests-per-key", &v),
        Some(json!(6))
    );
}

// [D] pure (D8): `jobs.checks-shown` takes a whole number of checks from 1 to 200, and ships as 20
#[test]
fn checks_shown_is_a_setting() {
    let mut v = defaults().values.clone();
    assert_eq!(v.jobs_checks_shown, 20);
    assert!(overrides::from_json("jobs.checks-shown", &json!(0), &mut v).is_err());
    assert!(overrides::from_json("jobs.checks-shown", &json!(201), &mut v).is_err());
    overrides::from_json("jobs.checks-shown", &json!(50), &mut v).unwrap();
    assert_eq!(v.jobs_checks_shown, 50);
    assert_eq!(overrides::to_json("jobs.checks-shown", &v), Some(json!(50)));
}

// [D] on battery the search index runs on the fast GPU when the user's file says nothing; what the file says stays, each key
// on its own
#[test]
fn search_uses_the_fast_gpu_on_battery_unless_the_user_says_otherwise() {
    saman::entry(|b| {
        for (text, engine, gpu) in [
            ("", true, "dgpu"),
            // the shipped values, set by the user: they stay as set
            (
                "[search]\nbattery-engine = true\nbattery-gpu = \"dgpu\"\n",
                true,
                "dgpu",
            ),
            ("[search]\nbattery-engine = false\n", false, "dgpu"),
            ("[search]\nbattery-gpu = \"igpu\"\n", true, "igpu"),
            // `pause` alone goes on holding every local source on battery, the built-in model too, as it did
            ("[search]\nbattery-gpu = \"pause\"\n", false, "pause"),
            // the two set together are taken as they are
            (
                "[search]\nbattery-engine = true\nbattery-gpu = \"pause\"\n",
                true,
                "pause",
            ),
        ] {
            let dir = config(b, text);
            let v = Settings::load(b, dir.path(), &Kv::default()).values;
            assert_eq!(v.search_battery_engine, engine, "{text:?}");
            assert_eq!(v.search_battery_gpu.as_deref(), Some(gpu), "{text:?}");
        }
    })
    .unwrap();
}

// [D] pure (c45 item b; L2 of the 2026-12-21 utilization audit): `jobs.sizing` refuses at set time a key that is no
// sizing setting, in the whole table and in a machine's own, and the error names the key; a table of known keys is kept
#[test]
fn an_unknown_sizing_key_is_refused_at_set_time_by_name() {
    let mut v = defaults().values.clone();
    for bad in [
        json!({"owed-shar": 1.3}),
        json!({"machine": {"desktop": {"evict-mx": 1}}}),
    ] {
        let e = overrides::from_json("jobs.sizing", &bad, &mut v).unwrap_err();
        let text = format!("{e:?}");
        assert!(
            text.contains("owed-shar") || text.contains("evict-mx"),
            "{text}"
        );
    }
    assert_eq!(
        v.jobs_sizing,
        defaults().values.jobs_sizing,
        "nothing was set"
    );
    let good = json!({"owed-share": 1.3, "machine": {"desktop": {"evict-max": 1}}});
    overrides::from_json("jobs.sizing", &good, &mut v).unwrap();
    assert_eq!(v.jobs_sizing, good);
}

// [D] an old key (the table of the merges, the pool's folder count) stops nothing for one more install: the other keys of its
// table and of its file hold, and one problem for each names it with its line; at set time it is taken too
#[test]
fn an_old_key_is_named_and_the_rest_holds() {
    saman::entry(|b| {
        for (toml, key) in [
            (
                "jobs.sizing = { merge = { max = 2 }, owed-share = 1.3 }",
                "`jobs.sizing.merge`",
            ),
            (
                "jobs.sizing = { owed-share = 1.3, machine = { x = { merge = { max = 2 } } } }",
                "`jobs.sizing.machine.x.merge`",
            ),
        ] {
            let text =
                format!("{toml}\ndisk.kinds.output.max-folders = 3\njobs.wait-limit = 600\n");
            let dir = config(b, &text);
            let l = Settings::load(b, dir.path(), &Kv::default());
            assert_eq!(l.values.jobs_sizing["owed-share"], json!(1.3), "{toml}");
            assert_eq!(l.values.jobs_wait_limit, 600);
            assert_eq!(l.problems.len(), 2, "{:?}", l.problems);
            assert!(l.problems[0].text.contains(key), "{:?}", l.problems);
            assert_eq!(l.problems[0].setting, Some("jobs.sizing"));
            assert_eq!(l.problems[0].line, Some(1));
            let folders = &l.problems[1];
            assert!(
                folders.text.contains("`disk.kinds.output.max-folders`"),
                "{folders:?}"
            );
            assert_eq!(folders.line, Some(2));
        }
    })
    .unwrap();
    let mut v = defaults().values.clone();
    let old = json!({"merge": {"max": 2}, "owed-share": 1.3});
    overrides::from_json("jobs.sizing", &old, &mut v).unwrap();
    assert_eq!(v.jobs_sizing, old);
}

#[test]
fn defaults_parse() {
    saman::entry(|b| {
        let d = defaults();
        assert_eq!(d.problems, Vec::<String>::new());
        assert_eq!(d.presets.len(), 17);
        assert_eq!(d.presets[0].id, "openrouter");
        assert_eq!(d.presets[0].key_env.as_deref(), Some("OPENROUTER_API_KEY"));
        assert_eq!(
            d.roles.iter().map(|r| r.role.as_str()).collect::<Vec<_>>(),
            ["complete", "edit", "chat", "embed", "agent"]
        );
        assert_eq!(
            d.roles[0].chain,
            [ChainStep {
                provider: "llama".into(),
                model: Some("qwen2.5-coder-1.5b-q8_0".into())
            }]
        );
        assert_eq!(d.roles[3].chain[0].model, None);
        assert_eq!(
            d.profiles[7..]
                .iter()
                .map(|p| (p.name.as_str(), p.provider()))
                .collect::<Vec<_>>(),
            [
                ("codex", Some(profiles::Provider::Codex)),
                ("antigravity", Some(profiles::Provider::Agy)),
                ("opencode", None),
            ]
        );
        assert_eq!(d.profiles.len(), 10);
        assert_eq!(d.profiles[0].name, "claude");
        // Kimi and DeepSeek run their own agents; only the Claude Code profiles are job-safe
        for p in &d.profiles {
            assert_eq!(p.job_safe, p.command == ["claude-agent-acp"], "{}", p.name);
        }
        let (kimi, deepseek) = (&d.profiles[3], &d.profiles[4]);
        assert_eq!(
            (kimi.name.as_str(), kimi.command.as_slice()),
            ("kimi", ["kimi", "acp"].map(String::from).as_slice())
        );
        assert_eq!(kimi.provider(), Some(profiles::Provider::Kimi));
        assert_eq!(kimi.model.as_deref(), Some("kimi-k3"));
        assert_eq!(
            (deepseek.name.as_str(), deepseek.command.as_slice()),
            (
                "deepseek",
                ["dsh", "--profile", "acp"].map(String::from).as_slice()
            )
        );
        assert_eq!(deepseek.provider(), Some(profiles::Provider::DeepSeek));
        assert_eq!(
            d.profiles.iter().filter(|p| p.job_safe).count(),
            5,
            "claude, OpenRouter, Ollama, Kimi and DeepSeek via OpenRouter"
        );
        // the defaults
        assert_eq!(d.values.agents_mcp, ["coordination"]);
        assert_eq!(d.values.agents_default, None);
        assert!(!d.values.agents_allow_unsandboxed);
        assert!(d.values.agents_profiles.is_empty());
        assert_eq!(d.values.agents_matrix, json!({"preset": "balanced"}));
        assert_eq!(d.values.runners_send, "heavy");
        assert_eq!(d.values.jobs_wait_limit, 3600);
        assert_eq!(d.values.agents_model_prices.len(), 5);
        // with no file: every preset and built-in profile
        let none = tempfile::tempdir().unwrap();
        let l = Settings::load(b, none.path(), &Kv::default());
        assert_eq!(l.file, FileState::Absent);
        assert_eq!(l.providers.len(), 16);
        assert_eq!(l.values.profile_names().len(), 10);
        assert!(l.problems.is_empty());
    })
    .unwrap();
}

/// Every runtime setting has a default that decodes, and every key the defaults file names is one.
#[test]
fn every_runtime_setting_has_a_decoding_default() {
    let d = defaults();
    assert_eq!(d.json.len(), RUNTIME.len());
    for s in RUNTIME {
        assert!(!s.doc.is_empty(), "{} has no doc", s.name);
        let mut v = RuntimeValues::default();
        let got = d.json.get(s.name).unwrap();
        overrides::from_json(s.name, got, &mut v)
            .unwrap_or_else(|e| panic!("{}: {}", s.name, e.message));
    }
}

#[test]
fn browser_settings_defaults() {
    saman::entry(|b| {
        let dir = config(b, "agents.default = \"review\"\n");
        let l = Settings::load(b, dir.path(), &Kv::default());
        assert_eq!(l.problems, []);
        let v = &l.values;
        assert_eq!(v.agents_browser_program, None);
        assert_eq!(
            v.agents_browser_local_ports,
            [3000, 3001, 4173, 4200, 5000, 5173, 8000, 8080, 8888]
        );
        assert_eq!(v.agents_browser_deny_hosts, Vec::<String>::new());
        assert_eq!(v.agents_browser_max_message, 67_108_864);
        assert_eq!(v.agents_browser_idle, 600);
        assert_eq!(v.agents_browser_once_window, 600);
        assert_eq!(v.agents_session_memory, "4G");
        assert_eq!(v.agents_browser_memory_high, 75);
    })
    .unwrap();
}

#[test]
fn browser_settings_refuse_bad_values() {
    saman::entry(|b| {
    for (name, toml, json) in [
        ("agents.browser-local-ports", "[0]", json!([0])),
        (
            "agents.browser-local-ports",
            "[3000, 70000]",
            json!([3000, 70000]),
        ),
        ("agents.browser-program", "\"chromium\"", json!("chromium")),
        ("agents.session-memory", "\"4 G\"", json!("4 G")),
        ("agents.browser-memory-high", "0", json!(0)),
        ("agents.browser-memory-high", "100", json!(100)),
    ] {
        let dir = config(b, &format!("{name} = {toml}\n"));
        let l = Settings::load(b, dir.path(), &Kv::default());
        assert_eq!(l.problems.len(), 1, "{name} {toml}: {:?}", l.problems);
        assert_eq!(l.problems[0].setting, Some(name), "{toml}");
        assert_eq!(l.problems[0].line, Some(1), "{toml}");
        // it fell back to the shipped default
        assert_eq!(l.values.agents_browser_program, None);
        assert_eq!(l.values.agents_browser_memory_high, 75);
        assert_eq!(l.values.agents_session_memory, "4G");
        assert_eq!(l.values.agents_browser_local_ports.len(), 9);
        // the editor's override is refused the same way
        let mut values = RuntimeValues::default();
        assert!(
            overrides::from_json(name, &json, &mut values).is_err(),
            "{name} {toml}"
        );
    }
    // good values are taken
    let dir = config(b,
        "agents.browser-program = \"/usr/bin/chromium\"\nagents.browser-local-ports = [3000]\nagents.session-memory = \"512M\"\nagents.browser-memory-high = 99\n",
    );
    let l = Settings::load(b, dir.path(), &Kv::default());
    assert_eq!(l.problems, []);
    assert_eq!(
        l.values.agents_browser_program.as_deref(),
        Some("/usr/bin/chromium")
    );
    assert_eq!(l.values.agents_browser_local_ports, [3000]);
    assert_eq!(l.values.agents_session_memory, "512M");
    assert_eq!(l.values.agents_browser_memory_high, 99);
}).unwrap();
}

/// Pure (D): a row of the price table reaches the hub's values, and the shipped table is gone then; with no table in
/// the file the dated shipped rows stay.
#[test]
fn a_row_in_settings_reaches_the_hub() {
    saman::entry(|b| {
    let dir = config(b,
        "agents.model-prices = { my-model = { in = 1, out = 2, cache_read = 0.1, write_5m = 1.5, write_1h = 2 } }\n",
    );
    let l = Settings::load(b, dir.path(), &Kv::default());
    assert_eq!(l.problems, []);
    let rows = &l.values.agents_model_prices;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].key, "my-model");
    assert_eq!((rows[0].input, rows[0].output), (1.0, 2.0));
    assert_eq!(rows[0].cache_read, Some(0.1));
    assert_eq!(rows[0].write_1h, Some(2.0));
    let none = config(b, "");
    let l = Settings::load(b, none.path(), &Kv::default());
    assert!(!l.values.agents_model_prices.is_empty());
}).unwrap();
}

/// Pure (D): a negative price is refused and the shipped table stays.
#[test]
fn a_negative_price_falls_back_to_the_shipped_table() {
    saman::entry(|b| {
        let dir = config(b, "agents.model-prices = { x = { in = -1, out = 2 } }\n");
        let l = Settings::load(b, dir.path(), &Kv::default());
        assert_eq!(l.problems.len(), 1, "{:?}", l.problems);
        assert_eq!(
            l.values.agents_model_prices,
            defaults().values.agents_model_prices
        );
    })
    .unwrap();
}

#[test]
fn only_runtime_names_decode() {
    saman::entry(|b| {
        let dir = config(
            b,
            r#"agents.default = "review"
agents.mcp = ["coordination", "search"]
agents.allow-unsandboxed = true
agents.routes = { review = "claude", code = ["a", "b"] }
agents.openrouter = { only = ["anthropic"], data_collection = "deny", zdr = true }
ai.roles = [{ role = "chat", chain = [{ provider = "ollama", model = "m" }, { provider = "tei" }] }]
fill-column = 100
[keys]
layers = ["vscode"]
"#,
        );
        let l = Settings::load(b, dir.path(), &Kv::default());
        assert_eq!(l.file, FileState::Ok);
        assert_eq!(
            l.problems,
            [],
            "the editor's keys are never the hub's problem"
        );
        let v = &l.values;
        assert_eq!(v.agents_default.as_deref(), Some("review"));
        assert_eq!(v.agents_mcp, ["coordination", "search"]);
        assert!(v.agents_allow_unsandboxed);
        let route = |role: &str| {
            v.agents_routes
                .iter()
                .find(|r| r.role == role)
                .map(|r| r.profiles.clone())
        };
        assert_eq!(route("review"), Some(vec!["claude".to_string()]));
        assert_eq!(route("code"), Some(vec!["a".to_string(), "b".to_string()]));
        let or = v.agents_openrouter.as_ref().unwrap();
        assert_eq!(or.only.as_deref(), Some(&["anthropic".to_string()][..]));
        assert_eq!(or.zdr, Some(true));
        assert_eq!(v.ai_roles[0].chain.len(), 2);
        // what is not a runtime setting has no place to go: RUNTIME is the whole list
        assert_eq!(RUNTIME_NAMES.len(), 125);
        assert!(RUNTIME_NAMES.iter().all(|n| {
            [
                "agents.",
                "ai.",
                "jobs.",
                "merge.",
                "recordings.",
                "records.",
                "retention.",
                "runners.",
                "sandbox.",
                "search.",
                "servers.",
                "store.",
                "streams.",
                "work.",
                "workbench.",
            ]
            .iter()
            .any(|area| n.starts_with(area))
        }));
    })
    .unwrap();
}

/// Pattern D. `sandbox.proxy-pinned-addresses` is read: each name with its address literal, IPv4 or IPv6.  A
/// value that is no address is a problem naming the setting, and the setting falls back alone (no last good: none).
#[test]
fn the_proxy_pins_are_read() {
    saman::entry(|b| {
    let dir = config(b,
        "sandbox.proxy-pinned-addresses = { \"registry.corp\" = \"10.0.0.5\", \"v6.test\" = \"::1\" }\n",
    );
    let l = Settings::load(b, dir.path(), &Kv::default());
    assert_eq!(l.problems, []);
    let want: ProxyPins = vec![
        ("registry.corp".into(), "10.0.0.5".parse().unwrap()),
        ("v6.test".into(), "::1".parse().unwrap()),
    ];
    assert_eq!(l.values.sandbox_proxy_pins, want);
    let bad = config(b, "sandbox.proxy-pinned-addresses = { \"x.test\" = \"no-address\" }\n");
    let l = Settings::load(b, bad.path(), &Kv::default());
    assert!(l.values.sandbox_proxy_pins.is_empty());
    assert_eq!(l.problems.len(), 1, "{:?}", l.problems);
    assert_eq!(
        l.problems[0].setting,
        Some("sandbox.proxy-pinned-addresses")
    );
}).unwrap();
}

#[test]
fn a_package_entry_is_skipped() {
    saman::entry(|b| {
        // entries the hub does not know, of any shape
        let dir = config(
            b,
            r#"some-package-option = { a = 1, b = "x", c = [1, 2] }
eglot-server-programs = [["python-mode", "pylsp"]]
agents.default = "claude"
[unknown-thing]
x = 1
"#,
        );
        let l = Settings::load(b, dir.path(), &Kv::default());
        assert_eq!(l.file, FileState::Ok);
        assert_eq!(
            l.problems,
            [],
            "a package's entry is never the hub's problem"
        );
        assert_eq!(l.values.agents_default.as_deref(), Some("claude"));
    })
    .unwrap();
}

#[test]
fn a_bad_runtime_entry_falls_back_alone() {
    saman::entry(|b| {
        let mut kv = Kv::default();
        kv.last_good.insert(
            "ai.providers".into(),
            r#"{"mine": {"kind": "openai", "url": "https://mine.example/v1", "caps": ["chat"]}}"#
                .into(),
        );
        let dir = config(
            b,
            r#"agents.default = "review"
agents.mcp = ["coordination", "bogus"]
ai.providers = { x = { kind = "no-such-kind", url = "https://x.example" } }
ai.roles = [{ role = "chat", chain = [{ provider = "ollama", model = "m" }] }]
"#,
        );
        let l = Settings::load(b, dir.path(), &kv);
        assert_eq!(l.file, FileState::Ok);
        // the two bad ones fell back, each by its rule; the good ones stand
        assert_eq!(
            l.values.agents_mcp,
            ["coordination"],
            "strict: the shipped default"
        );
        assert_eq!(l.values.ai_providers[0].id, "mine", "the last good value");
        assert_eq!(l.values.agents_default.as_deref(), Some("review"));
        assert_eq!(l.values.ai_roles[0].role, "chat");
        assert_eq!(l.problems.len(), 2, "{:?}", l.problems);
        assert_eq!(l.problems[0].setting, Some("agents.mcp"));
        assert_eq!(l.problems[0].line, Some(2));
        assert!(
            l.problems[0].text.contains("shipped default"),
            "{}",
            l.problems[0].text
        );
        assert_eq!(l.problems[1].line, Some(3));
        assert!(
            l.problems[1].text.contains("last good"),
            "{}",
            l.problems[1].text
        );
        // the last good value is kept on; the roles' good value becomes their last good
        assert!(l.kv.last_good["ai.providers"].contains("mine"));
        let roles: Value = serde_json::from_str(&l.kv.last_good["ai.roles"]).unwrap();
        assert_eq!(
            roles,
            json!([{"role": "chat", "chain": [{"provider": "ollama", "model": "m"}]}])
        );
        // with no last good value: its default
        let l = Settings::load(b, dir.path(), &Kv::default());
        assert!(l.values.ai_providers.is_empty());
        assert!(
            l.problems[1].text.contains("else its default"),
            "{}",
            l.problems[1].text
        );
        // a value of the wrong type falls back as a bad one does
        let dir = config(b, "agents.allow-unsandboxed = \"yes\"\n");
        let l = Settings::load(b, dir.path(), &Kv::default());
        assert!(!l.values.agents_allow_unsandboxed);
        assert_eq!(l.problems[0].setting, Some("agents.allow-unsandboxed"));
    })
    .unwrap();
}

#[test]
fn a_broken_file_gives_strict_defaults_and_last_good() {
    saman::entry(|b| {
        let dir = config(
            b,
            r#"agents.allow-unsandboxed = true
agents.mcp = ["coordination", "search"]
ai.providers = { mine = { kind = "openai", url = "https://mine.example/v1", caps = ["chat"] } }
"#,
        );
        let good = Settings::load(b, dir.path(), &Kv::default());
        assert!(good.values.agents_allow_unsandboxed);
        assert_eq!(ids(&good)[0], "mine");
        // the same file, broken: an unclosed table
        write(
            b,
            dir.path(),
            "agents.allow-unsandboxed = true\nai.providers = { other = { kind = \"openai\"\n",
        );
        let l = Settings::load(b, dir.path(), &good.kv);
        assert_eq!(l.file, FileState::Failed);
        assert!(
            !l.values.agents_allow_unsandboxed,
            "strict: never a half-read value"
        );
        assert_eq!(l.values.agents_mcp, ["coordination"]);
        assert_eq!(ids(&l)[0], "mine", "the providers' last good value");
        assert_eq!(l.providers.len(), 17);
        assert_eq!(l.problems.len(), 1, "{:?}", l.problems);
        assert_eq!(l.problems[0].setting, None);
        assert!(
            l.problems[0].text.contains("settings.toml:"),
            "{}",
            l.problems[0].text
        );
        assert_eq!(l.kv, good.kv, "the last good values are kept on");
    })
    .unwrap();
}

#[test]
fn a_group_writable_file_is_refused() {
    saman::entry(|b| {
        let dir = config(b, "agents.allow-unsandboxed = true\n");
        let file = dir.path().join("settings.toml");
        for mode in [0o620, 0o602] {
            eitri::fs::set_permissions(b, &file, std::fs::Permissions::from_mode(mode)).unwrap();
            let l = Settings::load(b, dir.path(), &Kv::default());
            assert_eq!(l.file, FileState::Failed, "{mode:o}");
            assert!(!l.values.agents_allow_unsandboxed);
            assert!(
                l.problems[0].text.contains("writable by others"),
                "{}",
                l.problems[0].text
            );
        }
        // not a regular file, and too big
        eitri::fs::remove_file(b, &file).unwrap();
        eitri::fs::create_dir(b, &file).unwrap();
        let l = Settings::load(b, dir.path(), &Kv::default());
        assert!(
            l.problems[0].text.contains("not a regular file"),
            "{}",
            l.problems[0].text
        );
        eitri::fs::remove_dir(b, &file).unwrap();
        eitri::fs::write(b, &file, vec![b' '; (load::MAX_BYTES + 1) as usize]).unwrap();
        let l = Settings::load(b, dir.path(), &Kv::default());
        assert!(
            l.problems[0].text.contains("over 1 MiB"),
            "{}",
            l.problems[0].text
        );
    })
    .unwrap();
}

#[test]
fn a_link_is_followed() {
    saman::entry(|b| {
        // a stow link: settings.toml in the config folder points into a dotfiles checkout
        let dots = config(b, "agents.default = \"linked\"\n");
        let conf = tempfile::tempdir().unwrap();
        eitri::fs::symlink(
            b,
            dots.path().join("settings.toml"),
            conf.path().join("settings.toml"),
        )
        .unwrap();
        let l = Settings::load(b, conf.path(), &Kv::default());
        assert_eq!(l.file, FileState::Ok);
        assert_eq!(l.values.agents_default.as_deref(), Some("linked"));
        // what it points at is checked
        eitri::fs::set_permissions(
            b,
            dots.path().join("settings.toml"),
            std::fs::Permissions::from_mode(0o666),
        )
        .unwrap();
        assert_eq!(
            Settings::load(b, conf.path(), &Kv::default()).file,
            FileState::Failed
        );
        // a dangling link is no file
        let gone = tempfile::tempdir().unwrap();
        eitri::fs::symlink(
            b,
            gone.path().join("nothing.toml"),
            gone.path().join("settings.toml"),
        )
        .unwrap();
        assert_eq!(
            Settings::load(b, gone.path(), &Kv::default()).file,
            FileState::Absent
        );
    })
    .unwrap();
}

/// The machine's file is the level above the user's, with the same checks.
#[test]
fn the_machine_file_beats_the_user_file() {
    saman::entry(|b| {
        let dir = config(b, "agents.default = \"user\"\nagents.history-days = 10\n");
        let machine = dir.path().join("machine.toml");
        eitri::fs::write(b, &machine, "agents.default = \"machine\"\n").unwrap();
        eitri::fs::set_permissions(b, &machine, std::fs::Permissions::from_mode(0o600)).unwrap();
        let l = Settings::load(b, dir.path(), &Kv::default());
        assert_eq!(l.problems, []);
        assert_eq!(l.values.agents_default.as_deref(), Some("machine"));
        assert_eq!(l.values.agents_history_days, 10);
        eitri::fs::set_permissions(b, &machine, std::fs::Permissions::from_mode(0o666)).unwrap();
        let l = Settings::load(b, dir.path(), &Kv::default());
        assert_eq!(l.values.agents_default.as_deref(), Some("user"));
        assert!(
            l.problems[0].text.contains("machine.toml"),
            "{:?}",
            l.problems
        );
    })
    .unwrap();
}

#[test]
fn the_provider_table() {
    saman::entry(|b| {
    let dir = config(b,
        r#"[ai.providers.ollama]
name = "My Ollama"
kind = "ollama"
url = "http://10.0.0.5:11434"
caps = ["chat", "chat", "fim", "nonsense"]
[ai.providers.work]
kind = "openai"
url = "https://llm.example/v1"
key_env = "WORK_KEY"
caps = ["chat"]
price = [3, 15]
messages = true
[ai.providers.claude]
kind = "anthropic"
url = "https://api.anthropic.com/v1"
key_env = "K"
auth = "x-api-key"
messages = true
[ai.providers.nourl]
kind = "openai"
caps = ["chat"]
[ai.providers.nokind]
url = "https://nokind.example"
[ai.providers.badurl]
kind = "openai"
url = "ftp://x.example"
"#,
    );
    let l = Settings::load(b, dir.path(), &Kv::default());
    assert_eq!(l.file, FileState::Ok);
    assert_eq!(l.problems.len(), 1, "{:?}", l.problems);
    // the user's go first, in the file's order, each replacing the preset of its id; one without a URL or a kind
    // is no provider; a bad URL is left out, said
    assert_eq!(&ids(&l)[..3], ["ollama", "work", "claude"]);
    assert_eq!(l.providers.len(), 2 + 16, "{:?}", ids(&l));
    assert_eq!(ids(&l).iter().filter(|i| **i == "ollama").count(), 1);
    let json = serde_json::to_value(&l.providers[..3]).unwrap();
    assert_eq!(
        json,
        serde_json::json!([
            {"id": "ollama", "kind": "ollama", "base": "http://10.0.0.5:11434", "auth": "none", "messages": false,
             "caps": ["chat", "fim"]},
            {"id": "work", "kind": "openai", "base": "https://llm.example/v1", "auth": "bearer", "messages": true,
             "caps": ["chat"], "price": {"input": 3.0, "output": 15.0}},
            {"id": "claude", "kind": "anthropic", "base": "https://api.anthropic.com/v1", "auth": "x-api-key",
             "messages": true, "caps": []},
        ])
    );
    assert!(
        l.problems[0].text.starts_with("ai.providers: badurl: "),
        "{}",
        l.problems[0].text
    );
    // a price that is not two amounts is a mistake of the whole value
    write(b,
        dir.path(),
        "ai.providers = { p = { kind = \"openai\", url = \"https://p.example\", price = [-1, 2] } }\n",
    );
    let l = Settings::load(b, dir.path(), &Kv::default());
    assert!(l.values.ai_providers.is_empty());
    assert!(
        l.problems[0].text.contains("p.price"),
        "{}",
        l.problems[0].text
    );
}).unwrap();
}

#[test]
fn a_bad_profile_has_a_path() {
    saman::entry(|b| {
    let dir = config(b,
        "agents.profiles = { ok = { command = [\"agent\"] }, review = { command = [\"claude-agent-acp\"], mode = \"sideways\" } }\n",
    );
    let l = Settings::load(b, dir.path(), &Kv::default());
    assert!(
        l.values.agents_profiles.is_empty(),
        "strict: the whole value falls back"
    );
    assert_eq!(l.problems.len(), 1);
    let text = &l.problems[0].text;
    assert!(text.contains("settings.toml:1:"), "{text}");
    assert!(text.contains("review.mode"), "{text}");
    assert!(text.contains("sideways"), "{text}");
    // a profile without its command
    write(b,
        dir.path(),
        "agents.profiles = { x = { doc = \"no command\" } }\n",
    );
    let l = Settings::load(b, dir.path(), &Kv::default());
    assert!(
        l.problems[0].text.contains("command"),
        "{}",
        l.problems[0].text
    );
    // a good one, with the keys the schema names (and one it does not, ignored)
    write(b,
        dir.path(),
        "agents.profiles = { r = { command = [\"a\", \"-x\"], env = [\"A=1\"], mode = \"steer\", ai = \"claude-openrouter\", model = \"m\", tracker_tools = \"off\", doc = \"d\", later = 1 } }\n",
    );
    let l = Settings::load(b, dir.path(), &Kv::default());
    assert_eq!(l.problems, []);
    let p = &l.values.agents_profiles[0];
    assert_eq!(
        (p.name.as_str(), p.mode, p.tracker_tools),
        (
            "r",
            Some(profiles::Mode::Steer),
            Some(profiles::TrackerTools::Off)
        )
    );
    assert_eq!(p.ai.as_deref(), Some("claude-openrouter"));
    assert_eq!(l.values.profile_names().len(), 11);
}).unwrap();
}

#[test]
fn a_repositorys_file_is_refused_a_deny_listed_key_at_set_level() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let db_dir = tempfile::tempdir().unwrap();
        let (_store, db) = vitni::runtime_db::open(b, db_dir.path()).unwrap();
        let s = Settings::new();
        s.open(dir.path().to_path_buf(), db);
        let folder = tempfile::tempdir().unwrap();
        let e = s
            .set_level(
                b,
                "work.only-user-closes",
                serde_json::json!(true),
                "project",
                Some(folder.path()),
            )
            .unwrap_err()
            .to_string();
        assert!(e.contains("may not be set in a repository's file"), "{e}");
    })
    .unwrap();
}

/// A hub's settings over a fresh config folder; the folders stay alive with the answer.
fn served(b: &saman::Blocking) -> (Settings, tempfile::TempDir, tempfile::TempDir, urdr::Store) {
    let dir = tempfile::tempdir().unwrap();
    let db_dir = tempfile::tempdir().unwrap();
    let (store, db) = vitni::runtime_db::open(b, db_dir.path()).unwrap();
    let s = Settings::new();
    let work = norn::store::CoordDb::spawn(b, db_dir.path().join(norn::schema::FILE));
    s.bind_projects(norn::project::Door::new(work));
    s.open(dir.path().to_path_buf(), db);
    (s, dir, db_dir, store)
}

#[test]
fn the_list_has_each_key_once_with_its_levels_file_and_line() {
    saman::entry(|b| {
        // the store's folder lives as long as the settings: `..` would remove it here
        let (s, dir, _db_dir, _store) = served(b);
        let folder = tempfile::tempdir().unwrap();
        let at = Some(folder.path());
        s.set_level(b, "ui.zoom", serde_json::json!(1.5), "user", None)
            .unwrap();
        s.set_level(b, "search.off", true.into(), "project-local", at)
            .unwrap();
        let (rows, problems) = s.list(b, at).unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        let one = |key: &str| {
            let found: Vec<_> = rows.iter().filter(|r| r.key == key).collect();
            assert_eq!(found.len(), 1, "{key}");
            found[0]
        };
        let zoom = one("ui.zoom");
        assert_eq!(zoom.value, serde_json::json!(1.5));
        assert_eq!(zoom.layers[0].level, "user");
        assert_eq!(
            zoom.layers[0].file.as_deref(),
            Some(dir.path().join(load::FILE).to_str().unwrap())
        );
        assert_eq!(zoom.layers[0].line, Some(2));
        assert_eq!(zoom.layers.last().unwrap().level, "default");
        let off = one("search.off");
        assert_eq!(off.layers[0].level, "project-local");
        assert_eq!(off.value, serde_json::json!(true));
    })
    .unwrap();
}

#[test]
fn the_list_of_two_projects_gives_each_its_own_values() {
    saman::entry(|b| {
        let (s, _dir, _db_dir, _store) = served(b);
        let one = tempfile::tempdir().unwrap();
        let two = tempfile::tempdir().unwrap();
        s.set_level(
            b,
            "search.off",
            true.into(),
            "project-local",
            Some(one.path()),
        )
        .unwrap();
        let off = |folder: &std::path::Path| {
            let (rows, _) = s.list(b, Some(folder)).unwrap();
            rows.into_iter()
                .find(|r| r.key == "search.off")
                .unwrap()
                .value
        };
        assert_eq!(off(one.path()), serde_json::json!(true));
        assert_eq!(off(two.path()), serde_json::json!(false));
    })
    .unwrap();
}

#[test]
fn the_list_says_why_a_level_cannot_take_a_key() {
    saman::entry(|b| {
        let (s, ..) = served(b);
        let (rows, _) = s.list(b, None).unwrap();
        let cannot = |key: &str| {
            let row = rows.iter().find(|r| r.key == key).unwrap();
            row.cannot
                .iter()
                .map(|c| c.level.as_str())
                .collect::<Vec<_>>()
        };
        // a repository may not set it
        assert_eq!(cannot("work.only-user-closes"), ["project"]);
        // one value for all projects
        assert_eq!(cannot("ui.zoom"), ["project", "project-local"]);
    })
    .unwrap();
}

#[test]
fn unset_at_project_of_a_denied_key_is_refused_with_the_reason() {
    saman::entry(|b| {
        let (s, ..) = served(b);
        let folder = tempfile::tempdir().unwrap();
        let e = s
            .unset_level(b, "work.only-user-closes", "project", Some(folder.path()))
            .unwrap_err()
            .to_string();
        assert!(e.contains("A repository's file may not set it"), "{e}");
    })
    .unwrap();
}

#[test]
fn unset_in_a_file_that_cannot_be_read_is_refused_and_leaves_it() {
    saman::entry(|b| {
        let (s, dir, ..) = served(b);
        s.set_level(b, "ui.zoom", serde_json::json!(1.5), "user", None)
            .unwrap();
        let file = dir.path().join(load::FILE);
        let broken = "[ui]\nzoom = 1.5\n[[[\n";
        eitri::replace_file(b, &file, broken.as_bytes()).unwrap();
        let e = s.unset_level(b, "ui.zoom", "user", None);
        assert!(e.is_err(), "{e:?}");
        assert_eq!(eitri::read_string(b, &file, 1 << 20).unwrap(), broken);
    })
    .unwrap();
}

/// A fresh install has no config folder yet: a `set` at the user or the machine level makes it and writes the file
/// (the org hub's first `settings set runners.image … --level user` answered "could not be used").
#[test]
fn a_set_on_a_fresh_install_makes_the_config_folder() {
    saman::entry(|b| {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("data").join("config");
        let db_dir = tempfile::tempdir().unwrap();
        let (_store, db) = vitni::runtime_db::open(b, db_dir.path()).unwrap();
        let s = Settings::new();
        s.open(config.clone(), db);
        for (level, file) in [("user", load::FILE), ("machine", load::MACHINE_FILE)] {
            let r = s.set_level(
                b,
                "work.only-user-closes",
                serde_json::json!(true),
                level,
                None,
            );
            assert!(r.is_ok(), "{level}: {r:?}");
            assert_eq!(r.unwrap(), config.join(file));
            let text = eitri::read_string(b, &config.join(file), 1 << 20).unwrap_or_default();
            assert!(text.contains("only-user-closes = true"), "{level}: {text}");
        }
        // `graph settings only-user-closes on` writes the user's file the same way
        let fresh = home.path().join("other").join("config");
        let db_dir2 = tempfile::tempdir().unwrap();
        let (_store2, db2) = vitni::runtime_db::open(b, db_dir2.path()).unwrap();
        let s = Settings::new();
        s.open(fresh.clone(), db2);
        let r = s.set_only_user_closes(b, true, None);
        assert!(r.is_ok(), "{r:?}");
        let text = eitri::read_string(b, &fresh.join(load::FILE), 1 << 20).unwrap_or_default();
        assert!(text.contains("only-user-closes = true"), "{text}");
    })
    .unwrap();
}

/// `s.refresh()` on a runtime of its own: the owner of the settings' turns starts on it first (a runtime that ended took the
/// earlier one with it), and ends with it.
fn refreshed(s: &std::sync::Arc<Settings>) -> Vec<serde_json::Value> {
    saman::block_on_current(async {
        let owners = saman::tree::Tree::strict("hattr-test", saman::tree::Mode::Together);
        s.start_turns(&owners);
        let told = s.refresh().await;
        owners.stop(&saman::Cancel::new()).await;
        told
    })
}

/// The editor's keys (the shipped `[[setting]]` tables) are written by the hub, the one writer: `set` takes one, checks its
/// range, and the change is one change of `settings` on the bus (the editor follows it and reads the file again).
#[test]
fn an_editor_setting_is_set_by_the_hub_and_is_one_change_of_settings() {
    // the body holds the token; it waits on a current-thread runtime only for what it awaits
    saman::entry(|b| {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("config");
        let db_dir = tempfile::tempdir().unwrap();
        let (_store, db) = vitni::runtime_db::open(b, db_dir.path()).unwrap();
        let s = std::sync::Arc::new(Settings::new());
        s.open(config.clone(), db);
        let bus = straumr::Bus::new(straumr::Limits::default());
        s.publish_to(bus.clone());
        refreshed(&s);
        let store = straumr::StoreId::from(crate::BUS_STORE);
        let version = || bus.head(&store).map_or(0, |c| c.version);
        let before = version();
        let file = s
            .set_level(b, "ui.zoom", serde_json::json!(1.5), "user", None)
            .unwrap();
        assert_eq!(file, config.join(load::FILE));
        refreshed(&s);
        let text = eitri::read_string(b, &file, 1 << 20).unwrap_or_default();
        // the file keeps the key as a table (`[ui]`, `zoom = 1.5`)
        assert!(text.contains("zoom = 1.5"), "{text}");
        assert_eq!(version(), before + 1, "one change of `settings`");
        // a value the key's range refuses, and a key that is nobody's, are refused and write nothing
        let e = s
            .set_level(b, "ui.zoom", serde_json::json!(3.0), "user", None)
            .unwrap_err();
        assert_eq!(e.kind(), villa::Kind::Invalid, "{e}");
        let e = s
            .set_level(b, "ui.nothing", serde_json::json!(1), "user", None)
            .unwrap_err();
        assert!(e.to_string().contains("There is no setting"), "{e}");
        refreshed(&s);
        assert_eq!(version(), before + 1, "a refusal changes nothing");
    })
    .unwrap();
}

#[test]
fn an_edit_of_a_settings_file_shows_until_the_next_read() {
    saman::entry(|b| {
        let dir = config(b, "agents.mcp = [\"bogus\"]\n");
        let db_dir = tempfile::tempdir().unwrap();
        let (_store, db) = vitni::runtime_db::open(b, db_dir.path()).unwrap();
        let s = std::sync::Arc::new(Settings::new());
        assert!(!s.files_changed(b), "nothing is read before open");
        s.open(dir.path().to_path_buf(), db);
        refreshed(&s);
        assert!(!s.files_changed(b), "the file is the one just read");
        write(b, dir.path(), "agents.mcp = [\"bogus\", \"another\"]\n");
        assert!(s.files_changed(b), "the file is not the one that was read");
        refreshed(&s);
        assert!(!s.files_changed(b), "read again");
    })
    .unwrap();
}

#[test]
fn refresh_reads_again_only_when_the_stamp_changed() {
    saman::entry(|b| {
        let dir = config(b, "agents.mcp = [\"bogus\"]\n");
        let db_dir = tempfile::tempdir().unwrap();
        let (_store, db) = vitni::runtime_db::open(b, db_dir.path()).unwrap();
        let s = std::sync::Arc::new(Settings::new());
        assert!(
            refreshed(&s).is_empty(),
            "nothing before open"
        );
        s.open(dir.path().to_path_buf(), db.clone());
        let told = refreshed(&s);
        assert_eq!(told.len(), 1);
        assert_eq!(told[0]["key"], "settings-agents.mcp");
        assert!(runstav::events::event("notice").is_some_and(|e| (e.check)(&told[0]).is_ok()));
        assert!(
            refreshed(&s).is_empty(),
            "the same stamp: not read again"
        );
        // a good providers entry is kept in kv as the last good value
        write(
            b,
            dir.path(),
            "agents.mcp = [\"bogus\"]\nai.providers = { m = { kind = \"openai\", url = \"https://m.example\" } }\n",
        );
        assert!(
            refreshed(&s).is_empty(),
            "the same problem is not told again"
        );
        assert_eq!(s.current().status().presets, 17);
        let kept = saman::block_on_current(vitni::kv::kv_get(&db, load::KV_LAST_GOOD)).unwrap();
        assert!(kept.contains("m.example"), "{kept}");
    })
    .unwrap();
}

// ACP v2 is a draft: only the `claude` and `codex` profiles ask for it unless a profile says so, and `off` never does.
#[test]
fn acp_v2_defaults_per_profile() {
    saman::entry(|b| {
    use profiles::AcpV2;
    let d = defaults();
    for p in &d.profiles {
        let want = if p.name == "claude" || p.name == "codex" {
            AcpV2::Auto
        } else {
            AcpV2::Off
        };
        assert_eq!(p.acp_v2(), want, "{}", p.name);
    }
    let dir = config(b,
        "agents.profiles = { claude = { command = [\"a\"], acp_v2 = \"off\" }, codex = { command = [\"b\"] }, other = { command = [\"c\"], acp_v2 = \"auto\" }, plain = { command = [\"d\"] } }\n",
    );
    let l = Settings::load(b, dir.path(), &Kv::default());
    assert_eq!(l.problems, []);
    let mut got: Vec<(&str, AcpV2)> = l
        .values
        .agents_profiles
        .iter()
        .map(|p| (p.name.as_str(), p.acp_v2()))
        .collect();
    got.sort_by_key(|(n, _)| *n);
    assert_eq!(
        got,
        [
            ("claude", AcpV2::Off),
            ("codex", AcpV2::Auto),
            ("other", AcpV2::Auto),
            ("plain", AcpV2::Off)
        ]
    );
}).unwrap();
}

/// A set of overrides whose write to `decisions.db` fails is refused with an error: it is not applied, not published on
/// the bus and not answered as applied. (The write fails here because the store's thread has ended, as it does at the
/// hub's stop.)
#[test]
fn a_failed_write_of_the_overrides_is_an_error_and_changes_nothing() {
    saman::entry(|b| {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("config");
        let db_dir = tempfile::tempdir().unwrap();
        let (_store, db) = vitni::runtime_db::open(b, db_dir.path()).unwrap();
        let (decisions, kept) = vitni::decisions_db::open(b, db_dir.path()).unwrap();
        let s = std::sync::Arc::new(Settings::new());
        let bus = straumr::Bus::new(straumr::Limits::default());
        saman::block_on_current(async {
            s.open(config.clone(), db);
            s.keep_overrides(kept);
            s.publish_to(bus.clone());
            s.refresh().await;
        });
        decisions.shutdown();
        let id = straumr::StoreId::from(crate::BUS_STORE);
        let before = bus.head(&id).map(|c| c.version);
        let set = vec![overrides::Override {
            name: "agents.history".into(),
            value: json!(false),
            source: "test".into(),
        }];
        let got = saman::block_on_current(s.set_overrides(None, set));
        assert!(got.is_err(), "a failed write is an error, not {got:?}");
        assert!(s.global_overrides().is_empty(), "nothing is applied");
        assert!(
            s.current().loaded.values.agents_history,
            "the value in effect is the old one"
        );
        assert_eq!(
            bus.head(&id).map(|c| c.version),
            before,
            "nothing is published"
        );
    })
    .unwrap();
}

/// What is in effect moves from several threads at once: every version is published once, in order. A version that
/// came before an older one would be counted by the bus as a restart.
#[test]
fn the_versions_of_the_settings_are_published_in_order() {
    const THREADS: u64 = 4;
    const EACH: u64 = 2000;
    let s = Settings::new();
    let bus = straumr::Bus::new(straumr::Limits::default());
    s.publish_to(bus.clone());
    let id = straumr::StoreId::from(crate::BUS_STORE);
    let start = bus.head(&id).map_or(0, |c| c.version);
    std::thread::scope(|scope| {
        for _ in 0..THREADS {
            scope.spawn(|| {
                for _ in 0..EACH {
                    s.moved();
                }
            });
        }
    });
    let m = bus.metrics();
    assert_eq!(
        m.restarts, 0,
        "no version was published before an older one"
    );
    assert_eq!(m.duplicates, 0);
    assert_eq!(
        bus.head(&id).map(|c| c.version),
        Some(start + THREADS * EACH)
    );
}

/// `search.rules` reads as a table of the three lists, from the file and from the editor's JSON alike; a key that is
/// none of them is refused.
#[test]
fn search_rules_read_the_three_lists() {
    saman::entry(|b| {
        let dir = config(
            b,
            "search.rules = { ignore = [\"a/**\", \"b\"], no-embed = [\"*.json\"] }\n",
        );
        let l = Settings::load(b, dir.path(), &Kv::default());
        assert_eq!(l.problems, []);
        let r = &l.values.search_rules;
        assert_eq!(r.ignore, ["a/**", "b"]);
        assert_eq!(r.no_embed, ["*.json"]);
        assert!(r.include.is_empty());
        let mut values = RuntimeValues::default();
        overrides::from_json("search.rules", &json!({"include": ["src/**"]}), &mut values).unwrap();
        assert_eq!(values.search_rules.include, ["src/**"]);
        assert!(
            overrides::from_json("search.rules", &json!({"exclude": ["x"]}), &mut values).is_err()
        );
        assert_eq!(
            overrides::to_json("search.rules", &values),
            Some(json!({"include": ["src/**"], "ignore": [], "no-embed": []}))
        );
    })
    .unwrap();
}
